//! Review report formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{extract_date, sanitize, short_hash};
use lory_core::review::{FindingKind, ReviewReport, ReviewSeverity};

use super::Format;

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
                let short_hash = short_hash(commit_hash, 7);
                let date = extract_date(timestamp);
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
                let short_hash = short_hash(commit_hash, 7);
                let date = extract_date(timestamp);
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
                let short_hash = short_hash(commit_hash, 7);
                let date = extract_date(timestamp);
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
                let short_hash = short_hash(commit_hash, 7);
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
                let short_hash = short_hash(commit_hash, 7);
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
                let short_hash = short_hash(commit_hash, 7);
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
