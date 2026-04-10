//! MCP review tool — `lory_review`.
//!
//! Checks current changes against the decision context and reports findings.
//!
//! **Testing:** This is a thin wrapper over `lory-core` review logic (which has
//! its own unit tests). Functional coverage is provided by the integration tests
//! in `crates/lory-mcp/tests/mcp_tests.rs`.

use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::git::parser::GitParser;
use lory_core::query::engine::QueryEngine;

/// Check current changes against decision context.
///
/// When `strict` is true, warnings are treated as failures and the result
/// is returned with `is_error: true` (matching CLI `--strict` behavior).
pub fn lory_review(
    engine: &QueryEngine,
    repo_root: &Path,
    base: Option<&str>,
    staged: bool,
    strict: bool,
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

    let out = lory_core::output::format_review_compact(&report);

    if report.violation_count > 0 || (strict && report.warning_count > 0) {
        return Ok(CallToolResult::error(vec![Content::text(out)]));
    }

    Ok(CallToolResult::success(vec![Content::text(out)]))
}
