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

    let covered_count = report.covered.len();
    let total = report.total_files;
    let _ = writeln!(
        out,
        "Coverage: {covered_count}/{total} files ({:.1}%)",
        report.coverage_pct
    );

    // Visual bar
    let bar_width = 20;
    let filled = if total == 0 {
        0
    } else {
        (covered_count * bar_width).div_ceil(total).min(bar_width)
    };
    let empty = bar_width - filled;
    let _ = writeln!(
        out,
        "{}{} {:.1}%",
        "█".repeat(filled),
        "░".repeat(empty),
        report.coverage_pct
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
                "latest_atom": fc.latest_atom.to_rfc3339(),
            })
        })
        .collect();
    let obj = serde_json::json!({
        "total_files": report.total_files,
        "covered_files": report.covered.len(),
        "coverage_pct": report.coverage_pct,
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
        "coverage: {covered_count}/{} ({:.1}%)",
        report.total_files, report.coverage_pct
    );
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
