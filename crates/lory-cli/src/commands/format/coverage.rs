//! Coverage formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::sanitize;
use lory_core::query::engine::CoverageReport;

use super::Format;

/// Format a coverage report.
pub fn format_coverage(report: &CoverageReport, format: Format) -> String {
    let raw = match format {
        Format::Human => format_coverage_human(report),
        Format::Json => format_coverage_json(report),
        Format::Compact => format_coverage_compact(report),
    };
    raw.trim_end().to_string()
}

fn format_coverage_human(report: &CoverageReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Lory Coverage");
    let _ = writeln!(out, "{}", "═".repeat(40));
    out.push('\n');

    // No percentage — the engine only enumerates indexed files, so any
    // ratio against `total_files` would be 100% by construction. Report
    // raw counts and let the per-file breakdown speak for itself.
    let covered_count = report.covered.len();
    let _ = writeln!(
        out,
        "Files with decision context: {covered_count} ({} total indexed)",
        report.total_files
    );
    out.push('\n');

    // Per-file detail from CoverageReport's Display impl
    let _ = write!(out, "{report}");
    out
}

fn format_coverage_json(report: &CoverageReport) -> String {
    let covered: Vec<serde_json::Value> = report
        .covered
        .iter()
        .map(|fc| {
            serde_json::json!({
                "path": fc.path,
                "atom_count": fc.atom_count,
                "latest_atom": lory_core::time::to_rfc3339(fc.latest_atom),
            })
        })
        .collect();
    let obj = serde_json::json!({
        "total_files": report.total_files,
        "covered_files": report.covered.len(),
        "covered": covered,
        "uncovered": report.uncovered,
    });
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}

fn format_coverage_compact(report: &CoverageReport) -> String {
    let mut out = String::new();
    let covered_count = report.covered.len();
    let _ = writeln!(
        out,
        "coverage: {covered_count}/{} files with context",
        report.total_files
    );
    for fc in &report.covered {
        let date = lory_core::time::format_date(fc.latest_atom);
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
