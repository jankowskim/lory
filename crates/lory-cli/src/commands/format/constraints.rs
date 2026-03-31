//! Constraints formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{extract_date, sanitize, short_hash};
use lory_core::query::engine::ConstraintResult;

use super::Format;

/// Format constraint results.
pub fn format_constraints(
    results: &[ConstraintResult],
    paths: &[String],
    format: Format,
) -> String {
    let raw = match format {
        Format::Human => format_constraints_human(results, paths),
        Format::Json => format_constraints_json(results, paths),
        Format::Compact => format_constraints_compact(results),
    };
    raw.trim_end().to_string()
}

fn format_constraints_human(results: &[ConstraintResult], paths: &[String]) -> String {
    let mut out = String::new();
    let paths_display = paths.join(", ");
    let _ = writeln!(out, "Constraints for {paths_display}");
    let _ = writeln!(out, "{}", "═".repeat(40));
    out.push('\n');

    for cr in results {
        let short_hash = short_hash(&cr.record.commit_hash, 7);
        let date = extract_date(&cr.record.timestamp);
        let stale_marker = if cr.is_stale { " [stale]" } else { "" };
        let confidence = cr
            .record
            .confidence
            .as_deref()
            .map(|c| format!(", confidence: {c}"))
            .unwrap_or_default();
        let _ = writeln!(out, "  • {}{}", sanitize(&cr.record.content), stale_marker);
        let _ = writeln!(out, "    ({short_hash}, {date}{confidence})");
    }
    out
}

fn format_constraints_json(results: &[ConstraintResult], paths: &[String]) -> String {
    let items: Vec<serde_json::Value> = results
        .iter()
        .map(|cr| {
            serde_json::json!({
                "content": cr.record.content,
                "commit_hash": cr.record.commit_hash,
                "timestamp": cr.record.timestamp,
                "confidence": cr.record.confidence,
                "is_stale": cr.is_stale,
            })
        })
        .collect();
    let obj = serde_json::json!({
        "path": paths.join(", "),
        "constraints": items,
    });
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}

fn format_constraints_compact(results: &[ConstraintResult]) -> String {
    let mut out = String::new();
    for cr in results {
        let short_hash = short_hash(&cr.record.commit_hash, 7);
        let date = extract_date(&cr.record.timestamp);
        let stale = if cr.is_stale { " [stale]" } else { "" };
        let _ = writeln!(
            out,
            "C: {} ({short_hash} {date}){stale}",
            sanitize(&cr.record.content)
        );
    }
    out
}
