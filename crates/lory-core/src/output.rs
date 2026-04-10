//! Shared output utilities for CLI and MCP formatters.
//!
//! Contains security-critical functions (sanitization, token budget) that must
//! behave identically across all output paths. Centralised here to prevent
//! fix-gap risk from copy-pasted implementations.

/// Strip ANSI escape sequences and control characters from untrusted output.
///
/// Handles CSI sequences (ESC [ ... letter), bare ESC, ASCII control chars
/// (0x00–0x1F except newline and tab), and C1 control chars (U+0080–U+009F).
///
/// Returns `Cow::Borrowed` when the input is already clean (no allocation),
/// or `Cow::Owned` with a freshly sanitized string otherwise.
pub fn sanitize(s: &str) -> std::borrow::Cow<'_, str> {
    // Fast path: pre-scan to check if any characters need stripping.
    let needs_sanitize = s.chars().any(|c| {
        c == '\x1b'
            || (c.is_ascii_control() && c != '\n' && c != '\t')
            || ('\u{0080}'..='\u{009F}').contains(&c)
            || matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
    });

    if !needs_sanitize {
        return std::borrow::Cow::Borrowed(s);
    }

    // Slow path: allocate and filter.
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip ESC and the entire CSI sequence (ESC [ ... terminal_letter)
            if chars.peek() == Some(&'[') {
                chars.next(); // consume [
                // consume until we hit a letter (the CSI terminator)
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            // OSC (']'), DCS ('P'), APC ('_'), PM ('^') — consume until BEL or ST (ESC \)
            else if matches!(chars.peek(), Some(']' | 'P' | '_' | '^')) {
                chars.next(); // consume the introducer character
                while let Some(&next) = chars.peek() {
                    if next == '\x07' {
                        chars.next(); // consume BEL terminator
                        break;
                    }
                    if next == '\x1b' {
                        chars.next(); // consume ESC
                        if chars.peek() == Some(&'\\') {
                            chars.next(); // consume \ (ST terminator)
                        }
                        break;
                    }
                    chars.next(); // consume body character
                }
            }
            // If not CSI/OSC/DCS/APC/PM, just skip the ESC
            continue;
        }
        // Filter other ASCII control chars (except newline/tab)
        if c.is_ascii_control() && c != '\n' && c != '\t' {
            continue;
        }
        // Filter C1 control chars (U+0080 to U+009F)
        if ('\u{0080}'..='\u{009F}').contains(&c) {
            continue;
        }
        // Filter Unicode BiDi control characters
        if matches!(c,
            '\u{200B}'..='\u{200F}' |  // zero-width chars + LRM/RLM
            '\u{202A}'..='\u{202E}' |  // BiDi embeddings/overrides
            '\u{2066}'..='\u{2069}' |  // BiDi isolates
            '\u{FEFF}'                  // zero-width no-break space / BOM
        ) {
            continue;
        }
        result.push(c);
    }
    std::borrow::Cow::Owned(result)
}

use crate::query::budget::CHARS_PER_TOKEN;

/// Truncate output to fit within a token budget.
///
/// If the output exceeds the budget, truncates and appends a summary.
/// Returns the original string if it fits within budget.
///
/// Truncation is UTF-8 safe — it never splits a multi-byte character.
pub fn apply_token_budget(output: String, max_tokens: u32) -> String {
    let max_bytes = (max_tokens.saturating_mul(CHARS_PER_TOKEN)) as usize;
    if output.len() <= max_bytes {
        return output;
    }
    let notice = "\n... (output truncated to fit token budget)";
    let available = max_bytes.saturating_sub(notice.len());
    // Find the last char boundary at or before `available` to avoid
    // panicking on multi-byte UTF-8 sequences.
    let safe_end = floor_char_boundary(&output, available);
    // Prefer cutting at a line boundary for cleaner output.
    let cut_point = output[..safe_end].rfind('\n').unwrap_or(safe_end);
    format!("{}{notice}", &output[..cut_point])
}

/// Find the largest byte index `<= pos` that is a char boundary.
///
/// Equivalent to `str::floor_char_boundary` (stable in Rust 1.91+, but our
/// MSRV is 1.85).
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

/// Extract the first `len` characters of a commit hash for display.
///
/// Returns the full hash if it is shorter than `len`.
#[must_use]
pub fn short_hash(hash: &str, len: usize) -> &str {
    &hash[..floor_char_boundary(hash, len.min(hash.len()))]
}

/// Extract the YYYY-MM-DD date portion from an RFC 3339 timestamp string.
///
/// Returns the full string if no T separator is found.
#[must_use]
pub fn extract_date(timestamp: &str) -> &str {
    timestamp.split('T').next().unwrap_or(timestamp)
}

// ── Compact formatters (shared by CLI and MCP) ─────────────────────────

use std::fmt::Write;

use crate::LoryAtom;
use crate::query::engine::{ConstraintResult, DirectiveResult, RejectionResult};

/// Write a single atom in human-readable export format to `out`.
///
/// Includes date, short hash, intent, constraints (C:), rejections (R:),
/// and directives (D:). Used by the export command's "human" format.
pub fn format_human_atom(out: &mut String, atom: &LoryAtom) {
    let hash = short_hash(&atom.commit_hash, 7);
    let date = atom.timestamp.format("%Y-%m-%d");
    let _ = writeln!(out, "[{date} {hash}] {}", sanitize(&atom.intent));
    for c in &atom.constraints {
        let _ = writeln!(out, "  C: {}", sanitize(c));
    }
    for r in &atom.rejected {
        let _ = writeln!(
            out,
            "  R: {} \u{2192} {}",
            sanitize(&r.alternative),
            sanitize(&r.reason)
        );
    }
    for d in &atom.directives {
        let _ = writeln!(out, "  D: {}", sanitize(d));
    }
}

/// Write a single atom in compact format to `out`.
///
/// When `compacted` is true, a `[compacted]` marker is appended to the header.
pub fn format_compact_atom(out: &mut String, atom: &LoryAtom, compacted: bool) {
    let hash = short_hash(&atom.commit_hash, 7);
    let date = atom.timestamp.format("%Y-%m-%d");
    let compacted_tag = if compacted { " [compacted]" } else { "" };
    let _ = writeln!(
        out,
        "[{date} {hash}]{compacted_tag} {}",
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
            let _ = writeln!(out, "  R: {alt} \u{2192} {}", sanitize(&r.reason));
        }
    }

    for d in &atom.directives {
        let _ = writeln!(out, "  D: {}", sanitize(d));
    }

    for t in &atom.tested {
        let _ = writeln!(out, "  T: {}", sanitize(t));
    }
    for t in &atom.not_tested {
        let _ = writeln!(out, "  NT: {}", sanitize(t));
    }

    for rel in &atom.related {
        let short = short_hash(&rel.commit_hash, 7);
        let _ = writeln!(out, "  {}: {short}", rel.kind.compact_tag());
    }

    let meta: Vec<_> = [
        atom.confidence.as_ref().map(|c| format!("confidence={c}")),
        atom.scope_risk.as_ref().map(|s| format!("scope-risk={s}")),
        atom.reversibility
            .as_ref()
            .map(|r| format!("reversibility={r}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !meta.is_empty() {
        let _ = writeln!(out, "  {}", meta.join(" "));
    }
}

/// Format constraint results in compact form.
pub fn format_constraints_compact(results: &[ConstraintResult]) -> String {
    let mut out = String::new();
    for cr in results {
        let hash = short_hash(&cr.record.commit_hash, 7);
        let date = extract_date(&cr.record.timestamp);
        let stale = if cr.is_stale { " [stale]" } else { "" };
        let _ = writeln!(
            out,
            "C: {} ({hash} {date}){stale}",
            sanitize(&cr.record.content)
        );
    }
    out
}

/// Format rejection results in compact form.
pub fn format_rejections_compact(results: &[RejectionResult]) -> String {
    let mut out = String::new();
    for rr in results {
        let hash = short_hash(&rr.record.commit_hash, 7);
        let date = extract_date(&rr.record.timestamp);
        let alt = sanitize(&rr.record.alternative);
        if rr.record.reason.is_empty() {
            let _ = writeln!(out, "R: {alt} ({hash} {date})");
        } else {
            let _ = writeln!(
                out,
                "R: {alt} \u{2192} {} ({hash} {date})",
                sanitize(&rr.record.reason)
            );
        }
    }
    out
}

/// Format directive results in compact form.
pub fn format_directives_compact(results: &[DirectiveResult]) -> String {
    let mut out = String::new();
    for dr in results {
        let hash = short_hash(&dr.record.commit_hash, 7);
        let date = extract_date(&dr.record.timestamp);
        let _ = writeln!(out, "D: {} ({hash} {date})", sanitize(&dr.record.content));
    }
    out
}

/// Format a review report in compact text form.
///
/// Shared by both CLI (compact format) and MCP (default output).
pub fn format_review_compact(report: &crate::review::ReviewReport) -> String {
    use crate::review::{FindingKind, ReviewSeverity};
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Review: {} violations, {} warnings",
        report.violation_count, report.warning_count,
    );

    for finding in &report.findings {
        let severity = match finding.severity {
            ReviewSeverity::Violation => "VIOLATION",
            ReviewSeverity::Warning => "WARNING",
        };

        match &finding.kind {
            FindingKind::ConstraintViolation {
                content,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: C \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path),
                    sanitize(content),
                    finding.match_score,
                );
            }
            FindingKind::RejectionReimplemented {
                alternative,
                reason,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: R \"{}\" | \"{}\" ({short}) score={:.2}",
                    sanitize(&finding.diff_path),
                    sanitize(alternative),
                    sanitize(reason),
                    finding.match_score,
                );
            }
            FindingKind::DirectiveRelevant {
                content,
                commit_hash,
                ..
            } => {
                let short = short_hash(commit_hash, 7);
                let _ = writeln!(
                    out,
                    "{severity} {}: D \"{}\" ({short})",
                    sanitize(&finding.diff_path),
                    sanitize(content),
                );
            }
        }
    }

    out.trim_end().to_string()
}

// ── Stale / coverage compact formatters ──────────────────────────────

use crate::query::engine::CoverageReport;
use crate::stale::{StaleFinding, StaleReason};

/// Format stale findings in compact form.
pub fn format_stale_compact(findings: &[StaleFinding<'_>]) -> String {
    let mut out = String::new();
    for f in findings {
        let hash = short_hash(&f.atom.commit_hash, 7);
        let date = f.atom.timestamp.format("%Y-%m-%d");

        let label = match &f.reason {
            StaleReason::Contradicted { .. } => "CONTRADICTED",
            StaleReason::TimeBased { .. } | StaleReason::CodeDrift { .. } => "STALE",
        };

        let _ = writeln!(
            out,
            "{label} ({:.2}) {hash} {date}: {}",
            f.score,
            sanitize(&f.atom.intent)
        );
        let _ = writeln!(out, "  {}", sanitize(&f.explanation));
    }
    out
}

/// Format a coverage report in compact form.
pub fn format_coverage_compact(report: &CoverageReport) -> String {
    let mut out = String::new();
    let covered_count = report.covered.len();
    let _ = writeln!(out, "coverage: {covered_count} files with lory context");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_ansi_escape_sequences() {
        let input = "\x1b[31mRED\x1b[0m normal";
        assert_eq!(sanitize(input), "RED normal");
    }

    #[test]
    fn sanitize_preserves_newline_and_tab() {
        let input = "line1\nline2\ttab";
        assert_eq!(sanitize(input), input);
    }

    #[test]
    fn sanitize_strips_null_bytes() {
        let input = "before\x00after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_preserves_unicode() {
        let input = "日本語 émojis";
        assert_eq!(sanitize(input), input);
    }

    #[test]
    fn sanitize_strips_osc_sequence_with_bel() {
        // OSC: ESC ] ... BEL
        let input = "before\x1b]0;evil title\x07after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_osc_sequence_with_st() {
        // OSC: ESC ] ... ESC backslash (ST)
        let input = "before\x1b]0;evil title\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_dcs_sequence() {
        // DCS: ESC P ... ST
        let input = "before\x1bPmalicious\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_apc_sequence() {
        // APC: ESC _ ... ST
        let input = "before\x1b_payload\x07after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_pm_sequence() {
        // PM: ESC ^ ... ST
        let input = "before\x1b^payload\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_bidi_and_zero_width_chars() {
        // BiDi overrides and zero-width characters must be stripped
        let input = "hello\u{202A}\u{202E}\u{200B}\u{FEFF}\u{2066}world";
        assert_eq!(sanitize(input), "helloworld");
    }

    #[test]
    fn short_hash_handles_multibyte_utf8() {
        // Emoji is 4 bytes — slicing at len=2 must not panic
        let result = short_hash("\u{1F600}abc", 2);
        assert_eq!(result, ""); // floor_char_boundary rounds down to 0
    }

    #[test]
    fn apply_token_budget_returns_short_output_unchanged() {
        let output = "short".to_string();
        assert_eq!(apply_token_budget(output.clone(), 100), output);
    }

    #[test]
    fn apply_token_budget_truncates_long_output() {
        let output = "a\nb\nc\nd\ne\nf\n".to_string();
        let result = apply_token_budget(output, 2);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn apply_token_budget_does_not_panic_on_multibyte_utf8() {
        let output = "日本語テスト".to_string();
        let result = apply_token_budget(output, 1);
        assert!(result.contains("truncated"));
    }
}
