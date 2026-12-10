//! Rejections formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{
    apply_token_budget, extract_date, fit_json_to_budget, format_rejections_compact,
    json_truncation, sanitize, short_hash,
};
use lory_core::query::engine::RejectionResult;

use super::Format;

/// Format rejection results within a token budget.
///
/// Text formats are cut at a line boundary with a notice. JSON drops
/// trailing results instead and reports the cut in a `"truncated"` field,
/// so it always parses (lory-3gto).
pub fn format_rejections(
    results: &[RejectionResult],
    paths: &[String],
    format: Format,
    max_tokens: u32,
) -> String {
    let text = match format {
        Format::Json => {
            return fit_json_to_budget(max_tokens, results.len(), |cap| {
                format_rejections_json(&results[..cap], paths, results.len())
            });
        }
        Format::Human => format_rejections_human(results, paths),
        Format::Compact => format_rejections_compact(results),
    };
    apply_token_budget(text.trim_end().to_string(), max_tokens)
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

/// `total` is the result count before budget trimming; when `results` is
/// shorter, a `"truncated"` field records the cut.
fn format_rejections_json(results: &[RejectionResult], paths: &[String], total: usize) -> String {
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
    let mut obj = serde_json::json!({
        "path": paths.join(", "),
        "rejected": items,
    });
    if let Some(truncated) = json_truncation(&[("rejected", results.len(), total)]) {
        obj["truncated"] = truncated;
    }
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}
