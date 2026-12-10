//! MCP analysis tools — `lory_stale`, `lory_coverage`.
//!
//! Tools for analyzing repository health and decision record coverage.
//!
//! **Testing:** These are thin wrappers over `lory-core` stale detection and
//! coverage logic (which has its own unit tests). Functional coverage is provided
//! by the integration tests in `crates/lory-mcp/tests/mcp_tests.rs`.

use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};

use lory_core::output::{format_coverage_compact, format_stale_compact, sanitize};

/// Find stale constraints from pre-loaded atoms and config.
///
/// This variant allows callers to release the engine lock before the
/// CPU-intensive stale detection runs, reducing mutex contention.
///
/// The `threshold` parameter filters findings to only those with a
/// staleness score >= the given value (matching CLI `--threshold`).
pub fn lory_stale_from_atoms(
    atoms: &[lory_core::LoryAtom],
    stale_config: &lory_core::config::StaleConfig,
    repo_root: &Path,
    path: Option<&str>,
    threshold: f64,
) -> Result<CallToolResult, McpError> {
    if atoms.is_empty() {
        let msg = match path {
            Some(p) => format!("No atoms found for path: {}", sanitize(p)),
            None => "No atoms found in repository.".to_string(),
        };
        return Ok(CallToolResult::success(vec![ContentBlock::text(msg)]));
    }

    // Open git repo for code drift analysis (outside engine lock)
    let parser = lory_core::git::parser::GitParser::open(repo_root)
        .map_err(|e| super::internal_error("failed to open git repo", e))?;

    let findings = lory_core::stale::detector::detect_stale(&parser, atoms, stale_config);

    // Apply score threshold filter (matching CLI --threshold behavior)
    let findings: Vec<_> = findings
        .into_iter()
        .filter(|f| f.score >= threshold)
        .collect();

    if findings.is_empty() {
        return Ok(CallToolResult::success(vec![ContentBlock::text(
            "No stale constraints found.",
        )]));
    }

    let text = format_stale_compact(&findings);
    Ok(CallToolResult::success(vec![ContentBlock::text(
        text.trim_end(),
    )]))
}

/// Format a pre-fetched coverage report into MCP output.
///
/// This variant allows callers to release the engine lock before formatting,
/// reducing mutex contention.
pub fn format_coverage_result(
    report: lory_core::query::engine::CoverageReport,
    _path: Option<&str>,
) -> Result<CallToolResult, McpError> {
    let text = format_coverage_compact(&report);
    Ok(CallToolResult::success(vec![ContentBlock::text(
        text.trim_end(),
    )]))
}
