//! Relevance scoring algorithm for ranking LoryAtom results.
//!
//! Implements the weighted scoring formula from spec Section 11.1:
//!
//! ```text
//! relevance(atom, query_path) =
//!     recency_weight          * recency_score(atom)
//!   + scope_risk_weight       * scope_risk_score(atom)
//!   + confidence_weight       * confidence_score(atom)
//!   + path_distance_weight    * path_distance_score(atom, query_path)
//!   + staleness_penalty_weight * (1.0 - staleness_score(atom))
//! ```
//!
//! # Component scores (spec Section 11.2)
//!
//! All component scores are normalized to `[0.0, 1.0]`.
//!
//! | Component | Calculation | Weight (default) |
//! |---|---|---|
//! | Recency | `1.0 - min(1.0, days_old / 365)` | 0.30 |
//! | Scope risk | narrow=0.3, moderate=0.6, wide=1.0 | 0.20 |
//! | Confidence | low=0.3, medium=0.6, high=1.0 | 0.10 |
//! | Path distance | exact=1.0, parent=0.85, ancestor=0.7, unrelated=0.3 | 0.25 |
//! | Staleness penalty | inverted staleness (`1.0 - time_stale_score`) | 0.15 |
//!
//! # Path distance (spec Section 11.3)
//!
//! ```text
//! path_distance_score(atom, query_path):
//!     for file in atom.files_changed:
//!         if file starts_with query_path:    return 1.0   (exact match)
//!         if parent(file) == query_path:     return 0.85  (parent)
//!         if query_path starts_with parent(file): return 0.7  (ancestor)
//!     return 0.3  (same repo, different area)
//! ```
//!
//! # Weight configuration
//!
//! Weights are read from [`ScoringWeights`]
//! in `.lory/config.toml` and must sum to 1.0 (validated at config load time).

use std::path::Path;

use crate::atom::{Confidence, LoryAtom, ScopeRisk};
use crate::config::ScoringWeights;

/// Compute the relevance score for a single atom against a query.
///
/// Returns a score in `[0.0, 1.0]` computed as the weighted sum of
/// recency, `scope_risk`, confidence, `path_distance`, and staleness penalty.
///
/// See spec Section 11.1 for the full formula.
#[must_use]
pub fn score_atom(
    atom: &LoryAtom,
    query_paths: &[String],
    now: chrono::DateTime<chrono::Utc>,
    weights: &ScoringWeights,
) -> f64 {
    let duration = now.signed_duration_since(atom.timestamp);
    #[allow(clippy::cast_precision_loss)] // days-level precision is fine for scoring
    let days_old = duration.num_seconds() as f64 / 86400.0;

    let staleness = staleness_score(days_old);

    weights.recency_weight * recency_score(days_old)
        + weights.scope_risk_weight * scope_risk_score(atom)
        + weights.confidence_weight * confidence_score(atom)
        + weights.path_distance_weight * path_distance_score(atom, query_paths)
        + weights.staleness_penalty_weight * (1.0 - staleness)
}

/// Compute the recency score from a pre-computed age in days.
///
/// Linear decay: `1.0 - min(1.0, days_old / 365.0)`.
/// Negative values (future timestamps / clock skew) are clamped to 1.0.
#[must_use]
pub fn recency_score(days_old: f64) -> f64 {
    if days_old <= 0.0 {
        return 1.0;
    }
    (1.0 - (days_old / 365.0).min(1.0)).max(0.0)
}

/// Compute the scope risk score for an atom.
///
/// Spec Section 11.2: narrow=0.3, moderate=0.6, wide=1.0.
/// Returns 0.5 (midpoint) if `scope_risk` is not set.
#[must_use]
pub fn scope_risk_score(atom: &LoryAtom) -> f64 {
    match atom.scope_risk {
        Some(ScopeRisk::Narrow) => 0.3,
        Some(ScopeRisk::Moderate) => 0.6,
        Some(ScopeRisk::Wide) => 1.0,
        None => 0.5,
    }
}

/// Compute the confidence score for an atom.
///
/// Spec Section 11.2: low=0.3, medium=0.6, high=1.0.
/// Returns 0.5 (midpoint) if confidence is not set.
#[must_use]
pub fn confidence_score(atom: &LoryAtom) -> f64 {
    match atom.confidence {
        Some(Confidence::Low) => 0.3,
        Some(Confidence::Medium) => 0.6,
        Some(Confidence::High) => 1.0,
        None => 0.5,
    }
}

/// Compute the best path distance score for an atom against query paths.
///
/// Returns the best (highest) distance score across all combinations
/// of `atom.files_changed × query_paths`.
///
/// See spec Section 11.3 for the distance hierarchy.
#[must_use]
pub fn path_distance_score(atom: &LoryAtom, query_paths: &[String]) -> f64 {
    if atom.files_changed.is_empty() || query_paths.is_empty() {
        return 0.0;
    }

    let mut best = 0.0_f64;
    for file in &atom.files_changed {
        let file_str = file.to_string_lossy();
        for qp in query_paths {
            let d = path_distance(&file_str, qp);
            best = best.max(d);
            if (best - 1.0).abs() < f64::EPSILON {
                return 1.0; // can't do better
            }
        }
    }
    best
}

/// Compute the path distance between a single file and a single query path.
///
/// Returns a score in `[0.3, 1.0]`:
/// - `1.0` — exact match or child of queried directory
/// - `0.85` — sibling (same parent directory)
/// - `0.7` — ancestor (query path is under the file's parent)
/// - `0.3` — same repo, different area
#[must_use]
pub fn path_distance(file: &str, query_path: &str) -> f64 {
    let file = file.trim_end_matches('/');
    let query = query_path.trim_end_matches('/');

    // Exact match
    if file == query {
        return 1.0;
    }

    // Child of queried directory: file starts with query/
    if file.starts_with(query) && file.as_bytes().get(query.len()) == Some(&b'/') {
        return 1.0;
    }

    let file_parent = Path::new(file).parent().map(|p| p.to_string_lossy());
    let query_parent = Path::new(query).parent().map(|p| p.to_string_lossy());

    // Sibling: same parent directory
    if let (Some(fp), Some(qp)) = (&file_parent, &query_parent) {
        if !fp.is_empty() && fp == qp {
            return 0.85;
        }
    }

    // Ancestor: query_path is under the file's parent directory
    // e.g., file = "src/lib.rs" (parent = "src"), query = "src/auth/mod.rs"
    // → query starts with file's parent
    if let Some(fp) = &file_parent {
        if !fp.is_empty() {
            let fp_str = fp.as_ref();
            if query.starts_with(fp_str) && query.as_bytes().get(fp_str.len()) == Some(&b'/') {
                return 0.7;
            }
        }
    }

    // Same repo, different area
    0.3
}

/// Compute the staleness score from a pre-computed age in days.
///
/// `score = min(1.0, days_old / 365.0)`.
/// Higher score = more stale. Used as `1.0 - staleness` in the formula
/// so that fresh atoms contribute positively.
/// Negative values (future timestamps) are clamped to 0.0.
#[must_use]
pub fn staleness_score(days_old: f64) -> f64 {
    if days_old <= 0.0 {
        return 0.0;
    }
    (days_old / 365.0).min(1.0)
}

/// Multiplier applied to the score of atoms that have been superseded.
///
/// A superseded atom is one that another atom explicitly marks via a
/// `Supersedes:` trailer. Such atoms are still returned (they may contain
/// useful historical context) but are ranked significantly lower.
pub const SUPERSESSION_PENALTY: f64 = 0.3;

/// Apply the supersession penalty to a score if the atom is superseded.
#[must_use]
pub fn apply_supersession_penalty(score: f64, is_superseded: bool) -> f64 {
    if is_superseded {
        score * SUPERSESSION_PENALTY
    } else {
        score
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{AtomSource, Author, Confidence, Rejection, Reversibility, ScopeRisk};
    use chrono::{TimeZone, Utc};
    use std::path::PathBuf;

    // ── Helpers ──────────────────────────────────────────────────────

    fn now() -> chrono::DateTime<chrono::Utc> {
        Utc.with_ymd_and_hms(2024, 6, 15, 12, 0, 0).unwrap()
    }

    fn atom_with_files(files: &[&str], days_ago: i64) -> LoryAtom {
        let ts = now() - chrono::Duration::days(days_ago);
        LoryAtom {
            commit_hash: "abc123def456".to_string(),
            timestamp: ts,
            author: Author {
                name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
            },
            files_changed: files.iter().map(|f| PathBuf::from(f)).collect(),
            intent: "Test atom".to_string(),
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
        }
    }

    fn fully_annotated_atom() -> LoryAtom {
        let mut atom = atom_with_files(&["src/auth/mod.rs"], 0);
        atom.body = Some("Detailed body".to_string());
        atom.constraints = vec!["A constraint".to_string()];
        atom.rejected = vec![Rejection {
            alternative: "Alt".to_string(),
            reason: "Reason".to_string(),
        }];
        atom.confidence = Some(Confidence::High);
        atom.scope_risk = Some(ScopeRisk::Wide);
        atom.reversibility = Some(Reversibility::Clean);
        atom.directives = vec!["A directive".to_string()];
        atom.tested = vec!["A test".to_string()];
        atom.not_tested = vec!["Not tested".to_string()];
        atom
    }

    fn default_weights() -> ScoringWeights {
        ScoringWeights::default()
    }

    // ── score_atom: weighted sum ─────────────────────────────────────

    #[test]
    fn score_atom_returns_value_in_unit_range() {
        let atom = atom_with_files(&["src/auth/mod.rs"], 30);
        let score = score_atom(&atom, &["src/auth/".to_string()], now(), &default_weights());
        assert!((0.0..=1.0).contains(&score), "score {score} out of [0,1]");
    }

    #[test]
    fn score_atom_exact_path_recent_full_metadata_is_high() {
        // Atom: exact path, today, high confidence, wide scope, fresh
        let atom = fully_annotated_atom();
        let score = score_atom(
            &atom,
            &["src/auth/mod.rs".to_string()],
            now(),
            &default_weights(),
        );
        assert!(score > 0.8, "expected high score, got {score}");
    }

    #[test]
    fn higher_relevance_atoms_rank_first() {
        // Atom A: exact path, recent, high confidence
        let mut a = atom_with_files(&["src/auth/mod.rs"], 5);
        a.confidence = Some(Confidence::High);
        a.scope_risk = Some(ScopeRisk::Wide);

        // Atom B: unrelated path, old, no metadata
        let b = atom_with_files(&["tests/unrelated.rs"], 300);
        let query = vec!["src/auth/".to_string()];
        let w = default_weights();

        let score_a = score_atom(&a, &query, now(), &w);
        let score_b = score_atom(&b, &query, now(), &w);
        assert!(score_a > score_b, "expected {score_a} > {score_b}");
    }

    #[test]
    fn score_atom_known_values() {
        // Atom: 1 file "src/auth/mod.rs", 90 days old, no metadata.
        // Query: "src/auth/"
        //
        // Expected components:
        //   recency        = 1.0 - 90/365 ≈ 0.7534
        //   scope_risk     = 0.5 (None → default midpoint)
        //   confidence     = 0.5 (None → default midpoint)
        //   path_distance  = 1.0 (child of queried dir)
        //   staleness      = 90/365 ≈ 0.2466 → penalty term = 1.0 - 0.2466 = 0.7534
        //
        // Weighted sum:
        //   0.30 * 0.7534 + 0.20 * 0.5 + 0.10 * 0.5 + 0.25 * 1.0 + 0.15 * 0.7534
        //   = 0.226 + 0.1 + 0.05 + 0.25 + 0.113
        //   = 0.739
        let atom = atom_with_files(&["src/auth/mod.rs"], 90);
        let score = score_atom(&atom, &["src/auth/".to_string()], now(), &default_weights());
        assert!((score - 0.739).abs() < 0.01, "expected ~0.739, got {score}");
    }

    // ── path_distance ────────────────────────────────────────────────

    #[test]
    fn path_distance_exact_match() {
        assert!((path_distance("src/auth/mod.rs", "src/auth/mod.rs") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn path_distance_child_of_queried_dir() {
        assert!((path_distance("src/auth/login.rs", "src/auth/") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn path_distance_sibling() {
        assert!(
            (path_distance("src/auth/refresh.rs", "src/auth/mod.rs") - 0.85).abs() < f64::EPSILON
        );
    }

    #[test]
    fn path_distance_ancestor() {
        assert!((path_distance("src/lib.rs", "src/auth/mod.rs") - 0.7).abs() < f64::EPSILON);
    }

    #[test]
    fn path_distance_child_of_queried_dir_no_trailing_slash() {
        assert!((path_distance("src/auth/login.rs", "src/auth") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn path_distance_unrelated() {
        assert!(
            (path_distance("tests/integration.rs", "src/auth/mod.rs") - 0.3).abs() < f64::EPSILON
        );
    }

    #[test]
    fn path_distance_ranking_order() {
        // exact > sibling > ancestor > unrelated
        let exact = path_distance("src/auth/mod.rs", "src/auth/mod.rs");
        let sibling = path_distance("src/auth/refresh.rs", "src/auth/mod.rs");
        let ancestor = path_distance("src/lib.rs", "src/auth/mod.rs");
        let unrelated = path_distance("tests/unit.rs", "src/auth/mod.rs");

        assert!(exact > sibling);
        assert!(sibling > ancestor);
        assert!(ancestor > unrelated);
    }

    // ── path_distance_score ──────────────────────────────────────────

    #[test]
    fn path_distance_score_takes_best() {
        let atom = atom_with_files(&["src/auth/mod.rs", "tests/random.rs"], 0);
        let score = path_distance_score(&atom, &["src/auth/mod.rs".to_string()]);
        assert!((score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn path_distance_score_empty_files_returns_zero() {
        let atom = atom_with_files(&[], 0);
        assert!((path_distance_score(&atom, &["src/".to_string()])).abs() < f64::EPSILON);
    }

    // ── recency_score ────────────────────────────────────────────────

    #[test]
    fn recency_today_is_one() {
        assert!((recency_score(0.0) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn recency_one_year_old_is_zero() {
        assert!((recency_score(365.0)).abs() < f64::EPSILON);
    }

    #[test]
    fn recency_half_year_is_approximately_half() {
        let score = recency_score(183.0);
        assert!((score - 0.5).abs() < 0.01, "expected ~0.5, got {score}");
    }

    #[test]
    fn recency_clamps_future_to_one() {
        assert!((recency_score(-30.0) - 1.0).abs() < f64::EPSILON);
    }

    // ── scope_risk_score ─────────────────────────────────────────────

    #[test]
    fn scope_risk_narrow() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.scope_risk = Some(ScopeRisk::Narrow);
        assert!((scope_risk_score(&atom) - 0.3).abs() < f64::EPSILON);
    }

    #[test]
    fn scope_risk_moderate() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.scope_risk = Some(ScopeRisk::Moderate);
        assert!((scope_risk_score(&atom) - 0.6).abs() < f64::EPSILON);
    }

    #[test]
    fn scope_risk_wide() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.scope_risk = Some(ScopeRisk::Wide);
        assert!((scope_risk_score(&atom) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn scope_risk_none_is_midpoint() {
        let atom = atom_with_files(&["src/main.rs"], 0);
        assert!((scope_risk_score(&atom) - 0.5).abs() < f64::EPSILON);
    }

    // ── confidence_score ─────────────────────────────────────────────

    #[test]
    fn confidence_low() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.confidence = Some(Confidence::Low);
        assert!((confidence_score(&atom) - 0.3).abs() < f64::EPSILON);
    }

    #[test]
    fn confidence_medium() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.confidence = Some(Confidence::Medium);
        assert!((confidence_score(&atom) - 0.6).abs() < f64::EPSILON);
    }

    #[test]
    fn confidence_high() {
        let mut atom = atom_with_files(&["src/main.rs"], 0);
        atom.confidence = Some(Confidence::High);
        assert!((confidence_score(&atom) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn confidence_none_is_midpoint() {
        let atom = atom_with_files(&["src/main.rs"], 0);
        assert!((confidence_score(&atom) - 0.5).abs() < f64::EPSILON);
    }

    // ── staleness_score ──────────────────────────────────────────────

    #[test]
    fn staleness_today_is_zero() {
        assert!((staleness_score(0.0)).abs() < f64::EPSILON);
    }

    #[test]
    fn staleness_one_year_is_one() {
        assert!((staleness_score(365.0) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn staleness_half_year_is_half() {
        let score = staleness_score(183.0);
        assert!((score - 0.5).abs() < 0.01, "expected ~0.5, got {score}");
    }

    // ── Supersession penalty ────────────────────────────────────────

    #[test]
    fn apply_supersession_penalty_reduces_score() {
        let score = apply_supersession_penalty(0.8, true);
        assert!((score - 0.8 * SUPERSESSION_PENALTY).abs() < f64::EPSILON);
    }

    #[test]
    fn apply_supersession_penalty_no_change_when_not_superseded() {
        let score = apply_supersession_penalty(0.8, false);
        assert!((score - 0.8).abs() < f64::EPSILON);
    }
}
