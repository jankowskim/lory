//! MCP query tools — `lory_context`, `lory_constraints`, `lory_rejected`, `lory_directives`.
//!
//! These are the primary tools AI agents call to retrieve decision context.
//! All output uses compact format to minimize token usage.

use std::fmt::Write;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::LoryAtom;
use lory_core::query::OutputFormat;
use lory_core::query::engine::{
    ConstraintResult, DirectiveResult, QueryEngine, QueryOpts, RejectionResult,
};

/// Full decision context for a path.
pub fn lory_context(
    engine: &QueryEngine,
    path: &str,
    max_tokens: Option<u32>,
    since: Option<&str>,
) -> Result<CallToolResult, McpError> {
    let since_dt = since
        .map(|s| {
            // Parse ISO date (YYYY-MM-DD) or full datetime
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map(|d| d.and_hms_opt(0, 0, 0).expect("midnight is always valid"))
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
                .map(|ndt| ndt.and_utc())
                .map_err(|e| McpError::invalid_params(format!("invalid 'since' date: {e}"), None))
        })
        .transpose()?;

    let opts = QueryOpts {
        max_tokens,
        since: since_dt,
        format: OutputFormat::Compact,
    };

    let result = engine
        .context(path, &opts)
        .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    if result.atoms.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No decision context found for path: {path}"
        ))]));
    }

    let mut out = String::new();
    for sa in &result.atoms {
        format_compact_atom(&mut out, &sa.atom);
    }

    if result.omitted_count > 0 {
        let _ = writeln!(
            out,
            "\n... {}/{} atoms shown (omitted {} by token budget)",
            result.atoms.len(),
            result.total_matched,
            result.omitted_count
        );
    }

    // Apply token budget
    let budgeted = if let Some(max) = max_tokens {
        apply_token_budget(out, max)
    } else {
        out
    };

    Ok(CallToolResult::success(vec![Content::text(
        budgeted.trim_end(),
    )]))
}

/// Active constraints for a path.
pub fn lory_constraints(
    engine: &QueryEngine,
    path: &str,
    include_stale: bool,
) -> Result<CallToolResult, McpError> {
    let results = engine
        .constraints(path, include_stale)
        .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    if results.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No constraints found for path: {path}"
        ))]));
    }

    let text = format_constraints_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

/// Rejected alternatives for a path.
pub fn lory_rejected(
    engine: &QueryEngine,
    path: &str,
    keyword: Option<&str>,
) -> Result<CallToolResult, McpError> {
    let results = engine
        .rejected(path, keyword)
        .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    if results.is_empty() {
        let msg = match keyword {
            Some(kw) => format!("No rejected alternatives matching '{kw}' for path: {path}"),
            None => format!("No rejected alternatives found for path: {path}"),
        };
        return Ok(CallToolResult::success(vec![Content::text(msg)]));
    }

    let text = format_rejections_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

/// Forward-looking directives for a path.
pub fn lory_directives(engine: &QueryEngine, path: &str) -> Result<CallToolResult, McpError> {
    let results = engine
        .directives(path)
        .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;

    if results.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No directives found for path: {path}"
        ))]));
    }

    let text = format_directives_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

// ── Compact formatters (mirrors lory-cli format.rs, compact mode) ───

fn format_compact_atom(out: &mut String, atom: &LoryAtom) {
    let short_hash = &atom.commit_hash[..7.min(atom.commit_hash.len())];
    let date = atom.timestamp.format("%Y-%m-%d");
    let _ = writeln!(out, "[{date} {short_hash}] {}", sanitize(&atom.intent));

    for c in &atom.constraints {
        let _ = writeln!(out, "  C: {}", sanitize(c));
    }

    for r in &atom.rejected {
        let alt = sanitize(&r.alternative);
        if r.reason.is_empty() {
            let _ = writeln!(out, "  R: {alt}");
        } else {
            let _ = writeln!(out, "  R: {alt} -> {}", sanitize(&r.reason));
        }
    }

    for d in &atom.directives {
        let _ = writeln!(out, "  D: {}", sanitize(d));
    }

    let mut meta = Vec::new();
    if let Some(ref c) = atom.confidence {
        meta.push(format!("confidence={c}"));
    }
    if let Some(ref s) = atom.scope_risk {
        meta.push(format!("scope-risk={s}"));
    }
    if let Some(ref r) = atom.reversibility {
        meta.push(format!("reversibility={r}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "  {}", meta.join(" "));
    }
}

fn format_constraints_compact(results: &[ConstraintResult]) -> String {
    let mut out = String::new();
    for cr in results {
        let short_hash = &cr.record.commit_hash[..7.min(cr.record.commit_hash.len())];
        let date = format_timestamp_date(&cr.record.timestamp);
        let stale = if cr.is_stale { " [stale]" } else { "" };
        let _ = writeln!(
            out,
            "C: {} ({short_hash} {date}){stale}",
            sanitize(&cr.record.content)
        );
    }
    out
}

fn format_rejections_compact(results: &[RejectionResult]) -> String {
    let mut out = String::new();
    for rr in results {
        let short_hash = &rr.record.commit_hash[..7.min(rr.record.commit_hash.len())];
        let date = format_timestamp_date(&rr.record.timestamp);
        let alt = sanitize(&rr.record.alternative);
        if rr.record.reason.is_empty() {
            let _ = writeln!(out, "R: {alt} ({short_hash} {date})");
        } else {
            let _ = writeln!(
                out,
                "R: {alt} -> {} ({short_hash} {date})",
                sanitize(&rr.record.reason)
            );
        }
    }
    out
}

fn format_directives_compact(results: &[DirectiveResult]) -> String {
    let mut out = String::new();
    for dr in results {
        let short_hash = &dr.record.commit_hash[..7.min(dr.record.commit_hash.len())];
        let date = format_timestamp_date(&dr.record.timestamp);
        let _ = writeln!(
            out,
            "D: {} ({short_hash} {date})",
            sanitize(&dr.record.content)
        );
    }
    out
}

/// Extract date portion from a timestamp string.
fn format_timestamp_date(ts: &str) -> &str {
    if ts.len() >= 10 { &ts[..10] } else { ts }
}

/// Strip ASCII control characters except newline and tab.
fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_ascii_control())
        .collect()
}

/// Truncate output to fit within a token budget.
const CHARS_PER_TOKEN: u32 = 4;

fn apply_token_budget(output: String, max_tokens: u32) -> String {
    let max_bytes = (max_tokens * CHARS_PER_TOKEN) as usize;
    if output.len() <= max_bytes {
        return output;
    }
    let notice = "\n... (output truncated to fit token budget)";
    let available = max_bytes.saturating_sub(notice.len());
    // Find a safe UTF-8 boundary at or before `available`
    let safe_end = floor_char_boundary(&output, available);
    let cut_point = output[..safe_end].rfind('\n').unwrap_or(safe_end);
    format!("{}{notice}", &output[..cut_point])
}

/// Find the largest byte index <= pos that is a valid char boundary.
fn floor_char_boundary(s: &str, pos: usize) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    let mut i = pos;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
