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
    ConstraintResult, CoverageReport, DirectiveResult, RejectionResult, ScoredAtom,
};
use lory_core::review::{FindingKind, ReviewReport, ReviewSeverity};

use super::Format;

/// Format a slice of scored atom references according to the chosen output format.
///
/// When `ScoredAtom::compacted` is true, a `[compacted]` marker is appended
/// to the header line (human format) or prefix line (compact format).
///
/// Returns a string without trailing newline — callers should use `println!`.
pub fn format_atoms_scored(scored_atoms: &[&ScoredAtom], format: Format) -> String {
    let raw = match format {
        Format::Human => {
            let mut out = String::with_capacity(scored_atoms.len() * 200);
            for (i, sa) in scored_atoms.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                format_human_atom(&mut out, &sa.atom, sa.compacted);
            }
            out
        }
        Format::Json => {
            let atoms: Vec<&LoryAtom> = scored_atoms.iter().map(|sa| &sa.atom).collect();
            serde_json::to_string_pretty(&atoms)
                .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
        }
        Format::Compact => {
            let mut out = String::with_capacity(scored_atoms.len() * 200);
            for sa in scored_atoms {
                format_compact_atom(&mut out, &sa.atom, sa.compacted);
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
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
    serde_json::to_string_pretty(&obj).unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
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
            sanitize(&fc.path), fc.atom_count
        );
    }
    if !report.uncovered.is_empty() {
        let _ = writeln!(out, "uncovered: {}", report.uncovered.len());
    }
    out
}

// ── Re-exports from lory-core::output ────────────────────────────────────

pub use lory_core::output::apply_token_budget;
use lory_core::output::sanitize;

// ── Helpers ─────────────────────────────────────────────────────────────

/// Extract YYYY-MM-DD from an RFC 3339 timestamp string.
fn format_timestamp_date(timestamp: &str) -> String {
    // Timestamps are RFC 3339, e.g., "2024-03-15T10:30:00+00:00"
    timestamp.split('T').next().unwrap_or(timestamp).to_string()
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
fn format_human_atom(out: &mut String, atom: &LoryAtom, compacted: bool) {
    let short_hash = &atom.commit_hash[..7.min(atom.commit_hash.len())];
    let date = atom.timestamp.format("%Y-%m-%d");
    let compacted_tag = if compacted { " [compacted]" } else { "" };
    let _ = writeln!(out, "═══ {short_hash} ({date}){compacted_tag} ═══");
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

    if !atom.related.is_empty() {
        out.push_str("Related:\n");
        for rel in &atom.related {
            let short = &rel.commit_hash[..7.min(rel.commit_hash.len())];
            let _ = writeln!(out, "  -> {} ({})", short, rel.kind);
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
            let _ = writeln!(out, "  R: {alt} → {}", sanitize(&r.reason));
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
                let _ = writeln!(out, "  From: {short_hash} ({date})");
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
                let _ = writeln!(out, "  From: {short_hash} ({date})");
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
    use lory_core::atom::{AtomSource, Author, Confidence, Rejection, Reversibility, ScopeRisk};
    use lory_core::index::store::ConstraintRecord;
    use lory_core::output::floor_char_boundary;
    use lory_core::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
    use std::path::PathBuf;

    /// Build a fully-populated LoryAtom for formatter tests.
    fn make_full_atom() -> LoryAtom {
        LoryAtom {
            commit_hash: "a1b2c3d4e5f6789".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            author: Author {
                name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
            },
            files_changed: vec![PathBuf::from("src/auth/interceptor.rs")],
            intent: "Prevent silent session drops".to_string(),
            body: Some("Auth service returns inconsistent status codes.".to_string()),
            constraints: vec![
                "Auth service does not support token introspection".to_string(),
            ],
            rejected: vec![Rejection {
                alternative: "Extend token TTL to 24h".to_string(),
                reason: "security policy violation".to_string(),
            }],
            confidence: Some(Confidence::High),
            scope_risk: Some(ScopeRisk::Narrow),
            reversibility: Some(Reversibility::Clean),
            directives: vec![
                "Error handling intentionally broad".to_string(),
            ],
            tested: vec!["Token refresh under network partition".to_string()],
            not_tested: vec!["Concurrent session eviction".to_string()],
            related: vec![],
            extensions: vec![],
            source: AtomSource::Trailer,
        }
    }

    // ── format_human_atom ────────────────────────────────────────────

    #[test]
    fn format_human_atom_contains_header_line() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("═══ a1b2c3d (2024-03-15) ═══"));
    }

    #[test]
    fn format_human_atom_contains_intent_and_body() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("Prevent silent session drops"));
        assert!(out.contains("Auth service returns inconsistent status codes."));
    }

    #[test]
    fn format_human_atom_contains_constraints_section() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("Constraints:\n"));
        assert!(out.contains("  • Auth service does not support token introspection"));
    }

    #[test]
    fn format_human_atom_contains_rejected_section() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("Rejected alternatives:\n"));
        assert!(out.contains("  ✗ Extend token TTL to 24h → security policy violation"));
    }

    #[test]
    fn format_human_atom_contains_directives_section() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("Directives:\n"));
        assert!(out.contains("  ⚠ Error handling intentionally broad"));
    }

    #[test]
    fn format_human_atom_contains_metadata_line() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(out.contains("Confidence: high | Scope risk: narrow | Reversibility: clean"));
    }

    #[test]
    fn format_human_atom_omits_empty_sections() {
        let atom = LoryAtom {
            commit_hash: "a1b2c3d4e5f6789".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            author: Author {
                name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
            },
            files_changed: vec![],
            intent: "Simple change".to_string(),
            body: None,
            constraints: vec![],
            rejected: vec![],
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: vec![],
            tested: vec![],
            not_tested: vec![],
            related: vec![],
            extensions: vec![],
            source: AtomSource::Trailer,
        };
        let mut out = String::new();
        format_human_atom(&mut out, &atom, false);
        assert!(!out.contains("Constraints:"));
        assert!(!out.contains("Rejected alternatives:"));
        assert!(!out.contains("Directives:"));
        assert!(!out.contains("Confidence:"));
    }

    // ── format_compact_atom ──────────────────────────────────────────

    #[test]
    fn format_compact_atom_has_date_hash_prefix() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);
        assert!(out.contains("[2024-03-15 a1b2c3d] Prevent silent session drops"));
    }

    #[test]
    fn format_compact_atom_has_c_r_d_prefixes() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);
        assert!(out.contains("  C: Auth service does not support token introspection"));
        assert!(out.contains("  R: Extend token TTL to 24h → security policy violation"));
        assert!(out.contains("  D: Error handling intentionally broad"));
    }

    #[test]
    fn format_compact_atom_has_metadata() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);
        assert!(out.contains("confidence=high"));
        assert!(out.contains("scope-risk=narrow"));
        assert!(out.contains("reversibility=clean"));
    }

    #[test]
    fn format_compact_atom_has_t_nt_prefixes() {
        let atom = make_full_atom();
        let mut out = String::new();
        format_compact_atom(&mut out, &atom, false);
        assert!(out.contains("  T: Token refresh under network partition"));
        assert!(out.contains("  NT: Concurrent session eviction"));
    }

    // ── format_review_report ─────────────────────────────────────────

    #[test]
    fn format_review_report_human_contains_summary_and_findings() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "HEAD".to_string(),
            changed_files: vec!["src/auth.rs".to_string()],
            findings: vec![ReviewFinding {
                kind: FindingKind::ConstraintViolation {
                    content: "Must not add latency".to_string(),
                    commit_hash: "a1b2c3d4e5f6789".to_string(),
                    timestamp: "2024-03-15T10:30:00Z".to_string(),
                    matched_keywords: vec!["latency".to_string()],
                },
                severity: ReviewSeverity::Violation,
                diff_path: "src/auth.rs".to_string(),
                match_score: 0.85,
                explanation: "constraint violated".to_string(),
            }],
            violation_count: 1,
            warning_count: 0,
        };
        let output = format_review_report(&report, Format::Human);
        assert!(output.contains("Review: 1 finding"));
        assert!(output.contains("1 violation"));
        assert!(output.contains("0 warnings"));
        assert!(output.contains("Base: main → HEAD"));
        assert!(output.contains("✗ VIOLATION"));
        assert!(output.contains("src/auth.rs"));
        assert!(output.contains("Constraint: \"Must not add latency\""));
        assert!(output.contains("From: a1b2c3d"));
        assert!(output.contains("Score: 0.85"));
        assert!(output.contains("Keywords: latency"));
    }

    #[test]
    fn format_review_report_human_with_warning() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "feature".to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
            findings: vec![ReviewFinding {
                kind: FindingKind::DirectiveRelevant {
                    content: "Error handling intentionally broad".to_string(),
                    commit_hash: "b2c3d4e5f6a7890".to_string(),
                    timestamp: "2024-03-15T10:30:00Z".to_string(),
                },
                severity: ReviewSeverity::Warning,
                diff_path: "src/lib.rs".to_string(),
                match_score: 0.60,
                explanation: "directive relevant".to_string(),
            }],
            violation_count: 0,
            warning_count: 1,
        };
        let output = format_review_report(&report, Format::Human);
        assert!(output.contains("⚠ WARNING"));
        assert!(output.contains("Directive: \"Error handling intentionally broad\""));
    }

    // ── format_constraints ───────────────────────────────────────────

    #[test]
    fn format_constraints_human_shows_header_and_items() {
        let results = vec![ConstraintResult {
            record: ConstraintRecord {
                content: "Auth service does not support introspection".to_string(),
                commit_hash: "a1b2c3d4e5f6789".to_string(),
                timestamp: "2024-03-15T10:30:00Z".to_string(),
                confidence: Some("high".to_string()),
                content_hash: None,
            },
            is_stale: false,
        }];
        let paths = vec!["src/auth.rs".to_string()];
        let output = format_constraints(&results, &paths, Format::Human);
        assert!(output.contains("Constraints for src/auth.rs"));
        assert!(output.contains("═"));
        assert!(output.contains("  • Auth service does not support introspection"));
        assert!(output.contains("a1b2c3d"));
        assert!(output.contains("2024-03-15"));
        assert!(output.contains("confidence: high"));
    }

    #[test]
    fn format_constraints_human_marks_stale() {
        let results = vec![ConstraintResult {
            record: ConstraintRecord {
                content: "Stale constraint".to_string(),
                commit_hash: "a1b2c3d4e5f6789".to_string(),
                timestamp: "2024-01-01T00:00:00Z".to_string(),
                confidence: None,
                content_hash: None,
            },
            is_stale: true,
        }];
        let paths = vec!["src/old.rs".to_string()];
        let output = format_constraints(&results, &paths, Format::Human);
        assert!(output.contains("[stale]"));
    }

    // ── format_no_results ────────────────────────────────────────────

    #[test]
    fn format_no_results_human() {
        let output = format_no_results("src/main.rs", Format::Human);
        assert_eq!(output, "No lory context found for src/main.rs");
    }

    #[test]
    fn format_no_results_json() {
        let output = format_no_results("src/main.rs", Format::Json);
        assert_eq!(output, "[]");
    }

    #[test]
    fn format_no_results_compact() {
        let output = format_no_results("src/main.rs", Format::Compact);
        assert_eq!(output, "No lory context found for src/main.rs");
    }

    #[test]
    fn sanitize_strips_ansi_escape_sequences() {
        let input = "\x1b[31mRED\x1b[0m normal";
        assert_eq!(sanitize(input), "RED normal");
    }

    #[test]
    fn sanitize_strips_screen_clear() {
        let input = "\x1b[2J\x1b[H cleared";
        assert_eq!(sanitize(input), " cleared");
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

    // ── format_review_compact (lory-9yo) ─────────────────────────────

    #[test]
    fn format_review_compact_covers_all_finding_kinds() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "feature-branch".to_string(),
            changed_files: vec![
                "src/auth.rs".to_string(),
                "src/handler.rs".to_string(),
                "src/lib.rs".to_string(),
            ],
            findings: vec![
                ReviewFinding {
                    kind: FindingKind::ConstraintViolation {
                        content: "Must not add latency".to_string(),
                        commit_hash: "a1b2c3d4e5f6789".to_string(),
                        timestamp: "2024-03-15T10:30:00Z".to_string(),
                        matched_keywords: vec!["latency".to_string()],
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: "src/auth.rs".to_string(),
                    match_score: 0.85,
                    explanation: "constraint violated".to_string(),
                },
                ReviewFinding {
                    kind: FindingKind::RejectionReimplemented {
                        alternative: "Use polling".to_string(),
                        reason: "too slow".to_string(),
                        commit_hash: "b2c3d4e5f6a7890".to_string(),
                        timestamp: "2024-03-16T12:00:00Z".to_string(),
                        matched_keywords: vec!["polling".to_string()],
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: "src/handler.rs".to_string(),
                    match_score: 0.72,
                    explanation: "rejected approach reimplemented".to_string(),
                },
                ReviewFinding {
                    kind: FindingKind::DirectiveRelevant {
                        content: "Error handling intentionally broad".to_string(),
                        commit_hash: "c3d4e5f6a7b8901".to_string(),
                        timestamp: "2024-03-17T08:00:00Z".to_string(),
                    },
                    severity: ReviewSeverity::Warning,
                    diff_path: "src/lib.rs".to_string(),
                    match_score: 0.60,
                    explanation: "directive applies".to_string(),
                },
            ],
            violation_count: 2,
            warning_count: 1,
        };

        let output = format_review_report(&report, Format::Compact);

        // Severity labels present
        assert!(output.contains("VIOLATION"), "expected VIOLATION label");
        assert!(output.contains("WARNING"), "expected WARNING label");

        // Constraint content
        assert!(
            output.contains("Must not add latency"),
            "expected constraint content"
        );

        // Rejection with alternative | reason format
        assert!(
            output.contains("Use polling"),
            "expected rejected alternative"
        );
        assert!(
            output.contains("too slow"),
            "expected rejection reason"
        );
        assert!(
            output.contains("\"Use polling\" | \"too slow\""),
            "expected alternative | reason format"
        );

        // Directive content
        assert!(
            output.contains("Error handling intentionally broad"),
            "expected directive content"
        );
    }

    // ── format_review_report JSON (lory-1mo) ─────────────────────────

    #[test]
    fn format_review_report_json_has_required_fields() {
        let report = ReviewReport {
            base_ref: "main".to_string(),
            head_ref: "HEAD".to_string(),
            changed_files: vec!["src/auth.rs".to_string()],
            findings: vec![
                ReviewFinding {
                    kind: FindingKind::ConstraintViolation {
                        content: "Must not add latency".to_string(),
                        commit_hash: "a1b2c3d4e5f6789".to_string(),
                        timestamp: "2024-03-15T10:30:00Z".to_string(),
                        matched_keywords: vec!["latency".to_string()],
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: "src/auth.rs".to_string(),
                    match_score: 0.85,
                    explanation: "constraint violated".to_string(),
                },
                ReviewFinding {
                    kind: FindingKind::DirectiveRelevant {
                        content: "Keep it simple".to_string(),
                        commit_hash: "b2c3d4e5f6a7890".to_string(),
                        timestamp: "2024-03-16T12:00:00Z".to_string(),
                    },
                    severity: ReviewSeverity::Warning,
                    diff_path: "src/auth.rs".to_string(),
                    match_score: 0.55,
                    explanation: "directive relevant".to_string(),
                },
            ],
            violation_count: 1,
            warning_count: 1,
        };

        let output = format_review_report(&report, Format::Json);
        let parsed: serde_json::Value =
            serde_json::from_str(&output).expect("output must be valid JSON");

        // Top-level fields
        assert_eq!(parsed["base_ref"], "main");
        assert_eq!(parsed["head_ref"], "HEAD");
        assert_eq!(parsed["violation_count"], 1);
        assert_eq!(parsed["warning_count"], 1);

        // Findings array
        let findings = parsed["findings"]
            .as_array()
            .expect("findings must be an array");
        assert_eq!(findings.len(), 2);
    }

    // ── format_review_report human with RejectionReimplemented (lory-aya) ──

    #[test]
    fn format_review_report_human_rejection_reimplemented() {
        let report = ReviewReport {
            base_ref: "develop".to_string(),
            head_ref: "feature-x".to_string(),
            changed_files: vec!["src/handler.rs".to_string()],
            findings: vec![ReviewFinding {
                kind: FindingKind::RejectionReimplemented {
                    alternative: "Use polling".to_string(),
                    reason: "too slow for real-time".to_string(),
                    commit_hash: "d4e5f6a7b8c9012".to_string(),
                    timestamp: "2024-04-01T09:00:00Z".to_string(),
                    matched_keywords: vec!["polling".to_string(), "timer".to_string()],
                },
                severity: ReviewSeverity::Violation,
                diff_path: "src/handler.rs".to_string(),
                match_score: 0.78,
                explanation: "reimplements rejected approach".to_string(),
            }],
            violation_count: 1,
            warning_count: 0,
        };

        let output = format_review_report(&report, Format::Human);

        // Rejected alternative and reason with arrow
        assert!(
            output.contains("Rejected: \"Use polling\""),
            "expected rejected alternative"
        );
        assert!(
            output.contains("\"too slow for real-time\""),
            "expected rejection reason"
        );
        assert!(
            output.contains("\u{2192}"),
            "expected arrow between alternative and reason"
        );

        // Commit hash (short form)
        assert!(output.contains("d4e5f6a"), "expected short commit hash");

        // Score
        assert!(output.contains("Score: 0.78"), "expected match score");
    }
}
