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
use lory_core::output::sanitize;
use lory_core::query::engine::QueryEngine;
use lory_core::review::{FindingKind, ReviewSeverity};

/// Validate a git ref string to prevent injection of dangerous revparse syntax.
fn validate_git_ref(s: &str) -> bool {
    // Allow hex hashes
    if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    // Allow simple refs: alphanumeric, /, -, _, ., ~, ^
    s.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.~^".contains(c))
        && !s.contains("@{")
        && !s.contains(":/")
        && !s.is_empty()
}

/// Check current changes against decision context.
pub fn lory_review(
    engine: &QueryEngine,
    repo_root: &Path,
    base: Option<&str>,
    staged: bool,
) -> Result<CallToolResult, McpError> {
    let parser = GitParser::open(repo_root)
        .map_err(|e| McpError::internal_error(format!("git error: {e}"), None))?;

    let (diff, base_ref, head_ref) = if staged {
        let dc = parser
            .diff_staged()
            .map_err(|e| McpError::internal_error(format!("diff error: {e}"), None))?;
        (dc, "HEAD".to_string(), "staged".to_string())
    } else {
        let resolved_base = match base {
            Some(b) => {
                if !validate_git_ref(b) {
                    return Err(McpError::invalid_params(
                        format!("invalid git ref: {b}"),
                        None,
                    ));
                }
                b.to_string()
            }
            None => parser
                .auto_merge_base()
                .map_err(|e| McpError::internal_error(format!("merge base error: {e}"), None))?,
        };
        let dc = parser
            .diff_between(&resolved_base, "HEAD")
            .map_err(|e| McpError::internal_error(format!("diff error: {e}"), None))?;
        (dc, resolved_base, "HEAD".to_string())
    };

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
                let short = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: C \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path), sanitize(content), finding.match_score,
                );
            }
            FindingKind::RejectionReimplemented {
                alternative,
                reason,
                commit_hash,
                ..
            } => {
                let short = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: R \"{}\" | \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path), sanitize(alternative), sanitize(reason), finding.match_score,
                );
            }
            FindingKind::DirectiveRelevant {
                content,
                commit_hash,
                ..
            } => {
                let short = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: D \"{}\" ({short})",
                    sanitize(&finding.diff_path), sanitize(content),
                );
            }
        }
    }

    Ok(CallToolResult::success(vec![Content::text(out.trim_end())]))
}
