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

use lory_core::author::builder::CommitBuilder;
use lory_core::author::commit::{sanitize_line, sanitize_text};
use lory_core::author::validator::{
    CommitValidation, ValidationStatus, ValidationSummary, validate_commit,
};
use lory_core::git::parser::GitParser;
use lory_core::output::{sanitize, short_hash};
use lory_core::{Confidence, Reversibility, ScopeRisk};

use super::RejectedInput;

/// Create a lory-enriched commit.
#[allow(clippy::too_many_arguments)]
pub fn lory_commit(
    repo_root: &Path,
    intent: &str,
    body: Option<&str>,
    constraints: Option<&[String]>,
    rejected: Option<&[RejectedInput]>,
    confidence: Option<&str>,
    scope_risk: Option<&str>,
    reversibility: Option<&str>,
    directives: Option<&[String]>,
    tested: Option<&[String]>,
    not_tested: Option<&[String]>,
    files: Option<&[String]>,
) -> Result<CallToolResult, McpError> {
    const MAX_INTENT_LEN: usize = 5000;
    const MAX_BODY_LEN: usize = 50000;
    const MAX_ENTRY_LEN: usize = 5000;

    let intent_clean = sanitize_line(intent);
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

    if let Some(b) = body {
        let body_clean = sanitize_text(b);
        if body_clean.len() > MAX_BODY_LEN {
            return Err(McpError::invalid_params(
                format!("body exceeds maximum length ({MAX_BODY_LEN} chars)"),
                None,
            ));
        }
        builder = builder.body(body_clean);
    }

    if let Some(cs) = constraints {
        for c in cs {
            let clean = sanitize_line(c.as_str());
            if clean.trim().is_empty() {
                continue;
            }
            if clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("constraint entry exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            builder = builder.constraint(clean);
        }
    }

    if let Some(rs) = rejected {
        for r in rs {
            let alt_clean = sanitize_line(&r.alternative);
            let reason_clean = sanitize_line(&r.reason);
            if alt_clean.trim().is_empty() && reason_clean.trim().is_empty() {
                continue;
            }
            if alt_clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("rejected alternative exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            if reason_clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("rejected reason exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            builder = builder.rejected(alt_clean, reason_clean);
        }
    }

    if let Some(c) = confidence {
        let parsed: Confidence = c
            .parse()
            .map_err(|e| McpError::invalid_params(format!("invalid confidence: {e}"), None))?;
        builder = builder.confidence(parsed);
    }

    if let Some(s) = scope_risk {
        let parsed: ScopeRisk = s
            .parse()
            .map_err(|e| McpError::invalid_params(format!("invalid scope_risk: {e}"), None))?;
        builder = builder.scope_risk(parsed);
    }

    if let Some(r) = reversibility {
        let parsed: Reversibility = r
            .parse()
            .map_err(|e| McpError::invalid_params(format!("invalid reversibility: {e}"), None))?;
        builder = builder.reversibility(parsed);
    }

    if let Some(ds) = directives {
        for d in ds {
            let clean = sanitize_line(d.as_str());
            if clean.trim().is_empty() {
                continue;
            }
            if clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("directive entry exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            builder = builder.directive(clean);
        }
    }

    if let Some(ts) = tested {
        for t in ts {
            let clean = sanitize_line(t.as_str());
            if clean.trim().is_empty() {
                continue;
            }
            if clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("tested entry exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            builder = builder.tested(clean);
        }
    }

    if let Some(nts) = not_tested {
        for nt in nts {
            let clean = sanitize_line(nt.as_str());
            if clean.trim().is_empty() {
                continue;
            }
            if clean.len() > MAX_ENTRY_LEN {
                return Err(McpError::invalid_params(
                    format!("not_tested entry exceeds maximum length ({MAX_ENTRY_LEN} chars)"),
                    None,
                ));
            }
            builder = builder.not_tested(clean);
        }
    }

    // Build the commit message
    let message = builder.build().map_err(|e| {
        McpError::invalid_params(format!("failed to build commit message: {e}"), None)
    })?;

    // Create the commit
    let file_refs: Option<Vec<&str>> = files.map(|f| f.iter().map(|s| s.as_str()).collect());
    let files_slice: Option<&[&str]> = file_refs.as_deref();
    let oid = lory_core::author::commit::create_commit(repo_root, &message, files_slice)
        .map_err(|e| McpError::internal_error(format!("failed to create commit: {e}"), None))?;

    let short_oid = &oid[..7.min(oid.len())];
    Ok(CallToolResult::success(vec![Content::text(format!(
        "Commit created: {short_oid}\nIntent: {intent_clean}"
    ))]))
}

/// Maximum number of commits that `lory_validate` will inspect.
const MAX_VALIDATE_COUNT: usize = 100;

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
        .map_err(|e| McpError::internal_error(format!("failed to open git repo: {e}"), None))?;

    let atoms: Vec<_> = parser
        .walk_limited(count)
        .map_err(|e| McpError::internal_error(format!("failed to walk commits: {e}"), None))?;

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
