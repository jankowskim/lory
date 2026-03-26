//! Output formatters for lory CLI commands.
//!
//! Implements the three output formats from spec Section 7.3:
//! - **Human**: Rich, readable text with unicode decorators
//! - **JSON**: Serialized `Vec<LoryAtom>` via `serde_json`
//! - **Compact**: Minimal high-density text for agent context windows
//!
//! # Security
//!
//! Human and compact formatters strip ASCII control characters (0x00–0x1F
//! except newline/tab) from commit messages to prevent terminal escape
//! sequence injection. JSON output is safe because `serde_json` escapes
//! control characters to `\uXXXX` sequences.

use std::fmt::Write;

use lory_core::LoryAtom;
use lory_core::query::engine::{
    ConstraintResult, CoverageReport, DirectiveResult, RejectionResult,
};
use lory_core::review::{FindingKind, ReviewReport, ReviewSeverity};

use super::Format;

/// Format a slice of atom references according to the chosen output format.
///
/// Returns a string without trailing newline — callers should use `println!`.
pub fn format_atoms_scored(atoms: &[&LoryAtom], format: Format) -> String {
    let raw = match format {
        Format::Human => {
            let mut out = String::new();
            for (i, atom) in atoms.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                format_human_atom(&mut out, atom);
            }
            out
        }
        Format::Json => serde_json::to_string_pretty(atoms)
            .unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}")),
        Format::Compact => {
            let mut out = String::new();
            for atom in atoms {
                format_compact_atom(&mut out, atom);
            }
            out
        }
    };
    raw.trim_end().to_string()
}

/// Format the "no results" message for a given path.
pub fn format_no_results(paths: &str, format: Format) -> String {
    match format {
        Format::Json => "[]".to_string(),
        Format::Human | Format::Compact => {
            format!("No lory context found for {paths}")
        }
    }
}

/// Format the "no results" message for a named query type.
pub fn format_no_results_named(query_type: &str, paths: &str, format: Format) -> String {
    match format {
        Format::Json => "[]".to_string(),
        Format::Human | Format::Compact => {
            format!("No {query_type} found for {paths}")
        }
    }
}

// ── Constraints formatter ───────────────────────────────────────────────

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
        let short_hash = &cr.record.commit_hash[..7.min(cr.record.commit_hash.len())];
        let date = format_timestamp_date(&cr.record.timestamp);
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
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

// ── Rejections formatter ────────────────────────────────────────────────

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
        let short_hash = &rr.record.commit_hash[..7.min(rr.record.commit_hash.len())];
        let date = format_timestamp_date(&rr.record.timestamp);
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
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
                "R: {alt} → {} ({short_hash} {date})",
                sanitize(&rr.record.reason)
            );
        }
    }
    out
}

// ── Directives formatter ────────────────────────────────────────────────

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
        let short_hash = &dr.record.commit_hash[..7.min(dr.record.commit_hash.len())];
        let date = format_timestamp_date(&dr.record.timestamp);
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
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

// ── Coverage formatter ──────────────────────────────────────────────────

/// Format a coverage report.
pub fn format_coverage(report: &CoverageReport, format: Format) -> String {
    let raw = match format {
        Format::Human => format_coverage_human(report),
        Format::Json => format_coverage_json(report),
        Format::Compact => format_coverage_compact(report),
    };
    raw.trim_end().to_string()
}

fn format_coverage_human(report: &CoverageReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Lory Coverage");
    let _ = writeln!(out, "{}", "═".repeat(40));
    out.push('\n');

    let covered_count = report.covered.len();
    let total = report.total_files;
    let _ = writeln!(
        out,
        "Coverage: {covered_count}/{total} files ({:.1}%)",
        report.coverage_pct
    );

    // Visual bar
    let bar_width = 20;
    let filled = if total == 0 {
        0
    } else {
        (covered_count * bar_width).div_ceil(total).min(bar_width)
    };
    let empty = bar_width - filled;
    let _ = writeln!(
        out,
        "{}{} {:.1}%",
        "█".repeat(filled),
        "░".repeat(empty),
        report.coverage_pct
    );
    out.push('\n');

    // Per-file detail from CoverageReport's Display impl
    let _ = write!(out, "{report}");
    out
}

fn format_coverage_json(report: &CoverageReport) -> String {
    let covered: Vec<serde_json::Value> = report
        .covered
        .iter()
        .map(|fc| {
            serde_json::json!({
                "path": fc.path,
                "atom_count": fc.atom_count,
                "latest_atom": fc.latest_atom.to_rfc3339(),
            })
        })
        .collect();
    let obj = serde_json::json!({
        "total_files": report.total_files,
        "covered_files": report.covered.len(),
        "coverage_pct": report.coverage_pct,
        "covered": covered,
        "uncovered": report.uncovered,
    });
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
}

fn format_coverage_compact(report: &CoverageReport) -> String {
    let mut out = String::new();
    let covered_count = report.covered.len();
    let _ = writeln!(
        out,
        "coverage: {covered_count}/{} ({:.1}%)",
        report.total_files, report.coverage_pct
    );
    for fc in &report.covered {
        let date = fc.latest_atom.format("%Y-%m-%d");
        let _ = writeln!(
            out,
            "  {} {} atoms (latest: {date})",
            fc.path, fc.atom_count
        );
    }
    if !report.uncovered.is_empty() {
        let _ = writeln!(out, "uncovered: {}", report.uncovered.len());
    }
    out
}

// ── Token budget helper ─────────────────────────────────────────────────

/// Approximate chars per token (conservative, from spec Section 7.2).
const CHARS_PER_TOKEN: u32 = 4;

/// Truncate output to fit within a token budget.
///
/// If the output exceeds the budget, truncates and appends a summary.
/// Returns the original string if it fits within budget.
///
/// Truncation is UTF-8 safe — it never splits a multi-byte character.
pub fn apply_token_budget(output: String, max_tokens: u32) -> String {
    let max_bytes = (max_tokens * CHARS_PER_TOKEN) as usize;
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
/// Equivalent to `str::floor_char_boundary` (stable in Rust 1.82+).
fn floor_char_boundary(s: &str, pos: usize) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    // Walk backwards from `pos` until we find a byte that is not a
    // UTF-8 continuation byte (0b10xxxxxx).
    let mut i = pos;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

// ── Helpers ─────────────────────────────────────────────────────────────

/// Extract YYYY-MM-DD from an RFC 3339 timestamp string.
fn format_timestamp_date(timestamp: &str) -> String {
    // Timestamps are RFC 3339, e.g., "2024-03-15T10:30:00+00:00"
    timestamp.split('T').next().unwrap_or(timestamp).to_string()
}

/// Strip ASCII control characters that could inject terminal escape sequences.
///
/// Preserves newline (0x0A) and tab (0x09) but removes everything else in
/// the 0x00–0x1F range plus DEL (0x7F). This prevents ANSI escape sequences
/// (which start with ESC = 0x1B) from reaching the terminal.
fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            // Keep printable chars, newline, tab
            !c.is_ascii_control() || c == '\n' || c == '\t'
        })
        .collect()
}

/// Human-readable format with unicode decorators.
///
/// ```text
/// ═══ a1b2c3d (2024-03-15) ═══
/// Prevent silent session drops
/// Constraints:
///   • Auth service does not support token introspection
/// Rejected alternatives:
///   ✗ Extend token TTL to 24h → security policy violation
/// Directives:
///   ⚠ Error handling is intentionally broad
/// Confidence: high | Scope risk: narrow | Reversibility: clean
/// ```
fn format_human_atom(out: &mut String, atom: &LoryAtom) {
    let short_hash = &atom.commit_hash[..7.min(atom.commit_hash.len())];
    let date = atom.timestamp.format("%Y-%m-%d");
    let _ = writeln!(out, "═══ {short_hash} ({date}) ═══");
    let _ = writeln!(out, "{}", sanitize(&atom.intent));

    if let Some(ref body) = atom.body {
        let _ = writeln!(out, "{}", sanitize(body));
    }

    if !atom.constraints.is_empty() {
        out.push_str("Constraints:\n");
        for c in &atom.constraints {
            let _ = writeln!(out, "  • {}", sanitize(c));
        }
    }

    if !atom.rejected.is_empty() {
        out.push_str("Rejected alternatives:\n");
        for r in &atom.rejected {
            let alt = sanitize(&r.alternative);
            if r.reason.is_empty() {
                let _ = writeln!(out, "  ✗ {alt}");
            } else {
                let _ = writeln!(out, "  ✗ {alt} → {}", sanitize(&r.reason));
            }
        }
    }

    if !atom.directives.is_empty() {
        out.push_str("Directives:\n");
        for d in &atom.directives {
            let _ = writeln!(out, "  ⚠ {}", sanitize(d));
        }
    }

    if !atom.tested.is_empty() {
        out.push_str("Tested:\n");
        for t in &atom.tested {
            let _ = writeln!(out, "  ✓ {}", sanitize(t));
        }
    }

    if !atom.not_tested.is_empty() {
        out.push_str("Not tested:\n");
        for t in &atom.not_tested {
            let _ = writeln!(out, "  ? {}", sanitize(t));
        }
    }

    let mut meta = Vec::new();
    if let Some(ref c) = atom.confidence {
        meta.push(format!("Confidence: {c}"));
    }
    if let Some(ref s) = atom.scope_risk {
        meta.push(format!("Scope risk: {s}"));
    }
    if let Some(ref r) = atom.reversibility {
        meta.push(format!("Reversibility: {r}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "{}", meta.join(" | "));
    }
}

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
            let _ = writeln!(out, "  R: {alt} → {}", sanitize(&r.reason));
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

// ── Review report formatting ─────────────────────────────────────────

/// Format a review report according to the chosen output format.
pub fn format_review_report(report: &ReviewReport, format: Format) -> String {
    match format {
        Format::Human => format_review_human(report),
        Format::Json => serde_json::to_string_pretty(report).unwrap_or_default(),
        Format::Compact => format_review_compact(report),
    }
}

fn format_review_human(report: &ReviewReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Review: {} finding{} ({} violation{}, {} warning{})",
        report.findings.len(),
        if report.findings.len() == 1 { "" } else { "s" },
        report.violation_count,
        if report.violation_count == 1 { "" } else { "s" },
        report.warning_count,
        if report.warning_count == 1 { "" } else { "s" },
    );
    let _ = writeln!(out, "Base: {} → {}", report.base_ref, report.head_ref);
    out.push('\n');

    for finding in &report.findings {
        match finding.severity {
            ReviewSeverity::Violation => out.push_str("✗ VIOLATION  "),
            ReviewSeverity::Warning => out.push_str("⚠ WARNING  "),
        }
        let _ = writeln!(out, "{}", finding.diff_path);

        match &finding.kind {
            FindingKind::ConstraintViolation {
                content,
                commit_hash,
                timestamp,
                matched_keywords,
            } => {
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let date = format_timestamp_date(timestamp);
                let _ = writeln!(out, "  Constraint: \"{}\"", sanitize(content));
                let _ = write!(out, "  From: {short_hash} ({date})");
                let _ = writeln!(out, "  Score: {:.2}", finding.match_score);
                if !matched_keywords.is_empty() {
                    let _ = writeln!(out, "  Keywords: {}", matched_keywords.join(", "));
                }
            }
            FindingKind::RejectionReimplemented {
                alternative,
                reason,
                commit_hash,
                timestamp,
                matched_keywords,
            } => {
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let date = format_timestamp_date(timestamp);
                let _ = writeln!(
                    out,
                    "  Rejected: \"{}\" → \"{}\"",
                    sanitize(alternative),
                    sanitize(reason),
                );
                let _ = write!(out, "  From: {short_hash} ({date})");
                let _ = writeln!(out, "  Score: {:.2}", finding.match_score);
                if !matched_keywords.is_empty() {
                    let _ = writeln!(out, "  Keywords: {}", matched_keywords.join(", "));
                }
            }
            FindingKind::DirectiveRelevant {
                content,
                commit_hash,
                timestamp,
            } => {
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let date = format_timestamp_date(timestamp);
                let _ = writeln!(out, "  Directive: \"{}\"", sanitize(content));
                let _ = writeln!(out, "  From: {short_hash} ({date})");
            }
        }
        out.push('\n');
    }

    out.trim_end().to_string()
}

fn format_review_compact(report: &ReviewReport) -> String {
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
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: C \"{}\" ({short_hash}) score={:.2}",
                    finding.diff_path,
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
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: R \"{}\" | \"{}\" ({short_hash}) score={:.2}",
                    finding.diff_path,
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
                let short_hash = &commit_hash[..7.min(commit_hash.len())];
                let _ = writeln!(
                    out,
                    "{severity} {}: D \"{}\" ({short_hash})",
                    finding.diff_path,
                    sanitize(content),
                );
            }
        }
    }

    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_ansi_escape_sequences() {
        let input = "\x1b[31mRED\x1b[0m normal";
        assert_eq!(sanitize(input), "[31mRED[0m normal");
    }

    #[test]
    fn sanitize_strips_screen_clear() {
        let input = "\x1b[2J\x1b[H cleared";
        assert_eq!(sanitize(input), "[2J[H cleared");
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
        let input = "日本語 émojis 🎉";
        assert_eq!(sanitize(input), input);
    }

    #[test]
    fn apply_token_budget_returns_short_output_unchanged() {
        let output = "short".to_string();
        assert_eq!(apply_token_budget(output.clone(), 100), output);
    }

    #[test]
    fn apply_token_budget_truncates_long_output() {
        let output = "a\nb\nc\nd\ne\nf\n".to_string();
        let result = apply_token_budget(output, 2); // 2 tokens = 8 chars
        assert!(result.contains("truncated"));
        assert!(result.len() < 50);
    }

    #[test]
    fn apply_token_budget_does_not_panic_on_multibyte_utf8() {
        // 日 is 3 bytes, 本 is 3 bytes, 語 is 3 bytes = 9 bytes total
        let output = "日本語テスト".to_string();
        // 1 token = 4 bytes; truncation should not panic even when the byte
        // offset falls mid-character.
        let result = apply_token_budget(output, 1);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn floor_char_boundary_finds_safe_boundary() {
        let s = "日本語"; // 9 bytes: 3+3+3
        assert_eq!(floor_char_boundary(s, 0), 0);
        assert_eq!(floor_char_boundary(s, 1), 0); // mid-char → snap to 0
        assert_eq!(floor_char_boundary(s, 2), 0); // mid-char → snap to 0
        assert_eq!(floor_char_boundary(s, 3), 3); // start of 本
        assert_eq!(floor_char_boundary(s, 5), 3); // mid-char → snap to 3
        assert_eq!(floor_char_boundary(s, 9), 9); // end
        assert_eq!(floor_char_boundary(s, 100), 9); // beyond end
    }
}
