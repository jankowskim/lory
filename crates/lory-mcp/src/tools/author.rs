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
use lory_core::output::sanitize;
use lory_core::author::validator::{
    CommitValidation, ValidationStatus, ValidationSummary, validate_commit,
};
use lory_core::git::parser::GitParser;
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
    let mut builder = CommitBuilder::new().intent(&sanitize_line(intent));

    if let Some(b) = body {
        builder = builder.body(sanitize_text(b));
    }

    if let Some(cs) = constraints {
        for c in cs {
            builder = builder.constraint(&sanitize_line(c.as_str()));
        }
    }

    if let Some(rs) = rejected {
        for r in rs {
            builder = builder.rejected(&sanitize_line(&r.alternative), &sanitize_line(&r.reason));
        }
    }

    if let Some(c) = confidence {
        let parsed = match c.to_lowercase().as_str() {
            "low" => Confidence::Low,
            "medium" => Confidence::Medium,
            "high" => Confidence::High,
            other => {
                return Err(McpError::invalid_params(
                    format!("invalid confidence: '{other}' (expected: low, medium, high)"),
                    None,
                ));
            }
        };
        builder = builder.confidence(parsed);
    }

    if let Some(s) = scope_risk {
        let parsed = match s.to_lowercase().as_str() {
            "narrow" => ScopeRisk::Narrow,
            "moderate" => ScopeRisk::Moderate,
            "wide" => ScopeRisk::Wide,
            other => {
                return Err(McpError::invalid_params(
                    format!("invalid scope_risk: '{other}' (expected: narrow, moderate, wide)"),
                    None,
                ));
            }
        };
        builder = builder.scope_risk(parsed);
    }

    if let Some(r) = reversibility {
        let parsed = match r.to_lowercase().as_str() {
            "clean" => Reversibility::Clean,
            "migration-needed" => Reversibility::MigrationNeeded,
            "irreversible" => Reversibility::Irreversible,
            other => {
                return Err(McpError::invalid_params(
                    format!(
                        "invalid reversibility: '{other}' (expected: clean, migration-needed, irreversible)"
                    ),
                    None,
                ));
            }
        };
        builder = builder.reversibility(parsed);
    }

    if let Some(ds) = directives {
        for d in ds {
            builder = builder.directive(&sanitize_line(d.as_str()));
        }
    }

    if let Some(ts) = tested {
        for t in ts {
            builder = builder.tested(&sanitize_line(t.as_str()));
        }
    }

    if let Some(nts) = not_tested {
        for nt in nts {
            builder = builder.not_tested(&sanitize_line(nt.as_str()));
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
        "Commit created: {short_oid}\nIntent: {intent}"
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
    let count = count.min(MAX_VALIDATE_COUNT);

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
        let hash_short = &v.commit_hash[..7.min(v.commit_hash.len())];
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
            if !rule.passed {
                if let Some(ref msg) = rule.message {
                    let _ = writeln!(out, "  - {msg}");
                }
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
