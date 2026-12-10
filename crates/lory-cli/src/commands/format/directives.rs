//! Directives formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{
    apply_token_budget, extract_date, fit_json_to_budget, format_directives_compact,
    json_truncation, sanitize, short_hash,
};
use lory_core::query::engine::DirectiveResult;

use super::Format;

/// Format directive results within a token budget.
///
/// Text formats are cut at a line boundary with a notice. JSON drops
/// trailing results instead and reports the cut in a `"truncated"` field,
/// so it always parses (lory-3gto).
pub fn format_directives(
    results: &[DirectiveResult],
    paths: &[String],
    format: Format,
    max_tokens: u32,
) -> String {
    let text = match format {
        Format::Json => {
            return fit_json_to_budget(max_tokens, results.len(), |cap| {
                format_directives_json(&results[..cap], paths, results.len())
            });
        }
        Format::Human => format_directives_human(results, paths),
        Format::Compact => format_directives_compact(results),
    };
    apply_token_budget(text.trim_end().to_string(), max_tokens)
}

fn format_directives_human(results: &[DirectiveResult], paths: &[String]) -> String {
    let mut out = String::new();
    let paths_display = paths.join(", ");
    let _ = writeln!(out, "Directives for {paths_display}");
    let _ = writeln!(out, "{}", "═".repeat(40));
    out.push('\n');

    for dr in results {
        let short_hash = short_hash(&dr.record.commit_hash, 7);
        let date = extract_date(&dr.record.timestamp);
        let _ = writeln!(out, "  ⚠ {}", sanitize(&dr.record.content));
        let _ = writeln!(out, "    ({short_hash}, {date})");
    }
    out
}

/// `total` is the result count before budget trimming; when `results` is
/// shorter, a `"truncated"` field records the cut.
fn format_directives_json(results: &[DirectiveResult], paths: &[String], total: usize) -> String {
    let items: Vec<serde_json::Value> = results
        .iter()
        .map(|dr| {
            serde_json::json!({
                "content": dr.record.content,
                "commit_hash": dr.record.commit_hash,
                "timestamp": dr.record.timestamp,
            })
        })
        .collect();
    let mut obj = serde_json::json!({
        "path": paths.join(", "),
        "directives": items,
    });
    if let Some(truncated) = json_truncation(&[("directives", results.len(), total)]) {
        obj["truncated"] = truncated;
    }
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}
