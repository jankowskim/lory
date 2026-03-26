//! MCP analysis tools — `lory_stale`, `lory_coverage`.
//!
//! Tools for analyzing repository health and decision record coverage.

use std::fmt::Write;
use std::path::Path;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::query::engine::QueryEngine;
use lory_core::stale::{StaleFinding, StaleReason};

/// Find stale constraints and assumptions.
pub fn lory_stale(
    engine: &QueryEngine,
    repo_root: &Path,
    path: Option<&str>,
    older_than_days: Option<u64>,
) -> Result<CallToolResult, McpError> {
    // Get atoms, optionally filtered by path
    let atoms = match path {
        Some(p) => engine.store().query_by_path(p),
        None => engine.store().all_atoms(),
    }
    .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    if atoms.is_empty() {
        let msg = match path {
            Some(p) => format!("No atoms found for path: {p}"),
            None => "No atoms found in repository.".to_string(),
        };
        return Ok(CallToolResult::success(vec![Content::text(msg)]));
    }

    // Open git repo for code drift analysis
    let repo = git2::Repository::discover(repo_root)
        .map_err(|e| McpError::internal_error(format!("failed to open git repo: {e}"), None))?;

    // Use configured stale config with optional override
    let mut stale_config = engine.config().stale.clone();
    if let Some(days) = older_than_days {
        stale_config.staleness_threshold_days = days;
    }

    let findings = lory_core::stale::detector::detect_stale(&repo, &atoms, &stale_config);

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
            f.score, f.atom.intent
        );
        let _ = writeln!(out, "  {}", f.explanation);
    }
    out
}

fn format_coverage_compact(report: &lory_core::query::engine::CoverageReport) -> String {
    let mut out = String::new();
    let covered_count = report.covered.len();
    let _ = writeln!(
        out,
        "coverage: {covered_count}/{} ({:.1}%)",
        report.total_files, report.coverage_pct
    );
    for fc in &report.covered {
        let date = fc.latest_atom.format("%Y-%m-%d");
        let _ = writeln!(
            out,
            "  {} {} atoms (latest: {date})",
            fc.path, fc.atom_count
        );
    }
    if !report.uncovered.is_empty() {
        let _ = writeln!(out, "uncovered: {}", report.uncovered.len());
    }
    out
}
