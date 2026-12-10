//! Review report formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::output::{
    apply_token_budget, extract_date, fit_json_to_budget, json_truncation, largest_fitting_cap,
    sanitize, short_hash,
};
use lory_core::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
use serde::Serialize;

use super::Format;

/// Format a review report in the chosen output format within a token budget.
///
/// Text formats are cut at a line boundary with a notice. JSON shortens the
/// `changed_files` and `findings` lists instead and reports the cut in a
/// `"truncated"` field, so it always parses (lory-3gto). Findings are the
/// payload and `changed_files` only context, so findings get the budget
/// first and files fill whatever room is left.
pub fn format_review_report(report: &ReviewReport, format: Format, max_tokens: u32) -> String {
    let text = match format {
        Format::Json => {
            // Fit as many findings as possible with no files listed, then
            // spend what is left of the budget on changed files.
            let (findings_cap, _) = largest_fitting_cap(max_tokens, report.findings.len(), |cap| {
                format_review_json(report, 0, cap)
            });
            return fit_json_to_budget(max_tokens, report.changed_files.len(), |cap| {
                format_review_json(report, cap, findings_cap)
            });
        }
        Format::Human => format_review_human(report),
        Format::Compact => format_review_compact(report),
    };
    apply_token_budget(text, max_tokens)
}

/// [`ReviewReport`] with its lists capped for the token budget.
///
/// The fields mirror `ReviewReport` in the same order, so a report that
/// dropped nothing and needs no trimming is byte-identical to serializing
/// the report itself. Going through `serde_json::Value` instead would sort
/// the keys alphabetically.
#[derive(Serialize)]
struct ReviewJson<'a> {
    base_ref: &'a str,
    head_ref: &'a str,
    changed_files: &'a [String],
    findings: &'a [ReviewFinding],
    total_findings: usize,
    violation_count: usize,
    warning_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<serde_json::Value>,
}

/// Render the report with at most `files_cap` changed files and
/// `findings_cap` findings. The counts stay those of the full review.
/// `truncated.findings.total` is `total_findings`, so findings dropped by
/// review's own cap are reported the same way as those dropped for the
/// token budget (lory-ygj1).
fn format_review_json(report: &ReviewReport, files_cap: usize, findings_cap: usize) -> String {
    let changed_files = &report.changed_files[..files_cap.min(report.changed_files.len())];
    let findings = &report.findings[..findings_cap.min(report.findings.len())];
    let truncated = json_truncation(&[
        (
            "changed_files",
            changed_files.len(),
            report.changed_files.len(),
        ),
        ("findings", findings.len(), report.total_findings),
    ]);
    crate::commands::json_pretty_or_error(&ReviewJson {
        base_ref: &report.base_ref,
        head_ref: &report.head_ref,
        changed_files,
        findings,
        total_findings: report.total_findings,
        violation_count: report.violation_count,
        warning_count: report.warning_count,
        truncated,
    })
}

fn format_review_human(report: &ReviewReport) -> String {
    let mut out = String::new();
    // When the cap dropped findings, say so in the header (lory-ygj1).
    let shown = if report.dropped_findings() > 0 {
        format!(
            "{} of {} findings shown",
            report.findings.len(),
            report.total_findings
        )
    } else {
        format!(
            "{} finding{}",
            report.findings.len(),
            if report.findings.len() == 1 { "" } else { "s" }
        )
    };
    let _ = writeln!(
        out,
        "Review: {shown} ({} violation{}, {} warning{})",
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

    let dropped = report.dropped_findings();
    if dropped > 0 {
        let _ = writeln!(
            out,
            "... {dropped} more finding{} not shown (most severe listed first)",
            if dropped == 1 { "" } else { "s" }
        );
    }

    out.trim_end().to_string()
}

fn format_review_compact(report: &ReviewReport) -> String {
    lory_core::output::format_review_compact(report)
}
