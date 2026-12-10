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

/// Render JSON output within a token budget without cutting through the
/// JSON text (lory-3gto).
///
/// [`apply_token_budget`] cuts at a line boundary and appends a notice,
/// which turns JSON into an unparseable fragment. JSON callers pass
/// `render(cap)` instead: a complete document in which every list keeps at
/// most `cap` items. `len` is the longest list's length, so `render(len)` is
/// the full output. See [`largest_fitting_cap`] for how `cap` is chosen.
pub fn fit_json_to_budget(max_tokens: u32, len: usize, render: impl Fn(usize) -> String) -> String {
    largest_fitting_cap(max_tokens, len, render).1
}

/// The largest `cap` in `0..=len` whose `render(cap)` fits the token budget,
/// with that rendering. Callers that fill one list before another use the
/// returned cap to spend the remaining budget on the second list.
///
/// Found by binary search, which relies on the output growing with `cap`.
/// If even `render(0)` exceeds the budget, `(0, render(0))` is returned
/// anyway: valid JSON over budget is more useful to a parser than a
/// fragment within it.
pub fn largest_fitting_cap(
    max_tokens: u32,
    len: usize,
    render: impl Fn(usize) -> String,
) -> (usize, String) {
    let max_bytes = (max_tokens.saturating_mul(CHARS_PER_TOKEN)) as usize;
    let full = render(len);
    if full.len() <= max_bytes {
        return (len, full);
    }
    // Find the first cap that does not fit; `render(len)` is known not to.
    // `best` holds the largest cap seen to fit so far, with its output.
    let (mut lo, mut hi) = (0, len);
    let mut best = None;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let out = render(mid);
        if out.len() <= max_bytes {
            best = Some((mid, out));
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    best.unwrap_or_else(|| (0, render(0)))
}

/// The `"truncated"` value for JSON whose lists were cut by
/// [`fit_json_to_budget`]: `{"<list>": {"shown": n, "total": m}}` for every
/// list given as `(name, shown, total)` with `shown < total`. Returns `None`
/// when nothing was cut, so callers can omit the key and leave untruncated
/// output unchanged.
#[must_use]
pub fn json_truncation(lists: &[(&str, usize, usize)]) -> Option<serde_json::Value> {
    let cut: serde_json::Map<String, serde_json::Value> = lists
        .iter()
        .filter(|(_, shown, total)| shown < total)
        .map(|(name, shown, total)| {
            (
                (*name).to_string(),
                serde_json::json!({ "shown": shown, "total": total }),
            )
        })
        .collect();
    (!cut.is_empty()).then_some(serde_json::Value::Object(cut))
}

/// Find the largest byte index `<= pos` that is a char boundary.
///
/// Equivalent to `str::floor_char_boundary` (stable in Rust 1.91+, but our
/// MSRV is 1.89).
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
pub fn format_export_atom_human(out: &mut String, atom: &LoryAtom) {
    let hash = short_hash(&atom.commit_hash, 7);
    let date = crate::time::format_date(atom.timestamp);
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
    let date = crate::time::format_date(atom.timestamp);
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
    let _ = write!(
        out,
        "Review: {} violations, {} warnings",
        report.violation_count, report.warning_count,
    );
    // Say when the list is a prefix, so an agent does not mistake the
    // capped findings for all of them (lory-ygj1).
    if report.dropped_findings() > 0 {
        let _ = write!(
            out,
            " (showing {} of {})",
            report.findings.len(),
            report.total_findings
        );
    }
    out.push('\n');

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
        let date = crate::time::format_date(f.atom.timestamp);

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
        let date = crate::time::format_date(fc.latest_atom);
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

    // ── format_review_compact: cap visibility (lory-ygj1) ────────────────

    fn review_with_one_finding(total_findings: usize) -> crate::review::ReviewReport {
        use crate::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
        ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "HEAD".to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
            findings: vec![ReviewFinding {
                kind: FindingKind::DirectiveRelevant {
                    content: "Keep the cache warm".to_string(),
                    commit_hash: "a1b2c3d4e5f6789".to_string(),
                    timestamp: "2024-03-15T10:30:00+00:00".to_string(),
                },
                severity: ReviewSeverity::Warning,
                diff_path: "src/lib.rs".to_string(),
                match_score: 1.0,
                explanation: "Directive applies".to_string(),
            }],
            total_findings,
            violation_count: 0,
            warning_count: total_findings,
        }
    }

    #[test]
    fn review_compact_says_when_findings_were_dropped() {
        let out = format_review_compact(&review_with_one_finding(120));
        assert_eq!(
            out.lines().next().unwrap(),
            "Review: 0 violations, 120 warnings (showing 1 of 120)"
        );
    }

    #[test]
    fn review_compact_header_unchanged_when_nothing_was_dropped() {
        let out = format_review_compact(&review_with_one_finding(1));
        assert_eq!(
            out.lines().next().unwrap(),
            "Review: 0 violations, 1 warnings"
        );
    }

    // ── fit_json_to_budget / json_truncation (lory-3gto) ─────────────────

    /// A JSON object whose `items` list holds the first `cap` of `n` items.
    fn render_items(n: usize, cap: usize) -> String {
        let items: Vec<String> = (0..n.min(cap)).map(|i| format!("item-{i:04}")).collect();
        let mut obj = serde_json::json!({ "items": items });
        if let Some(t) = json_truncation(&[("items", items.len(), n)]) {
            obj["truncated"] = t;
        }
        serde_json::to_string_pretty(&obj).unwrap()
    }

    #[test]
    fn fit_json_to_budget_returns_full_output_when_it_fits() {
        let full = render_items(3, 3);
        assert_eq!(
            fit_json_to_budget(10_000, 3, |cap| render_items(3, cap)),
            full
        );
        assert!(!full.contains("truncated"));
    }

    #[test]
    fn fit_json_to_budget_keeps_the_largest_cap_that_fits() {
        let max_tokens = 40; // 160 bytes
        let max_bytes = (max_tokens * CHARS_PER_TOKEN) as usize;
        let out = fit_json_to_budget(max_tokens, 100, |cap| render_items(100, cap));

        let parsed: serde_json::Value = serde_json::from_str(&out).expect("must stay valid JSON");
        assert!(out.len() <= max_bytes, "{} bytes > {max_bytes}", out.len());
        let shown = parsed["items"].as_array().unwrap().len();
        assert!(shown > 0, "some items fit into 160 bytes");
        assert_eq!(
            parsed["items"][0], "item-0000",
            "items are dropped from the end"
        );
        assert_eq!(parsed["truncated"]["items"]["shown"], shown);
        assert_eq!(parsed["truncated"]["items"]["total"], 100);
        // One more item would not have fit.
        assert!(render_items(100, shown + 1).len() > max_bytes);
    }

    #[test]
    fn fit_json_to_budget_returns_valid_json_even_when_nothing_fits() {
        let out = fit_json_to_budget(1, 50, |cap| render_items(50, cap));
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("must stay valid JSON");
        assert_eq!(parsed["items"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["truncated"]["items"]["total"], 50);
    }

    #[test]
    fn largest_fitting_cap_reports_the_cap_it_chose() {
        let (cap, out) = largest_fitting_cap(40, 100, |cap| render_items(100, cap));
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["items"].as_array().unwrap().len(), cap);
        assert_eq!(
            largest_fitting_cap(10_000, 3, |cap| render_items(3, cap)).0,
            3
        );
        assert_eq!(largest_fitting_cap(1, 50, |cap| render_items(50, cap)).0, 0);
    }

    #[test]
    fn json_truncation_lists_only_cut_lists() {
        assert_eq!(json_truncation(&[("a", 3, 3), ("b", 0, 0)]), None);
        assert_eq!(
            json_truncation(&[("a", 3, 3), ("b", 2, 9)]),
            Some(serde_json::json!({ "b": { "shown": 2, "total": 9 } }))
        );
    }

    // ── Compact formatter tests ──────────────────────────────────────────

    use crate::atom::{Confidence, RelationshipKind, Reversibility, ScopeRisk};
    use crate::index::store::{ConstraintRecord, DirectiveRecord, RejectionRecord};
    use crate::query::engine::{
        ConstraintResult, CoverageReport, DirectiveResult, FileCoverage, RejectionResult,
    };
    use crate::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
    use crate::stale::{StaleFinding, StaleReason};
    use crate::test_fixtures::TestAtomBuilder;

    #[test]
    fn format_compact_atom_includes_all_sections() {
        let atom = TestAtomBuilder::new()
            .commit_hash("abcdef1234567")
            .intent("Refactor auth module")
            .constraints(&["Must preserve backwards compat"])
            .rejected(&[("Use global mutex", "Deadlock risk")])
            .directives(&["Inherit retry config from engine"])
            .tested(&["Unit tests for login flow"])
            .not_tested(&["Concurrent session handling"])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(Reversibility::Clean)
            .related("deadbeef1234567", RelationshipKind::Supersedes)
            .build();

        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);

        assert!(
            out.contains("[2024-03-15 abcdef1]"),
            "should contain date+hash header"
        );
        assert!(
            out.contains("Refactor auth module"),
            "should contain intent"
        );
        assert!(
            out.contains("C: Must preserve backwards compat"),
            "should contain constraint"
        );
        assert!(
            out.contains("R: Use global mutex \u{2192} Deadlock risk"),
            "should contain rejection with arrow"
        );
        assert!(
            out.contains("D: Inherit retry config from engine"),
            "should contain directive"
        );
        assert!(
            out.contains("T: Unit tests for login flow"),
            "should contain tested"
        );
        assert!(
            out.contains("NT: Concurrent session handling"),
            "should contain not-tested"
        );
        assert!(
            out.contains("SUP: deadbee"),
            "should contain related with compact tag"
        );
        assert!(out.contains("confidence=high"), "should contain confidence");
        assert!(
            out.contains("scope-risk=narrow"),
            "should contain scope-risk"
        );
        assert!(
            out.contains("reversibility=clean"),
            "should contain reversibility"
        );
        assert!(
            !out.contains("[compacted]"),
            "should not contain compacted marker"
        );
    }

    #[test]
    fn format_compact_atom_compacted_marker() {
        let atom = TestAtomBuilder::new().intent("Compacted commit").build();

        let mut out = String::new();
        format_compact_atom(&mut out, &atom, true);

        assert!(
            out.contains("[compacted]"),
            "should contain compacted marker"
        );
    }

    #[test]
    fn format_compact_atom_empty_sections() {
        let atom = TestAtomBuilder::new().intent("Minimal commit").build();

        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);

        assert!(out.contains("Minimal commit"), "should contain intent");
        assert!(!out.contains("C:"), "should not contain constraint prefix");
        assert!(!out.contains("R:"), "should not contain rejection prefix");
        assert!(!out.contains("D:"), "should not contain directive prefix");
        assert!(!out.contains("T:"), "should not contain tested prefix");
        assert!(!out.contains("NT:"), "should not contain not-tested prefix");
        assert!(!out.contains("confidence="), "should not contain metadata");
    }

    #[test]
    fn format_compact_atom_rejection_without_reason() {
        let atom = TestAtomBuilder::new()
            .intent("Test rejection no reason")
            .rejected(&[("Some alternative", "")])
            .build();

        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);

        assert!(
            out.contains("R: Some alternative"),
            "should contain alternative"
        );
        assert!(
            !out.contains("\u{2192}"),
            "should not contain arrow when reason is empty"
        );
    }

    #[test]
    fn format_constraints_compact_basic() {
        let results = vec![
            ConstraintResult {
                record: ConstraintRecord {
                    content: "Must use parameterized SQL".to_string(),
                    commit_hash: "abc1234567890".to_string(),
                    timestamp: "2024-06-10T14:00:00Z".to_string(),
                    confidence: Some("high".to_string()),
                    content_hash: None,
                },
                is_stale: false,
            },
            ConstraintResult {
                record: ConstraintRecord {
                    content: "No global mutable state".to_string(),
                    commit_hash: "def4567890abc".to_string(),
                    timestamp: "2024-05-01T09:00:00Z".to_string(),
                    confidence: None,
                    content_hash: None,
                },
                is_stale: true,
            },
        ];

        let out = format_constraints_compact(&results);

        assert!(
            out.contains("C: Must use parameterized SQL (abc1234 2024-06-10)"),
            "should contain first constraint with hash and date"
        );
        assert!(
            out.contains("C: No global mutable state (def4567 2024-05-01) [stale]"),
            "should contain stale marker for second constraint"
        );
    }

    #[test]
    fn format_constraints_compact_empty() {
        let out = format_constraints_compact(&[]);
        assert!(out.is_empty(), "empty input should produce empty output");
    }

    #[test]
    fn format_rejections_compact_with_reason() {
        let results = vec![RejectionResult {
            record: RejectionRecord {
                alternative: "Use Redis for caching".to_string(),
                reason: "Adds infrastructure dependency".to_string(),
                commit_hash: "1234567890abc".to_string(),
                timestamp: "2024-07-20T10:00:00Z".to_string(),
                content_hash: None,
            },
        }];

        let out = format_rejections_compact(&results);

        assert!(
            out.contains("R: Use Redis for caching \u{2192} Adds infrastructure dependency (1234567 2024-07-20)"),
            "should contain rejection with arrow separator and metadata"
        );
    }

    #[test]
    fn format_rejections_compact_without_reason() {
        let results = vec![RejectionResult {
            record: RejectionRecord {
                alternative: "Monorepo approach".to_string(),
                reason: String::new(),
                commit_hash: "fedcba9876543".to_string(),
                timestamp: "2024-04-15T08:00:00Z".to_string(),
                content_hash: None,
            },
        }];

        let out = format_rejections_compact(&results);

        assert!(
            out.contains("R: Monorepo approach (fedcba9 2024-04-15)"),
            "should contain rejection without arrow when reason is empty"
        );
        assert!(
            !out.contains("\u{2192}"),
            "should not contain arrow separator"
        );
    }

    #[test]
    fn format_rejections_compact_empty() {
        let out = format_rejections_compact(&[]);
        assert!(out.is_empty(), "empty input should produce empty output");
    }

    #[test]
    fn format_directives_compact_basic() {
        let results = vec![DirectiveResult {
            record: DirectiveRecord {
                content: "If adding HTTP calls, inherit retry config".to_string(),
                commit_hash: "aabbccdd11223".to_string(),
                timestamp: "2024-08-05T12:00:00Z".to_string(),
                content_hash: None,
            },
        }];

        let out = format_directives_compact(&results);

        assert!(
            out.contains("D: If adding HTTP calls, inherit retry config (aabbccd 2024-08-05)"),
            "should contain directive with hash and date"
        );
    }

    #[test]
    fn format_directives_compact_empty() {
        let out = format_directives_compact(&[]);
        assert!(out.is_empty(), "empty input should produce empty output");
    }

    #[test]
    fn format_review_compact_with_findings() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "HEAD".to_string(),
            changed_files: vec!["src/auth.rs".to_string()],
            findings: vec![
                ReviewFinding {
                    kind: FindingKind::ConstraintViolation {
                        content: "Must use parameterized SQL".to_string(),
                        commit_hash: "abc1234567890".to_string(),
                        timestamp: "2024-06-10T14:00:00Z".to_string(),
                        matched_keywords: vec!["sql".to_string()],
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: "src/db.rs".to_string(),
                    match_score: 0.85,
                    explanation: "Constraint may be violated".to_string(),
                },
                ReviewFinding {
                    kind: FindingKind::RejectionReimplemented {
                        alternative: "Use global cache".to_string(),
                        reason: "Memory pressure".to_string(),
                        commit_hash: "def4567890abc".to_string(),
                        timestamp: "2024-05-01T09:00:00Z".to_string(),
                        matched_keywords: vec!["cache".to_string()],
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: "src/cache.rs".to_string(),
                    match_score: 0.72,
                    explanation: "Rejected approach may be re-implemented".to_string(),
                },
                ReviewFinding {
                    kind: FindingKind::DirectiveRelevant {
                        content: "Check retry config".to_string(),
                        commit_hash: "fed9876543210".to_string(),
                        timestamp: "2024-04-01T08:00:00Z".to_string(),
                    },
                    severity: ReviewSeverity::Warning,
                    diff_path: "src/http.rs".to_string(),
                    match_score: 0.60,
                    explanation: "Directive applies to changed file".to_string(),
                },
            ],
            total_findings: 3,
            violation_count: 2,
            warning_count: 1,
        };

        let out = format_review_compact(&report);

        assert!(
            out.contains("Review: 2 violations, 1 warnings"),
            "should contain summary line"
        );
        assert!(
            out.contains(
                "VIOLATION src/db.rs: C \"Must use parameterized SQL\" (abc1234) score=0.85"
            ),
            "should contain constraint violation"
        );
        assert!(
            out.contains("VIOLATION src/cache.rs: R \"Use global cache\" | \"Memory pressure\" (def4567) score=0.72"),
            "should contain rejection reimplemented"
        );
        assert!(
            out.contains("WARNING src/http.rs: D \"Check retry config\" (fed9876)"),
            "should contain directive warning"
        );
    }

    #[test]
    fn format_review_compact_no_findings() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "HEAD".to_string(),
            changed_files: vec![],
            findings: vec![],
            total_findings: 0,
            violation_count: 0,
            warning_count: 0,
        };

        let out = format_review_compact(&report);

        assert!(
            out.contains("Review: 0 violations, 0 warnings"),
            "should show zero counts"
        );
    }

    #[test]
    fn format_stale_compact_time_based() {
        let atom = TestAtomBuilder::new()
            .commit_hash("stale123456789")
            .intent("Old constraint about auth")
            .build();

        let findings = vec![StaleFinding {
            atom: &atom,
            score: 0.75,
            reason: StaleReason::TimeBased { days_old: 180 },
            explanation: "Constraint is 180 days old".to_string(),
        }];

        let out = format_stale_compact(&findings);

        assert!(
            out.contains("STALE (0.75) stale12 2024-03-15: Old constraint about auth"),
            "should contain STALE label with score, hash, date, and intent"
        );
        assert!(
            out.contains("Constraint is 180 days old"),
            "should contain explanation"
        );
    }

    #[test]
    fn format_stale_compact_contradicted() {
        let atom = TestAtomBuilder::new()
            .commit_hash("contra12345678")
            .intent("Rejected caching approach")
            .build();

        let findings = vec![StaleFinding {
            atom: &atom,
            score: 0.50,
            reason: StaleReason::Contradicted {
                by_commit: "newer123".to_string(),
            },
            explanation: "Later commit re-implemented this".to_string(),
        }];

        let out = format_stale_compact(&findings);

        assert!(
            out.contains("CONTRADICTED (0.50) contra1 2024-03-15: Rejected caching approach"),
            "should contain CONTRADICTED label"
        );
        assert!(
            out.contains("Later commit re-implemented this"),
            "should contain explanation"
        );
    }

    #[test]
    fn format_stale_compact_code_drift() {
        let atom = TestAtomBuilder::new()
            .commit_hash("drift123456789")
            .intent("Module structure constraint")
            .build();

        let findings = vec![StaleFinding {
            atom: &atom,
            score: 0.90,
            reason: StaleReason::CodeDrift { drift_ratio: 0.80 },
            explanation: "80% of files have changed since constraint".to_string(),
        }];

        let out = format_stale_compact(&findings);

        assert!(
            out.contains("STALE (0.90) drift12 2024-03-15: Module structure constraint"),
            "CodeDrift should use STALE label"
        );
    }

    #[test]
    fn format_stale_compact_empty() {
        let out = format_stale_compact(&[]);
        assert!(out.is_empty(), "empty input should produce empty output");
    }

    #[test]
    fn format_coverage_compact_with_covered_and_uncovered() {
        let ts = crate::time::parse_rfc3339("2024-08-01T10:00:00Z").unwrap();

        let report = CoverageReport {
            covered: vec![
                FileCoverage {
                    path: "src/auth.rs".to_string(),
                    atom_count: 5,
                    latest_atom: ts,
                },
                FileCoverage {
                    path: "src/db.rs".to_string(),
                    atom_count: 2,
                    latest_atom: ts,
                },
            ],
            uncovered: vec!["src/utils.rs".to_string(), "src/config.rs".to_string()],
            total_files: 4,
        };

        let out = format_coverage_compact(&report);

        assert!(
            out.contains("coverage: 2 files with lory context"),
            "should contain covered file count"
        );
        assert!(
            out.contains("src/auth.rs 5 atoms (latest: 2024-08-01)"),
            "should contain first file with atom count and date"
        );
        assert!(
            out.contains("src/db.rs 2 atoms (latest: 2024-08-01)"),
            "should contain second file"
        );
        assert!(
            out.contains("uncovered: 2"),
            "should contain uncovered count"
        );
    }

    #[test]
    fn format_coverage_compact_no_uncovered() {
        let ts = crate::time::parse_rfc3339("2024-08-01T10:00:00Z").unwrap();

        let report = CoverageReport {
            covered: vec![FileCoverage {
                path: "src/main.rs".to_string(),
                atom_count: 1,
                latest_atom: ts,
            }],
            uncovered: vec![],
            total_files: 1,
        };

        let out = format_coverage_compact(&report);

        assert!(
            out.contains("coverage: 1 files with lory context"),
            "should contain covered count"
        );
        assert!(
            !out.contains("uncovered:"),
            "should not contain uncovered line when empty"
        );
    }

    #[test]
    fn format_coverage_compact_empty() {
        let report = CoverageReport {
            covered: vec![],
            uncovered: vec![],
            total_files: 0,
        };

        let out = format_coverage_compact(&report);

        assert!(
            out.contains("coverage: 0 files with lory context"),
            "should show zero covered files"
        );
        assert!(
            !out.contains("uncovered:"),
            "should not contain uncovered line when empty"
        );
    }
}
