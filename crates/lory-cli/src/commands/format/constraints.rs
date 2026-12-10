//! Constraints formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{
    apply_token_budget, extract_date, fit_json_to_budget, format_constraints_compact,
    json_truncation, sanitize, short_hash,
};
use lory_core::query::engine::ConstraintResult;

use super::Format;

/// Format constraint results within a token budget.
///
/// Text formats are cut at a line boundary with a notice. JSON drops
/// trailing results instead and reports the cut in a `"truncated"` field,
/// so it always parses (lory-3gto).
pub fn format_constraints(
    results: &[ConstraintResult],
    paths: &[String],
    format: Format,
    max_tokens: u32,
) -> String {
    let text = match format {
        Format::Json => {
            return fit_json_to_budget(max_tokens, results.len(), |cap| {
                format_constraints_json(&results[..cap], paths, results.len())
            });
        }
        Format::Human => format_constraints_human(results, paths),
        Format::Compact => format_constraints_compact(results),
    };
    apply_token_budget(text.trim_end().to_string(), max_tokens)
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

/// `total` is the result count before budget trimming; when `results` is
/// shorter, a `"truncated"` field records the cut.
fn format_constraints_json(results: &[ConstraintResult], paths: &[String], total: usize) -> String {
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
    let mut obj = serde_json::json!({
        "path": paths.join(", "),
        "constraints": items,
    });
    if let Some(truncated) = json_truncation(&[("constraints", results.len(), total)]) {
        obj["truncated"] = truncated;
    }
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}
