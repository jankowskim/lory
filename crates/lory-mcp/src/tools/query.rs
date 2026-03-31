//! MCP query tools — `lory_context`, `lory_constraints`, `lory_rejected`, `lory_directives`.
//!
//! These are the primary tools AI agents call to retrieve decision context.
//! All output uses compact format to minimize token usage.
//!
//! The public API is split into:
//! - `parse_since` — shared date parsing for the `since` parameter
//! - `format_*_result` — formatting functions that operate on pre-queried data,
//!   allowing callers to release the engine lock before formatting.
//!
//! **Testing:** These are thin formatting wrappers over `lory-core` (which has its own
//! unit tests). Functional coverage is provided by the integration tests in
//! `crates/lory-mcp/tests/mcp_tests.rs`.

use std::fmt::Write;

use chrono::Datelike;
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, Content};

use lory_core::LoryAtom;
use lory_core::query::engine::{
    ConstraintResult, DirectiveResult, QueryResult, RejectionResult,
};

/// Parse an optional ISO date string into a `chrono::DateTime<Utc>`.
pub fn parse_since(
    since: Option<&str>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, McpError> {
    since
        .map(|s| {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map(|d| d.and_time(chrono::NaiveTime::MIN))
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
                .map_err(|e| McpError::invalid_params(format!("invalid 'since' date: {e}"), None))
                .and_then(|ndt| {
                    let d = ndt.date();
                    if d.year() < 2005 || d.year() > 2100 {
                        return Err(McpError::invalid_params(
                            "since date out of range (2005-2100)",
                            None,
                        ));
                    }
                    Ok(ndt.and_utc())
                })
        })
        .transpose()
}

/// Format a pre-queried `QueryResult` into a `CallToolResult`.
pub fn format_context_result(
    result: QueryResult,
    path: &str,
    max_tokens: Option<u32>,
) -> Result<CallToolResult, McpError> {
    if result.atoms.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No decision context found for path: {}",
            sanitize(path)
        ))]));
    }

    let mut out = String::new();
    for sa in &result.atoms {
        format_compact_atom(&mut out, &sa.atom, sa.compacted);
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

/// Format pre-queried constraint results into a `CallToolResult`.
pub fn format_constraints_result(
    results: Vec<ConstraintResult>,
    path: &str,
) -> Result<CallToolResult, McpError> {
    if results.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No constraints found for path: {}",
            sanitize(path)
        ))]));
    }

    let text = format_constraints_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

/// Format pre-queried rejection results into a `CallToolResult`.
pub fn format_rejected_result(
    results: Vec<RejectionResult>,
    path: &str,
    keyword: Option<&str>,
) -> Result<CallToolResult, McpError> {
    if results.is_empty() {
        let msg = match keyword {
            Some(kw) => format!(
                "No rejected alternatives matching '{}' for path: {}",
                sanitize(kw),
                sanitize(path)
            ),
            None => format!(
                "No rejected alternatives found for path: {}",
                sanitize(path)
            ),
        };
        return Ok(CallToolResult::success(vec![Content::text(msg)]));
    }

    let text = format_rejections_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

/// Format pre-queried directive results into a `CallToolResult`.
pub fn format_directives_result(
    results: Vec<DirectiveResult>,
    path: &str,
) -> Result<CallToolResult, McpError> {
    if results.is_empty() {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "No directives found for path: {}",
            sanitize(path)
        ))]));
    }

    let text = format_directives_compact(&results);
    Ok(CallToolResult::success(vec![Content::text(
        text.trim_end(),
    )]))
}

// ── Compact formatters (mirrors lory-cli format.rs, compact mode) ───

fn format_compact_atom(out: &mut String, atom: &LoryAtom, compacted: bool) {
    let short_hash = &atom.commit_hash[..7.min(atom.commit_hash.len())];
    let date = atom.timestamp.format("%Y-%m-%d");
    let compacted_tag = if compacted { " [compacted]" } else { "" };
    let _ = writeln!(
        out,
        "[{date} {short_hash}]{compacted_tag} {}",
        sanitize(&atom.intent)
    );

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

    for rel in &atom.related {
        let short = &rel.commit_hash[..7.min(rel.commit_hash.len())];
        let _ = writeln!(out, "  {}: {short}", rel.kind.compact_tag());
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

// Re-use shared output utilities from lory-core.
use lory_core::output::{apply_token_budget, sanitize};
