//! MCP analysis tools — `lory_stale`, `lory_coverage`.
//!
//! Tools for analyzing repository health and decision record coverage.
//!
//! **Testing:** These are thin wrappers over `lory-core` stale detection and
//! coverage logic (which has its own unit tests). Functional coverage is provided
//! by the integration tests in `crates/lory-mcp/tests/mcp_tests.rs`.

use std::fmt::Write;
use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::output::sanitize;
use lory_core::query::engine::QueryEngine;
use lory_core::stale::{StaleFinding, StaleReason};

/// Find stale constraints from pre-loaded atoms and config.
///
/// This variant allows callers to release the engine lock before the
/// CPU-intensive stale detection runs, reducing mutex contention.
pub fn lory_stale_from_atoms(
    atoms: &[lory_core::LoryAtom],
    stale_config: &lory_core::config::StaleConfig,
    repo_root: &Path,
    path: Option<&str>,
) -> Result<CallToolResult, McpError> {
    if atoms.is_empty() {
        let msg = match path {
            Some(p) => format!("No atoms found for path: {}", sanitize(p)),
            None => "No atoms found in repository.".to_string(),
        };
        return Ok(CallToolResult::success(vec![Content::text(msg)]));
    }

    // Open git repo for code drift analysis (outside engine lock)
    let repo = git2::Repository::discover(repo_root)
        .map_err(|e| McpError::internal_error(format!("failed to open git repo: {e}"), None))?;

    let findings = lory_core::stale::detector::detect_stale(&repo, atoms, stale_config);

    if findings.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(
            "No stale constraints found.",
        )]));
    }

    let text = format_stale_compact(&findings);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

/// Show knowledge coverage map.
pub fn lory_coverage(engine: &QueryEngine, path: Option<&str>) -> Result<CallToolResult, McpError> {
    let query_path = path.unwrap_or("");
    let report = engine
        .coverage(query_path)
        .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    let text = format_coverage_compact(&report);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

// ── Compact formatters ──────────────────────────────────────────────

fn format_stale_compact(findings: &[StaleFinding]) -> String {
    let mut out = String::new();
    for f in findings {
        let short_hash = &f.atom.commit_hash[..7.min(f.atom.commit_hash.len())];
        let date = f.atom.timestamp.format("%Y-%m-%d");

        let label = match &f.reason {
            StaleReason::Contradicted { .. } => "CONTRADICTED",
            StaleReason::TimeBased { .. } | StaleReason::CodeDrift { .. } => "STALE",
        };

        let _ = writeln!(
            out,
            "{label} ({:.2}) {short_hash} {date}: {}",
            f.score,
            sanitize(&f.atom.intent)
        );
        let _ = writeln!(out, "  {}", sanitize(&f.explanation));
    }
    out
}

fn format_coverage_compact(report: &lory_core::query::engine::CoverageReport) -> String {
    let mut out = String::new();
    let covered_count = report.covered.len();
    // Engine-level coverage only knows about indexed files, so we report
    // the count rather than a misleading percentage.
    let _ = writeln!(out, "coverage: {covered_count} files with lory context");
    for fc in &report.covered {
        let date = fc.latest_atom.format("%Y-%m-%d");
        let _ = writeln!(
            out,
            "  {} {} atoms (latest: {date})",
            sanitize(&fc.path),
            fc.atom_count
        );
    }
    if !report.uncovered.is_empty() {
        let _ = writeln!(out, "uncovered: {}", report.uncovered.len());
    }
    out
}
