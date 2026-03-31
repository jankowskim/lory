//! Tests for output formatters.

use super::*;
use crate::commands::format::atoms::format_human_atom;
use lory_core::LoryAtom;
use lory_core::atom::{AtomSource, Author, Confidence, Rejection, Reversibility, ScopeRisk};
use lory_core::index::store::ConstraintRecord;
use lory_core::output::floor_char_boundary;
use lory_core::output::format_compact_atom;
use lory_core::query::engine::ConstraintResult;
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
        constraints: vec!["Auth service does not support token introspection".to_string()],
        rejected: vec![Rejection {
            alternative: "Extend token TTL to 24h".to_string(),
            reason: "security policy violation".to_string(),
        }],
        confidence: Some(Confidence::High),
        scope_risk: Some(ScopeRisk::Narrow),
        reversibility: Some(Reversibility::Clean),
        directives: vec!["Error handling intentionally broad".to_string()],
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
    use lory_core::output::sanitize;
    let input = "\x1b[31mRED\x1b[0m normal";
    assert_eq!(sanitize(input), "RED normal");
}

#[test]
fn sanitize_strips_screen_clear() {
    use lory_core::output::sanitize;
    let input = "\x1b[2J\x1b[H cleared";
    assert_eq!(sanitize(input), " cleared");
}

#[test]
fn sanitize_preserves_newline_and_tab() {
    use lory_core::output::sanitize;
    let input = "line1\nline2\ttab";
    assert_eq!(sanitize(input), input);
}

#[test]
fn sanitize_strips_null_bytes() {
    use lory_core::output::sanitize;
    let input = "before\x00after";
    assert_eq!(sanitize(input), "beforeafter");
}

#[test]
fn sanitize_preserves_unicode() {
    use lory_core::output::sanitize;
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
    let output = "日本語テスト".to_string();
    let result = apply_token_budget(output, 1);
    assert!(result.contains("truncated"));
}

#[test]
fn floor_char_boundary_finds_safe_boundary() {
    let s = "日本語"; // 9 bytes: 3+3+3
    assert_eq!(floor_char_boundary(s, 0), 0);
    assert_eq!(floor_char_boundary(s, 1), 0);
    assert_eq!(floor_char_boundary(s, 2), 0);
    assert_eq!(floor_char_boundary(s, 3), 3);
    assert_eq!(floor_char_boundary(s, 5), 3);
    assert_eq!(floor_char_boundary(s, 9), 9);
    assert_eq!(floor_char_boundary(s, 100), 9);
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

    assert!(output.contains("VIOLATION"), "expected VIOLATION label");
    assert!(output.contains("WARNING"), "expected WARNING label");
    assert!(
        output.contains("Must not add latency"),
        "expected constraint content"
    );
    assert!(
        output.contains("Use polling"),
        "expected rejected alternative"
    );
    assert!(output.contains("too slow"), "expected rejection reason");
    assert!(
        output.contains("\"Use polling\" | \"too slow\""),
        "expected alternative | reason format"
    );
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

    assert_eq!(parsed["base_ref"], "main");
    assert_eq!(parsed["head_ref"], "HEAD");
    assert_eq!(parsed["violation_count"], 1);
    assert_eq!(parsed["warning_count"], 1);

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
    assert!(output.contains("d4e5f6a"), "expected short commit hash");
    assert!(output.contains("Score: 0.78"), "expected match score");
}
