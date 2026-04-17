//! MCP authoring tools — `lory_commit`, `lory_validate`.
//!
//! Tools for creating and validating Lory-enriched commits via MCP.
//!
//! **Testing:** These are thin wrappers over `lory-core` authoring and validation
//! logic (which has its own unit tests). Functional coverage is provided by the
//! integration tests in `crates/lory-mcp/tests/mcp_tests.rs`.

use std::fmt::Write;
use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::author::CommitRequest;
use lory_core::author::builder::CommitBuilder;
use lory_core::author::commit::{sanitize_line, sanitize_text};
use lory_core::author::validator::{
    CommitValidation, ValidationStatus, ValidationSummary, validate_commit,
};
use lory_core::git::parser::GitParser;
use lory_core::output::{sanitize, short_hash};

/// Enforce a per-entry length cap and return an `invalid_params` error
/// with a uniform, field-specific message. The previous inline pattern
/// was replicated seven times across `lory_commit`; consolidating it
/// here makes adding a new list field a one-line call rather than a
/// copy-pasted `if … return Err(…)` block.
fn check_entry_len(clean: &str, field_desc: &'static str, max: usize) -> Result<(), McpError> {
    if clean.len() > max {
        return Err(McpError::invalid_params(
            format!("{field_desc} exceeds maximum length ({max} chars)"),
            None,
        ));
    }
    Ok(())
}

/// Create a lory-enriched commit from a bundled [`CommitRequest`].
///
/// The previous 12-positional-parameter signature was replaced with a
/// single `CommitRequest` so call sites become field-checked; see
/// `lory_core::author::CommitRequest` for the rationale. Intent and body
/// are sanitized here (sanitize_line / sanitize_text) before the builder
/// sees them.
pub fn lory_commit(repo_root: &Path, req: CommitRequest) -> Result<CallToolResult, McpError> {
    // Caps shared with the CLI `lory commit --from-json` path via
    // `lory_core::author` public constants — both adapters enforce
    // identical per-field limits (lory-amos).
    use lory_core::author::{MAX_BODY_LEN, MAX_ENTRY_LEN, MAX_INTENT_LEN};

    let intent_clean = sanitize_line(&req.intent);
    if intent_clean.trim().is_empty() {
        return Err(McpError::invalid_params("intent must not be empty", None));
    }
    if intent_clean.len() > MAX_INTENT_LEN {
        return Err(McpError::invalid_params(
            format!("intent exceeds maximum length ({MAX_INTENT_LEN} chars)"),
            None,
        ));
    }
    let mut builder = CommitBuilder::new().intent(intent_clean.clone());

    if let Some(ref b) = req.body {
        let body_clean = sanitize_text(b);
        if body_clean.len() > MAX_BODY_LEN {
            return Err(McpError::invalid_params(
                format!("body exceeds maximum length ({MAX_BODY_LEN} chars)"),
                None,
            ));
        }
        builder = builder.body(body_clean);
    }

    for c in &req.constraints {
        let clean = sanitize_line(c.as_str());
        if clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&clean, "constraint entry", MAX_ENTRY_LEN)?;
        builder = builder.constraint(clean);
    }

    for r in &req.rejected {
        let alt_clean = sanitize_line(&r.alternative);
        let reason_clean = sanitize_line(&r.reason);
        if alt_clean.trim().is_empty() && reason_clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&alt_clean, "rejected alternative", MAX_ENTRY_LEN)?;
        check_entry_len(&reason_clean, "rejected reason", MAX_ENTRY_LEN)?;
        builder = builder.rejected(alt_clean, reason_clean);
    }

    if let Some(c) = req.confidence {
        builder = builder.confidence(c);
    }
    if let Some(s) = req.scope_risk {
        builder = builder.scope_risk(s);
    }
    if let Some(r) = req.reversibility {
        builder = builder.reversibility(r);
    }

    for d in &req.directives {
        let clean = sanitize_line(d.as_str());
        if clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&clean, "directive entry", MAX_ENTRY_LEN)?;
        builder = builder.directive(clean);
    }

    for t in &req.tested {
        let clean = sanitize_line(t.as_str());
        if clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&clean, "tested entry", MAX_ENTRY_LEN)?;
        builder = builder.tested(clean);
    }

    for nt in &req.not_tested {
        let clean = sanitize_line(nt.as_str());
        if clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&clean, "not_tested entry", MAX_ENTRY_LEN)?;
        builder = builder.not_tested(clean);
    }

    // Build the commit message
    let message = builder.build().map_err(|e| {
        McpError::invalid_params(format!("failed to build commit message: {e}"), None)
    })?;

    // Create the commit
    let file_refs: Vec<&str> = req.files.iter().map(String::as_str).collect();
    let files_slice: Option<&[&str]> = if file_refs.is_empty() {
        None
    } else {
        Some(file_refs.as_slice())
    };
    let oid = lory_core::author::commit::create_commit(repo_root, &message, files_slice)
        .map_err(|e| super::internal_error("failed to create commit", e))?;

    let short_oid = short_hash(&oid, 7);
    Ok(CallToolResult::success(vec![Content::text(format!(
        "Commit created: {short_oid}\nIntent: {intent_clean}"
    ))]))
}

/// Maximum number of commits that `lory_validate` will inspect.
const MAX_VALIDATE_COUNT: usize = 500;

/// Validate recent commits for lory format quality.
pub fn lory_validate(
    repo_root: &Path,
    count: usize,
    strict: bool,
) -> Result<CallToolResult, McpError> {
    if count == 0 || count > MAX_VALIDATE_COUNT {
        return Err(McpError::invalid_params(
            format!("count must be between 1 and {MAX_VALIDATE_COUNT}"),
            None,
        ));
    }

    let parser = GitParser::open(repo_root)
        .map_err(|e| super::internal_error("failed to open git repo", e))?;

    let atoms: Vec<_> = parser
        .walk_limited(count)
        .map_err(|e| super::internal_error("failed to walk commits", e))?;

    if atoms.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(
            "No commits found.",
        )]));
    }

    let validations: Vec<CommitValidation> = atoms
        .iter()
        .map(|atom| validate_commit(atom, strict))
        .collect();

    let summary = ValidationSummary::from_validations(&validations, strict);
    let text = format_validation_compact(&validations, &summary, strict);

    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

fn format_validation_compact(
    validations: &[CommitValidation],
    summary: &ValidationSummary,
    strict: bool,
) -> String {
    let mut out = String::new();

    for v in validations {
        let hash_short = short_hash(&v.commit_hash, 7);
        let status = match v.status(strict) {
            ValidationStatus::Pass => "PASS",
            ValidationStatus::Warning => "WARN",
            ValidationStatus::Fail => "FAIL",
        };

        let _ = writeln!(
            out,
            "{status} {hash_short} \"{}\" {}/{}",
            sanitize(&v.intent),
            v.passed_count(),
            v.total_count()
        );

        for rule in &v.rules {
            if !rule.passed
                && let Some(ref msg) = rule.message
            {
                let _ = writeln!(out, "  - {msg}");
            }
        }
    }

    let _ = writeln!(
        out,
        "\n{} passed, {} warnings, {} failed ({} commits)",
        summary.passed, summary.warnings, summary.failed, summary.total
    );

    out
}
