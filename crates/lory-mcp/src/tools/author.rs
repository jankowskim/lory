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
use rmcp::model::{CallToolResult, ContentBlock};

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

/// Sanitize each value in `list`, drop empties, check length, and route
/// into the builder via the caller-provided `append` closure.
///
/// Four list-shaped fields in `lory_commit` (constraints, directives,
/// tested, not_tested) followed an identical 7-line pattern. The helper
/// collapses them to one call each so adding a new list-shaped trailer
/// field is a one-liner rather than another copy-paste (lory-ho6w).
///
/// `append` takes `CommitBuilder` by value because every setter on the
/// builder consumes and returns self (fluent API).
fn add_sanitized_list(
    builder: &mut CommitBuilder,
    list: &[String],
    field_desc: &'static str,
    mut append: impl FnMut(CommitBuilder, String) -> CommitBuilder,
) -> Result<(), McpError> {
    use lory_core::author::MAX_ENTRY_LEN;
    for v in list {
        let clean = sanitize_line(v.as_str());
        if clean.trim().is_empty() {
            continue;
        }
        check_entry_len(&clean, field_desc, MAX_ENTRY_LEN)?;
        // Swap the builder out, run the append closure, and swap back.
        // `std::mem::take` gives us a Default-initialized placeholder
        // to leave behind during the move — cheap since CommitBuilder's
        // Default is a struct of empty Vecs and Nones.
        let taken = std::mem::take(builder);
        *builder = append(taken, clean);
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

    // Four list-shaped fields (constraints, directives, tested, not_tested)
    // share the same sanitize + skip-empty + length-check + append
    // pattern. The helper consumes a closure that knows how to route
    // the cleaned value into the builder, so adding a new list-shaped
    // field (e.g. a future `supersedes: Vec<String>`) is one call here
    // rather than another 7-line copy-paste (lory-ho6w).
    add_sanitized_list(
        &mut builder,
        &req.constraints,
        "constraint entry",
        |b, v| b.constraint(v),
    )?;

    // Rejected doesn't fit the helper's shape because it has TWO
    // sanitized strings per entry — keep it inline.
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

    add_sanitized_list(&mut builder, &req.directives, "directive entry", |b, v| {
        b.directive(v)
    })?;
    add_sanitized_list(&mut builder, &req.tested, "tested entry", |b, v| {
        b.tested(v)
    })?;
    add_sanitized_list(&mut builder, &req.not_tested, "not_tested entry", |b, v| {
        b.not_tested(v)
    })?;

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
    Ok(CallToolResult::success(vec![ContentBlock::text(format!(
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
        return Ok(CallToolResult::success(vec![ContentBlock::text(
            "No commits found.",
        )]));
    }

    let validations: Vec<CommitValidation> = atoms
        .iter()
        .map(|atom| validate_commit(atom, strict))
        .collect();

    let summary = ValidationSummary::from_validations(&validations, strict);
    let text = format_validation_compact(&validations, &summary, strict);

    Ok(CallToolResult::success(vec![ContentBlock::text(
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
