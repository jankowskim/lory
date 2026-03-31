//! Directives formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{extract_date, sanitize, short_hash};
use lory_core::query::engine::DirectiveResult;

use super::Format;

/// Format directive results.
pub fn format_directives(results: &[DirectiveResult], paths: &[String], format: Format) -> String {
    let raw = match format {
        Format::Human => format_directives_human(results, paths),
        Format::Json => format_directives_json(results, paths),
        Format::Compact => format_directives_compact(results),
    };
    raw.trim_end().to_string()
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

fn format_directives_json(results: &[DirectiveResult], paths: &[String]) -> String {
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
    let obj = serde_json::json!({
        "path": paths.join(", "),
        "directives": items,
    });
    serde_json::to_string_pretty(&obj)
        .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
}

fn format_directives_compact(results: &[DirectiveResult]) -> String {
    let mut out = String::new();
    for dr in results {
        let short_hash = short_hash(&dr.record.commit_hash, 7);
        let date = extract_date(&dr.record.timestamp);
        let _ = writeln!(
            out,
            "D: {} ({short_hash} {date})",
            sanitize(&dr.record.content)
        );
    }
    out
}
