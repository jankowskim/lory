//! MCP review tool — `lory_review`.
//!
//! Checks current changes against the decision context and reports findings.
//!
//! **Testing:** This is a thin wrapper over `lory-core` review logic (which has
//! its own unit tests). Functional coverage is provided by the integration tests
//! in `crates/lory-mcp/tests/mcp_tests.rs`.

use std::fmt::Write;
use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::git::parser::GitParser;
use lory_core::output::{sanitize, short_hash};
use lory_core::query::engine::QueryEngine;
use lory_core::review::{FindingKind, ReviewSeverity};

/// Check current changes against decision context.
pub fn lory_review(
    engine: &QueryEngine,
    repo_root: &Path,
    base: Option<&str>,
    staged: bool,
) -> Result<CallToolResult, McpError> {
    let parser = GitParser::open(repo_root)
        .map_err(|e| McpError::internal_error(format!("git error: {e}"), None))?;

    let (diff, base_ref, head_ref) = parser
        .resolve_review_diff(base, staged)
        .map_err(|e| McpError::internal_error(format!("diff error: {e}"), None))?;

    if diff.file_diffs.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(
            "No changes to review.",
        )]));
    }

    let report = lory_core::review::checker::run_review(engine, &diff, &base_ref, &head_ref)
        .map_err(|e| McpError::internal_error(format!("review error: {e}"), None))?;

    // Format as compact text.
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Review: {} violations, {} warnings",
        report.violation_count, report.warning_count,
    );

    for finding in &report.findings {
        let severity = match finding.severity {
            ReviewSeverity::Violation => "VIOLATION",
            ReviewSeverity::Warning => "WARNING",
        };
        match &finding.kind {
            FindingKind::ConstraintViolation {
                content,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: C \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path),
                    sanitize(content),
                    finding.match_score,
                );
            }
            FindingKind::RejectionReimplemented {
                alternative,
                reason,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: R \"{}\" | \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path),
                    sanitize(alternative),
                    sanitize(reason),
                    finding.match_score,
                );
            }
            FindingKind::DirectiveRelevant {
                content,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: D \"{}\" ({short})",
                    sanitize(&finding.diff_path),
                    sanitize(content),
                );
            }
        }
    }

    Ok(CallToolResult::success(vec![Content::text(out.trim_end())]))
}
