//! Rejections formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{extract_date, sanitize, short_hash};
use lory_core::query::engine::RejectionResult;

use super::Format;

/// Format rejection results.
pub fn format_rejections(results: &[RejectionResult], paths: &[String], format: Format) -> String {
    let raw = match format {
        Format::Human => format_rejections_human(results, paths),
        Format::Json => format_rejections_json(results, paths),
        Format::Compact => format_rejections_compact(results),
    };
    raw.trim_end().to_string()
}

fn format_rejections_human(results: &[RejectionResult], paths: &[String]) -> String {
    let mut out = String::new();
    let paths_display = paths.join(", ");
    let _ = writeln!(out, "Rejected alternatives for {paths_display}");
    let _ = writeln!(out, "{}", "═".repeat(40));
    out.push('\n');

    for rr in results {
        let short_hash = short_hash(&rr.record.commit_hash, 7);
        let date = extract_date(&rr.record.timestamp);
        let alt = sanitize(&rr.record.alternative);
        if rr.record.reason.is_empty() {
            let _ = writeln!(out, "  ✗ {alt}");
        } else {
            let _ = writeln!(out, "  ✗ {alt} → {}", sanitize(&rr.record.reason));
        }
        let _ = writeln!(out, "    ({short_hash}, {date})");
    }
    out
}

fn format_rejections_json(results: &[RejectionResult], paths: &[String]) -> String {
    let items: Vec<serde_json::Value> = results
        .iter()
        .map(|rr| {
            serde_json::json!({
                "alternative": rr.record.alternative,
                "reason": rr.record.reason,
                "commit_hash": rr.record.commit_hash,
                "timestamp": rr.record.timestamp,
            })
        })
        .collect();
    let obj = serde_json::json!({
        "path": paths.join(", "),
        "rejected": items,
    });
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}

fn format_rejections_compact(results: &[RejectionResult]) -> String {
    let mut out = String::new();
    for rr in results {
        let short_hash = short_hash(&rr.record.commit_hash, 7);
        let date = extract_date(&rr.record.timestamp);
        let alt = sanitize(&rr.record.alternative);
        if rr.record.reason.is_empty() {
            let _ = writeln!(out, "R: {alt} ({short_hash} {date})");
        } else {
            let _ = writeln!(
                out,
                "R: {alt} → {} ({short_hash} {date})",
                sanitize(&rr.record.reason)
            );
        }
    }
    out
}
