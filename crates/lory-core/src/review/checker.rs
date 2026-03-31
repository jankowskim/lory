//! Review checker — matches diff content against decision context.
//!
//! Uses keyword extraction and overlap scoring (same approach as
//! [`crate::stale::detector::contradiction_score`]) to detect potential
//! constraint violations and rejection re-implementations.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::git::DiffContent;
use crate::index::IndexError;
use crate::query::engine::QueryEngine;
use crate::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
use crate::stale::detector::extract_keywords;

/// Tokenize a corpus string into a set of lowercase words for O(1) keyword lookup.
///
/// Hyphens and underscores are both treated as word separators so that
/// `rate-limit` and `rate_limit` produce the same tokens (`rate`, `limit`).
fn tokenize_corpus(corpus: &str) -> HashSet<&str> {
    corpus
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .collect()
}

/// Check whether a keyword matches the corpus token set.
///
/// Keywords are pre-normalized by [`extract_keywords`] (hyphens → underscores),
/// and `tokenize_corpus` splits on non-alphanumeric characters, so both sides
/// use a consistent representation.  For a plain keyword the check is a single
/// set lookup.  For a compound keyword like `rate_limit`, we also check whether
/// **all** sub-parts appear individually in the corpus (e.g. `rate` and `limit`).
fn keyword_matches(kw: &str, corpus_words: &HashSet<&str>) -> bool {
    // Direct hit (covers the common case — single-word keywords).
    if corpus_words.contains(kw) {
        return true;
    }
    // Compound keyword: check whether every sub-part appears in the corpus.
    if kw.contains('_')
        && kw
            .split('_')
            .all(|part| part.len() > 2 && corpus_words.contains(part))
    {
        return true;
    }
    false
}

/// Minimum keyword overlap ratio to flag a constraint violation.
const CONSTRAINT_THRESHOLD: f64 = 0.4;

/// Minimum keyword overlap ratio to flag a rejection re-implementation.
const REJECTION_THRESHOLD: f64 = 0.5;

/// Minimum number of extractable keywords required to attempt matching.
/// Prevents single-keyword false positives.
const MIN_KEYWORDS: usize = 2;

/// Maximum number of findings returned by a single review run (lory-ceyr).
///
/// Without a cap, a large diff touching many constrained paths could produce
/// hundreds of findings, overwhelming the consumer (human or AI agent) and
/// bloating token budgets. 50 is chosen as a pragmatic limit — enough to
/// surface all meaningful signals in practice, while keeping output readable.
const MAX_FINDINGS: usize = 50;

/// Check a diff against the decision context index and report findings.
///
/// For each file in the diff:
/// 1. Query constraints — flag if keyword overlap >= 0.4
/// 2. Query rejections — flag if keyword overlap on alternative >= 0.5
/// 3. Query directives — surface all as warnings
///
/// Returns findings sorted: violations first (desc), then by score (desc).
#[allow(clippy::cast_precision_loss)]
pub fn run_review(
    engine: &QueryEngine,
    diff: &DiffContent,
    base_ref: &str,
    head_ref: &str,
) -> Result<ReviewReport, IndexError> {
    let mut findings = Vec::new();
    let mut changed_files: Vec<String> = diff.file_diffs.keys().cloned().collect();
    changed_files.sort();

    // Snapshot today's date once, outside the loop, so we don't call
    // Utc::now() on every constraint in every file.
    let today = chrono::Utc::now().date_naive();

    // Pre-compute keyword extraction results to avoid redundant calls when the
    // same constraint or rejection content appears for multiple files (lory-c2qz).
    let mut keyword_cache: HashMap<String, Vec<String>> = HashMap::new();

    // TODO(lory-2as): This loop issues 3 SQL queries per file (constraints,
    // rejections, directives).  For large diffs this is an N+1 pattern.
    // Future optimisation: add batch query methods to QueryEngine/IndexStore
    // that accept a slice of paths and return results keyed by path.
    for (path, added_lines) in &diff.file_diffs {
        // Stop accumulating once we hit the cap (lory-ceyr).
        if findings.len() >= MAX_FINDINGS {
            break;
        }

        let corpus = added_lines.to_lowercase();
        let corpus_words = tokenize_corpus(&corpus);

        // 1. Constraints
        let constraints = engine.constraints(path, true)?;
        for cr in &constraints {
            if findings.len() >= MAX_FINDINGS {
                break;
            }
            let keywords = keyword_cache
                .entry(cr.record.content.clone())
                .or_insert_with(|| extract_keywords(&cr.record.content));
            if keywords.len() < MIN_KEYWORDS {
                continue;
            }
            let matched: Vec<_> = keywords
                .iter()
                .filter(|kw| keyword_matches(kw.as_str(), &corpus_words))
                .cloned()
                .collect();
            let ratio = matched.len() as f64 / keywords.len() as f64;
            if ratio >= CONSTRAINT_THRESHOLD {
                let mut explanation = format!(
                    "Constraint \"{}\" from {} may be violated by changes to {}",
                    cr.record.content,
                    &cr.record.commit_hash[..7.min(cr.record.commit_hash.len())],
                    path,
                );
                if cr.is_stale {
                    if let Ok(ts) = chrono::NaiveDate::parse_from_str(
                        &cr.record.timestamp[..10.min(cr.record.timestamp.len())],
                        "%Y-%m-%d",
                    ) {
                        let days = (today - ts).num_days();
                        write!(
                            explanation,
                            " (note: this constraint is {days} days old and may be outdated)"
                        )
                        .unwrap();
                    }
                }
                findings.push(ReviewFinding {
                    kind: FindingKind::ConstraintViolation {
                        content: cr.record.content.clone(),
                        commit_hash: cr.record.commit_hash.clone(),
                        timestamp: cr.record.timestamp.clone(),
                        matched_keywords: matched,
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: path.clone(),
                    match_score: ratio,
                    explanation,
                });
            }
        }

        // 2. Rejections
        let rejections = engine.rejected(path, None)?;
        for rr in &rejections {
            if findings.len() >= MAX_FINDINGS {
                break;
            }
            let keywords = keyword_cache
                .entry(rr.record.alternative.clone())
                .or_insert_with(|| extract_keywords(&rr.record.alternative));
            if keywords.len() < MIN_KEYWORDS {
                continue;
            }
            let matched: Vec<_> = keywords
                .iter()
                .filter(|kw| keyword_matches(kw.as_str(), &corpus_words))
                .cloned()
                .collect();
            let ratio = matched.len() as f64 / keywords.len() as f64;
            if ratio >= REJECTION_THRESHOLD {
                let explanation = format!(
                    "Rejected alternative \"{}\" (reason: \"{}\") from {} may be re-implemented in {}",
                    rr.record.alternative,
                    rr.record.reason,
                    &rr.record.commit_hash[..7.min(rr.record.commit_hash.len())],
                    path,
                );
                findings.push(ReviewFinding {
                    kind: FindingKind::RejectionReimplemented {
                        alternative: rr.record.alternative.clone(),
                        reason: rr.record.reason.clone(),
                        commit_hash: rr.record.commit_hash.clone(),
                        timestamp: rr.record.timestamp.clone(),
                        matched_keywords: matched,
                    },
                    severity: ReviewSeverity::Violation,
                    diff_path: path.clone(),
                    match_score: ratio,
                    explanation,
                });
            }
        }

        // 3. Directives
        let directives = engine.directives(path)?;
        for dr in &directives {
            if findings.len() >= MAX_FINDINGS {
                break;
            }
            let explanation = format!(
                "Directive from {} applies to modified file {}",
                &dr.record.commit_hash[..7.min(dr.record.commit_hash.len())],
                path,
            );
            findings.push(ReviewFinding {
                kind: FindingKind::DirectiveRelevant {
                    content: dr.record.content.clone(),
                    commit_hash: dr.record.commit_hash.clone(),
                    timestamp: dr.record.timestamp.clone(),
                },
                severity: ReviewSeverity::Warning,
                diff_path: path.clone(),
                match_score: 1.0,
                explanation,
            });
        }
    }

    // Sort: violations before warnings, then higher score first.
    findings.sort_by(|a, b| {
        b.severity.cmp(&a.severity).then(
            b.match_score
                .partial_cmp(&a.match_score)
                .unwrap_or(Ordering::Equal),
        )
    });

    let violation_count = findings
        .iter()
        .filter(|f| f.severity == ReviewSeverity::Violation)
        .count();
    let warning_count = findings.len() - violation_count;

    Ok(ReviewReport {
        base_ref: base_ref.to_string(),
        head_ref: head_ref.to_string(),
        changed_files,
        findings,
        violation_count,
        warning_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{AtomSource, Author, LoryAtom, Rejection};
    use crate::config::LoryConfig;
    use crate::index::store::IndexStore;
    use chrono::{Duration, Utc};
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// Build a minimal `QueryEngine` from a set of atoms (in-memory index).
    fn engine_with_atoms(atoms: &[LoryAtom]) -> QueryEngine {
        let mut store = IndexStore::open_in_memory().unwrap();
        for atom in atoms {
            store.insert_atom(atom).unwrap();
        }
        let config = LoryConfig::default();
        QueryEngine::new(store, config)
    }

    fn make_atom(
        commit_hash: &str,
        files: &[&str],
        constraints: &[&str],
        rejected: &[(&str, &str)],
        directives: &[&str],
        days_ago: i64,
    ) -> LoryAtom {
        LoryAtom {
            commit_hash: commit_hash.to_string(),
            timestamp: Utc::now() - Duration::days(days_ago),
            author: Author {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            files_changed: files.iter().map(|f| PathBuf::from(f)).collect(),
            intent: "Test commit".to_string(),
            body: None,
            constraints: constraints.iter().map(|s| s.to_string()).collect(),
            rejected: rejected
                .iter()
                .map(|(alt, reason)| Rejection {
                    alternative: alt.to_string(),
                    reason: reason.to_string(),
                })
                .collect(),
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: directives.iter().map(|s| s.to_string()).collect(),
            tested: vec![],
            not_tested: vec![],
            related: vec![],
            extensions: vec![],
            source: AtomSource::Trailer,
        }
    }

    fn diff_with(entries: &[(&str, &str)]) -> DiffContent {
        DiffContent {
            file_diffs: entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    // ── Constraint violation tests ───────────────────────────────────

    #[test]
    fn constraint_violation_detected() {
        let atom = make_atom(
            "aaa1111aaa1111",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn token_introspection_handler() { introspection_enabled = true }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 1);
        assert_eq!(report.findings[0].severity, ReviewSeverity::Violation);
        // Keywords: ["token", "introspection", "supported"] → 3
        // Matches: "token", "introspection" → 2/3 ≈ 0.67
        assert!(report.findings[0].match_score > 0.6);
    }

    #[test]
    fn constraint_no_false_positive() {
        let atom = make_atom(
            "aaa1111aaa1111",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn validate_input(data: &str) { check(data) }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 0);
    }

    // ── Rejection re-implementation tests ────────────────────────────

    #[test]
    fn rejection_reimplemented() {
        let atom = make_atom(
            "bbb2222bbb2222",
            &["src/retry/handler.rs"],
            &[],
            &[(
                "Exponential backoff with jitter",
                "gateway rate-limits retries",
            )],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/retry/handler.rs",
            "fn exponential_backoff_with_jitter(base: u64) { retry() }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 1);
        // Keywords from alternative: ["exponential", "backoff", "jitter"] → 3
        // All 3 match → score = 1.0
        assert!((report.findings[0].match_score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn rejection_no_false_positive() {
        let atom = make_atom(
            "bbb2222bbb2222",
            &["src/retry/handler.rs"],
            &[],
            &[(
                "Exponential backoff with jitter",
                "gateway rate-limits retries",
            )],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/retry/handler.rs",
            "fn validate_input(data: &str) { check(data) }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 0);
    }

    // ── Directive tests ──────────────────────────────────────────────

    #[test]
    fn directive_surfaced_for_touched_file() {
        let atom = make_atom(
            "ccc3333ccc3333",
            &["src/auth/mod.rs"],
            &[],
            &[],
            &["Error handling is intentionally broad"],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[("src/auth/mod.rs", "some change")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.warning_count, 1);
        assert_eq!(report.findings[0].severity, ReviewSeverity::Warning);
    }

    #[test]
    fn directive_not_surfaced_for_untouched() {
        let atom = make_atom(
            "ccc3333ccc3333",
            &["src/auth/mod.rs"],
            &[],
            &[],
            &["Error handling is intentionally broad"],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[("src/db/pool.rs", "some change")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.warning_count, 0);
        assert!(report.findings.is_empty());
    }

    // ── Edge cases ───────────────────────────────────────────────────

    #[test]
    fn empty_diff_returns_empty_report() {
        let atom = make_atom(
            "aaa1111aaa1111",
            &["src/auth/mod.rs"],
            &["Some constraint"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = DiffContent {
            file_diffs: HashMap::new(),
        };

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert!(report.findings.is_empty());
        assert_eq!(report.violation_count, 0);
        assert_eq!(report.warning_count, 0);
    }

    #[test]
    fn findings_sorted_violations_first() {
        let atom = make_atom(
            "ddd4444ddd4444",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &["Error handling is intentionally broad"],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn token_introspection_handler() { introspection_enabled = true }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert!(report.findings.len() >= 2);
        // First finding should be the violation
        assert_eq!(report.findings[0].severity, ReviewSeverity::Violation);
        // Last finding should be the warning
        assert_eq!(
            report.findings.last().unwrap().severity,
            ReviewSeverity::Warning
        );
    }

    #[test]
    fn low_keyword_count_skipped() {
        // "Use caching" → keywords: ["caching"] → only 1, below MIN_KEYWORDS
        let atom = make_atom(
            "eee5555eee5555",
            &["src/cache.rs"],
            &["Use caching"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[("src/cache.rs", "fn caching_layer() { cache.get() }")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        // Should NOT flag — constraint has only 1 keyword
        assert_eq!(report.violation_count, 0);
    }

    #[test]
    fn hyphen_underscore_normalization_matches() {
        // Constraint uses "rate-limit" but code uses "rate_limit" (underscores).
        let atom = make_atom(
            "ggg7777ggg7777",
            &["src/api/handler.rs"],
            &["Never disable rate-limit checks on the API gateway"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/api/handler.rs",
            "fn disable_rate_limit_checks() { gateway.set_rate_limit(false) }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(
            report.violation_count, 1,
            "rate-limit in constraint should match rate_limit in code"
        );
    }

    #[test]
    fn underscore_keyword_matches_hyphenated_corpus() {
        // Code uses "rate-limit" (hyphens) and constraint has "rate_limit" (underscores).
        let atom = make_atom(
            "hhh8888hhh8888",
            &["src/api/handler.rs"],
            &["Never disable rate_limit checks on the API gateway"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/api/handler.rs",
            "fn disable_rate-limit_checks() { gateway.set-rate-limit(false) }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(
            report.violation_count, 1,
            "rate_limit in constraint should match rate-limit in code"
        );
    }

    #[test]
    fn stale_constraint_annotated() {
        let atom = make_atom(
            "fff6666fff6666",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            250, // 250 days old — definitely stale
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn token_introspection_handler() { introspection_enabled = true }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 1);
        assert!(
            report.findings[0].explanation.contains("may be outdated"),
            "stale constraint should be annotated: {}",
            report.findings[0].explanation,
        );
    }
}
