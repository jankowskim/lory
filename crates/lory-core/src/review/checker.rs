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
use crate::output::{extract_date, short_hash};
use crate::query::engine::QueryEngine;
use crate::review::{FindingKind, ReviewFinding, ReviewReport, ReviewSeverity};
use crate::text::{extract_keywords, keyword_matches};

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
///
/// The cap is applied after sorting, never while collecting: which findings
/// survive must not depend on `HashMap` iteration order, and a violation in
/// any file must outrank every warning (lory-z1vm).
const MAX_FINDINGS: usize = 50;

/// Total order for review findings: violations first, then higher score,
/// then file path, source commit, finding kind and the record's text.
///
/// Every key comes from the finding itself, so the order (and with it the
/// set that survives [`MAX_FINDINGS`]) is the same on every run, whatever
/// order the diff's `HashMap` or the index's SQL rows yield (lory-z1vm).
fn compare_findings(a: &ReviewFinding, b: &ReviewFinding) -> Ordering {
    b.severity
        .cmp(&a.severity)
        .then_with(|| b.match_score.total_cmp(&a.match_score))
        .then_with(|| a.diff_path.cmp(&b.diff_path))
        .then_with(|| a.kind.commit_hash().cmp(b.kind.commit_hash()))
        .then_with(|| a.kind.tiebreak_key().cmp(&b.kind.tiebreak_key()))
}

/// Check a diff against the decision context index and report findings.
///
/// For each file in the diff:
/// 1. Query constraints — flag if keyword overlap >= 0.4
/// 2. Query rejections — flag if keyword overlap on alternative >= 0.5
/// 3. Query directives — surface all as warnings
///
/// Records from the commits in [`DiffContent::commits`] are skipped: they
/// are part of the change under review, not context it must respect.
///
/// Returns at most [`MAX_FINDINGS`] findings in [`compare_findings`] order:
/// violations first, then by score (desc), with deterministic tiebreaks.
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

    // Snapshot today's date once, outside the loop, so we don't read
    // the clock for every constraint in every file.
    let today = crate::time::today_utc();

    // Pre-compute keyword extraction results to avoid redundant calls when the
    // same constraint or rejection content appears for multiple files (lory-c2qz).
    let mut keyword_cache: HashMap<String, Vec<String>> = HashMap::new();

    // Collect all file paths up-front and issue 3 batch queries instead of
    // 3 × N per-file queries (lory-h4ub).
    let path_refs: Vec<&str> = diff.file_diffs.keys().map(String::as_str).collect();
    let constraints_by_file = engine.constraints_batch_grouped(&path_refs, true)?;
    let rejections_by_file = engine.rejected_batch_grouped(&path_refs, None)?;
    let directives_by_file = engine.directives_batch_grouped(&path_refs)?;

    // Walk files in sorted order and collect every finding; the cap is
    // applied after sorting (see MAX_FINDINGS). The batch queries above
    // already hold all records in memory, so collecting them all adds no
    // index work.
    for path in &changed_files {
        let added_lines = &diff.file_diffs[path];
        let corpus = added_lines.to_lowercase();
        let corpus_words = tokenize_corpus(&corpus);

        // Records from commits inside the reviewed range belong to the
        // change itself: a commit cannot violate the constraint or re-do the
        // rejection it records, and its own directives are not news to its
        // author (lory-r4m7).
        let in_change = |hash: &str| diff.commits.contains(hash);

        // 1. Constraints
        let empty_constraints = Vec::new();
        let constraints = constraints_by_file.get(path).unwrap_or(&empty_constraints);
        for cr in constraints {
            if in_change(&cr.record.commit_hash) {
                continue;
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
                    short_hash(&cr.record.commit_hash, 7),
                    path,
                );
                if cr.is_stale
                    && let Ok(ts) =
                        crate::time::Date::strptime("%Y-%m-%d", extract_date(&cr.record.timestamp))
                {
                    let days = today.duration_since(ts).as_secs() / 86_400;
                    let _ = write!(
                        explanation,
                        " (note: this constraint is {days} days old and may be outdated)"
                    );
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
        let empty_rejections = Vec::new();
        let rejections = rejections_by_file.get(path).unwrap_or(&empty_rejections);
        for rr in rejections {
            if in_change(&rr.record.commit_hash) {
                continue;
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
                    short_hash(&rr.record.commit_hash, 7),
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
        let empty_directives = Vec::new();
        let directives = directives_by_file.get(path).unwrap_or(&empty_directives);
        for dr in directives {
            if in_change(&dr.record.commit_hash) {
                continue;
            }
            let explanation = format!(
                "Directive from {} applies to modified file {}",
                short_hash(&dr.record.commit_hash, 7),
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

    // Sort before capping so the output is byte-stable across runs
    // (lory-ze0b, lory-z1vm). Count before capping so the report can say
    // how many findings exist beyond the ones it lists (lory-ygj1).
    findings.sort_by(compare_findings);
    let total_findings = findings.len();
    let violation_count = findings
        .iter()
        .filter(|f| f.severity == ReviewSeverity::Violation)
        .count();
    let warning_count = total_findings - violation_count;
    findings.truncate(MAX_FINDINGS);

    Ok(ReviewReport {
        base_ref: base_ref.to_string(),
        head_ref: head_ref.to_string(),
        changed_files,
        findings,
        total_findings,
        violation_count,
        warning_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::LoryAtom;
    use crate::config::LoryConfig;
    use crate::index::store::IndexStore;
    use crate::test_fixtures::TestAtomBuilder;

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
        TestAtomBuilder::new()
            .commit_hash(commit_hash)
            .files(files)
            .constraints(constraints)
            .rejected(rejected)
            .directives(directives)
            .days_ago(days_ago)
            .build()
    }

    #[test]
    fn records_from_commits_in_the_reviewed_change_are_skipped() {
        // The commit under review records a constraint, a rejection and a
        // directive whose words its own diff repeats. An older commit
        // records the same rejection. Only the older one counts (lory-r4m7).
        let own = make_atom(
            "fff6666fff6666",
            &["src/retry/handler.rs"],
            &["Retries never exceed the gateway budget"],
            &[(
                "Exponential backoff with jitter",
                "gateway rate-limits retries",
            )],
            &["Keep retries idempotent"],
            0,
        );
        let older = make_atom(
            "bbb2222bbb2222",
            &["src/retry/handler.rs"],
            &[],
            &[("Exponential backoff with jitter", "tried in 2024")],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[own, older]);
        let mut diff = diff_with(&[(
            "src/retry/handler.rs",
            "fn exponential_backoff_with_jitter() { retries_never_exceed_gateway_budget() }",
        )]);

        let without_range = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert!(
            without_range
                .findings
                .iter()
                .any(|f| f.kind.commit_hash() == "fff6666fff6666"),
            "precondition: the commit's own records match its diff"
        );

        diff.commits.insert("fff6666fff6666".to_string());
        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        let sources: Vec<&str> = report
            .findings
            .iter()
            .map(|f| f.kind.commit_hash())
            .collect();
        assert_eq!(sources, ["bbb2222bbb2222"]);
        assert_eq!((report.violation_count, report.warning_count), (1, 0));
    }

    fn diff_with(entries: &[(&str, &str)]) -> DiffContent {
        DiffContent {
            file_diffs: entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..DiffContent::default()
        }
    }

    // ── tokenize_corpus ──────────────────────────────────────────────

    #[test]
    fn tokenize_corpus_splits_on_non_alpha() {
        let tokens = tokenize_corpus("rate-limit the_connection pool.size");
        assert!(tokens.contains("rate"));
        assert!(tokens.contains("limit"));
        assert!(tokens.contains("connection"));
        assert!(tokens.contains("pool"));
        assert!(tokens.contains("size"));
        // "the" is 3 chars, passes the >2 filter
        assert!(tokens.contains("the"));
    }

    #[test]
    fn tokenize_corpus_filters_short_tokens() {
        let tokens = tokenize_corpus("if a is at to do");
        // All tokens are ≤2 chars, should be filtered out
        assert!(tokens.is_empty());
    }

    #[test]
    fn tokenize_corpus_empty_input() {
        assert!(tokenize_corpus("").is_empty());
    }

    // ── keyword_matches ─────────────────────────────────────────────

    #[test]
    fn keyword_matches_direct_hit() {
        let corpus = tokenize_corpus("rate limit timeout");
        assert!(keyword_matches("rate", &corpus));
        assert!(keyword_matches("limit", &corpus));
        assert!(keyword_matches("timeout", &corpus));
        assert!(!keyword_matches("missing", &corpus));
    }

    #[test]
    fn keyword_matches_compound_keyword() {
        let corpus = tokenize_corpus("set the rate and limit values");
        // "rate_limit" splits into "rate" and "limit", both in corpus
        assert!(keyword_matches("rate_limit", &corpus));
    }

    #[test]
    fn keyword_matches_compound_partial_miss() {
        let corpus = tokenize_corpus("rate adjustment handler");
        // "rate_limit" needs both "rate" AND "limit"
        assert!(!keyword_matches("rate_limit", &corpus));
    }

    // ── MAX_FINDINGS cap ────────────────────────────────────────────

    #[test]
    fn max_findings_cap_respected() {
        // Create enough atoms/files to exceed MAX_FINDINGS
        let mut atoms = Vec::new();
        for i in 0..60 {
            atoms.push(
                TestAtomBuilder::new()
                    .commit_hash(&format!("hash{i:04}hash{i:04}"))
                    .files(&[&format!("src/file{i}.rs")])
                    .directives(&["Always check this file carefully"])
                    .days_ago(1)
                    .build(),
            );
        }
        let engine = engine_with_atoms(&atoms);

        let mut diff_entries: Vec<(String, String)> = Vec::new();
        for i in 0..60 {
            diff_entries.push((format!("src/file{i}.rs"), "some change".to_string()));
        }
        let diff = DiffContent {
            file_diffs: diff_entries.into_iter().collect(),
            ..DiffContent::default()
        };

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert!(
            report.findings.len() <= MAX_FINDINGS,
            "findings ({}) should be capped at {MAX_FINDINGS}",
            report.findings.len(),
        );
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
        let diff = DiffContent::default();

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

    // ── New edge cases ──────────────────────────────────────────────

    #[test]
    fn directive_surfaced_even_when_constraint_not_triggered() {
        // Touched file has both a constraint (not triggered) and a directive.
        // The directive should still surface even though no constraint fires.
        let atom = make_atom(
            "aaa1111aaa1111",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &["Error handling is intentionally broad"],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn validate_input(data: &str) { check(data) }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.violation_count, 0);
        assert_eq!(report.warning_count, 1);
        assert!(matches!(
            report.findings[0].kind,
            FindingKind::DirectiveRelevant { .. }
        ));
    }

    #[test]
    fn multiple_constraints_produce_separate_findings() {
        // Two distinct constraints on the same file — both should fire
        // independently and each produce its own finding.
        let atom1 = make_atom(
            "aaa1111aaa1111",
            &["src/auth/mod.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            10,
        );
        let atom2 = make_atom(
            "bbb2222bbb2222",
            &["src/auth/mod.rs"],
            &["Refresh tokens must expire after thirty days"],
            &[],
            &[],
            10,
        );
        let engine = engine_with_atoms(&[atom1, atom2]);
        let diff = diff_with(&[(
            "src/auth/mod.rs",
            "fn token_introspection_refresh_expire_thirty() { introspection_enabled = true; \
             refresh_token_expire = 30; }",
        )]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        // Both constraints should fire.
        assert_eq!(report.violation_count, 2);
        let hashes: std::collections::HashSet<_> = report
            .findings
            .iter()
            .filter_map(|f| match &f.kind {
                FindingKind::ConstraintViolation { commit_hash, .. } => Some(commit_hash.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            hashes.len(),
            2,
            "each constraint should get its own finding"
        );
    }

    #[test]
    fn constraint_violation_captures_matched_keywords() {
        // Verify matched_keywords is populated with the keywords that matched,
        // not empty. Regression guard for FindingKind plumbing.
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
        match &report.findings[0].kind {
            FindingKind::ConstraintViolation {
                matched_keywords, ..
            } => {
                assert!(
                    !matched_keywords.is_empty(),
                    "matched_keywords should not be empty when threshold crossed"
                );
                assert!(
                    matched_keywords
                        .iter()
                        .any(|k| k.contains("token") || k.contains("introspection"))
                );
            }
            _ => panic!("expected ConstraintViolation"),
        }
    }

    #[test]
    fn rejection_below_threshold_not_flagged() {
        // Alternative keywords: ["exponential", "backoff", "jitter"]
        // Diff matches only "jitter" → 1/3 ≈ 0.33 < REJECTION_THRESHOLD (0.5).
        let atom = make_atom(
            "bbb2222bbb2222",
            &["src/retry/handler.rs"],
            &[],
            &[("Exponential backoff with jitter", "rate-limits")],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[("src/retry/handler.rs", "fn with_jitter() { sleep_a_bit() }")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(
            report.violation_count, 0,
            "match ratio below threshold should not flag"
        );
    }

    #[test]
    fn substring_keyword_does_not_fuzzy_match() {
        // "polling" in constraint should NOT match just "poll" in the corpus —
        // keyword_matches is exact-token equality, not substring fuzzy matching.
        // This locks in the current behavior as a regression guard.
        let atom = make_atom(
            "ccc3333ccc3333",
            &["src/net/mod.rs"],
            &["Long polling connections must respect timeout"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        // Corpus has "poll" but not "polling".
        let diff = diff_with(&[("src/net/mod.rs", "fn poll_once() { check_status(); }")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        // "polling" ≠ "poll", so that keyword should not match; other keywords
        // ("connections", "respect", "timeout") aren't in the corpus either.
        assert_eq!(
            report.violation_count, 0,
            "polling ≠ poll: no fuzzy match expected"
        );
    }

    #[test]
    fn same_constraint_across_two_files_reuses_keyword_cache() {
        // The review checker caches keyword extraction by content string so
        // the same constraint on two files runs extract_keywords only once.
        // This test verifies both files flag — implicitly checking the cache
        // doesn't corrupt subsequent lookups.
        let atom = make_atom(
            "aaa1111aaa1111",
            &["src/a.rs", "src/b.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            30,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[
            (
                "src/a.rs",
                "fn token_introspection_a() { introspection_enabled = true }",
            ),
            (
                "src/b.rs",
                "fn token_introspection_b() { introspection_enabled = true }",
            ),
        ]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(
            report.violation_count, 2,
            "both files should fire the same constraint"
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

    // ── Determinism and capping (lory-z1vm) ─────────────────────────

    /// 20 files that each carry `MAX_FINDINGS` directive warnings, plus one
    /// file whose diff violates a constraint. Its name sorts last, so
    /// iterating files in any order other than sorted order reaches it after
    /// the cap was already full.
    fn crowded_review() -> (QueryEngine, Vec<(String, String)>) {
        let warn_files: Vec<String> = (0..20).map(|i| format!("src/w{i:02}.rs")).collect();
        let directive_texts: Vec<String> = (0..MAX_FINDINGS)
            .map(|i| format!("Directive number {i:02} for every warned file"))
            .collect();
        let warn_atom = TestAtomBuilder::new()
            .commit_hash("eee5555eee5555")
            .files(&warn_files.iter().map(String::as_str).collect::<Vec<_>>())
            .directives(
                &directive_texts
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
            .days_ago(1)
            .build();
        let violation_atom = make_atom(
            "fff6666fff6666",
            &["src/zz_auth.rs"],
            &["Token introspection is not supported"],
            &[],
            &[],
            1,
        );
        let engine = engine_with_atoms(&[warn_atom, violation_atom]);

        let mut entries: Vec<(String, String)> = warn_files
            .into_iter()
            .map(|f| (f, "some change".to_string()))
            .collect();
        entries.push((
            "src/zz_auth.rs".to_string(),
            "fn token_introspection_handler() { introspection_enabled = true }".to_string(),
        ));
        (engine, entries)
    }

    fn diff_from(entries: &[(String, String)]) -> DiffContent {
        DiffContent {
            file_diffs: entries.iter().cloned().collect(),
            ..DiffContent::default()
        }
    }

    #[test]
    fn cap_keeps_violation_from_any_file_over_warnings() {
        let (engine, entries) = crowded_review();
        let report = run_review(&engine, &diff_from(&entries), "base", "HEAD").unwrap();

        assert_eq!(report.findings.len(), MAX_FINDINGS);
        assert_eq!(
            report.violation_count, 1,
            "the violation must survive the cap"
        );
        assert_eq!(report.findings[0].diff_path, "src/zz_auth.rs");
        assert_eq!(report.findings[0].severity, ReviewSeverity::Violation);
        // The remaining slots go to the warnings that sort first: the
        // alphabetically first file, in directive-text order.
        for (i, f) in report.findings[1..].iter().enumerate() {
            assert_eq!(f.diff_path, "src/w00.rs");
            let FindingKind::DirectiveRelevant { content, .. } = &f.kind else {
                panic!("expected a directive warning, got {:?}", f.kind);
            };
            assert_eq!(
                content,
                &format!("Directive number {i:02} for every warned file")
            );
        }
    }

    #[test]
    fn capped_report_counts_every_finding() {
        let (engine, entries) = crowded_review();
        let report = run_review(&engine, &diff_from(&entries), "base", "HEAD").unwrap();

        let total = 20 * MAX_FINDINGS + 1; // 20 files × 50 directives + 1 violation
        assert_eq!(report.findings.len(), MAX_FINDINGS);
        assert_eq!(report.total_findings, total);
        assert_eq!(report.violation_count, 1);
        assert_eq!(report.warning_count, total - 1);
        assert_eq!(report.dropped_findings(), total - MAX_FINDINGS);
    }

    #[test]
    fn violation_count_includes_violations_beyond_the_cap() {
        let files: Vec<String> = (0..60).map(|i| format!("src/auth{i:02}.rs")).collect();
        let atom = TestAtomBuilder::new()
            .commit_hash("hhh8888hhh8888")
            .files(&files.iter().map(String::as_str).collect::<Vec<_>>())
            .constraints(&["Token introspection is not supported"])
            .days_ago(1)
            .build();
        let engine = engine_with_atoms(&[atom]);
        let entries: Vec<(String, String)> = files
            .into_iter()
            .map(|f| {
                (
                    f,
                    "fn token_introspection() { introspection_enabled = true }".to_string(),
                )
            })
            .collect();

        let report = run_review(&engine, &diff_from(&entries), "base", "HEAD").unwrap();
        assert_eq!(report.findings.len(), MAX_FINDINGS);
        assert_eq!(
            report.violation_count, 60,
            "counts the 10 violations past the cap"
        );
        assert_eq!(report.total_findings, 60);
    }

    #[test]
    fn uncapped_report_total_equals_listed_findings() {
        let (engine, _) = crowded_review();
        let diff = diff_with(&[("src/w00.rs", "some change")]);
        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        assert_eq!(report.findings.len(), MAX_FINDINGS);
        assert_eq!(report.total_findings, MAX_FINDINGS);
        assert_eq!(report.dropped_findings(), 0);
    }

    #[test]
    fn review_output_is_byte_identical_across_runs() {
        let (engine, entries) = crowded_review();
        let mut reversed = entries.clone();
        reversed.reverse();

        // Each DiffContent gets a fresh HashMap with its own random seed,
        // so the file iteration order differs between these runs.
        let outputs: Vec<String> = (0..6)
            .map(|i| {
                let source = if i % 2 == 0 { &entries } else { &reversed };
                let report = run_review(&engine, &diff_from(source), "base", "HEAD").unwrap();
                serde_json::to_string(&report).unwrap()
            })
            .collect();
        for (i, out) in outputs.iter().enumerate().skip(1) {
            assert_eq!(out, &outputs[0], "run {i} differs from run 0");
        }
    }

    #[test]
    fn findings_from_one_commit_on_one_file_are_ordered_by_text() {
        let atom = make_atom(
            "ggg7777ggg7777",
            &["src/lib.rs"],
            &[],
            &[],
            &["Zeta directive comes last", "Alpha directive comes first"],
            1,
        );
        let engine = engine_with_atoms(&[atom]);
        let diff = diff_with(&[("src/lib.rs", "some change")]);

        let report = run_review(&engine, &diff, "base", "HEAD").unwrap();
        let contents: Vec<&str> = report
            .findings
            .iter()
            .map(|f| match &f.kind {
                FindingKind::DirectiveRelevant { content, .. } => content.as_str(),
                other => panic!("unexpected finding {other:?}"),
            })
            .collect();
        assert_eq!(
            contents,
            ["Alpha directive comes first", "Zeta directive comes last"]
        );
    }
}
