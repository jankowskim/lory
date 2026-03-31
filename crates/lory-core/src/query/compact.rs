//! Stale atom compaction — rule-based compression to save token budget.
//!
//! When an atom's staleness score exceeds the compaction threshold (default 0.7),
//! its body and child records (constraints, rejections, directives) are replaced
//! with a one-line summary. This dramatically reduces token consumption for old
//! atoms while preserving enough context for agents to know a decision existed.
//!
//! # Compacted format
//!
//! ```text
//! [2023-05-12 abc1234] Original intent | C:3 R:1 D:2
//! ```
//!
//! The original intent is always preserved. The `C:n R:n D:n` suffix summarises
//! the counts of constraints, rejections, and directives that were elided.
//!
//! # Design
//!
//! This is purely rule-based — no LLM is involved. Compaction happens in-memory
//! during query execution and does **not** modify the persisted index.

use crate::atom::LoryAtom;

/// Default staleness score above which atoms are compacted.
pub const DEFAULT_COMPACTION_THRESHOLD: f64 = 0.7;

/// Produce a one-line compacted summary string for an atom.
///
/// Format: `"[{date} {short_hash}] {intent} | C:{n} R:{n} D:{n}"`
///
/// The counts are only appended when at least one child record exists.
#[must_use]
pub fn compact_summary(atom: &LoryAtom) -> String {
    let short_hash = &atom.commit_hash[..7.min(atom.commit_hash.len())];
    let date = atom.timestamp.format("%Y-%m-%d");
    let c = atom.constraints.len();
    let r = atom.rejected.len();
    let d = atom.directives.len();

    if c == 0 && r == 0 && d == 0 {
        format!("[{date} {short_hash}] {}", atom.intent)
    } else {
        format!(
            "[{date} {short_hash}] {} | C:{c} R:{r} D:{d}",
            atom.intent
        )
    }
}

/// Decide whether an atom should be compacted based on its staleness score.
///
/// Returns `true` when `staleness_score > threshold`.
#[must_use]
pub fn should_compact(staleness_score: f64, threshold: f64) -> bool {
    staleness_score > threshold
}

/// Compact an atom in place: replace the body with a summary line and clear
/// the child record vectors (constraints, rejections, directives).
///
/// The intent is preserved as-is. Tested/not-tested and related records are
/// also cleared since the compacted form is meant to be a minimal stub.
pub fn compact_atom_in_place(atom: &mut LoryAtom) {
    let summary = compact_summary(atom);
    atom.body = Some(summary);
    atom.constraints.clear();
    atom.rejected.clear();
    atom.directives.clear();
    atom.tested.clear();
    atom.not_tested.clear();
    // Keep: intent, commit_hash, timestamp, author, files_changed,
    //       confidence, scope_risk, reversibility, related, extensions, source
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{AtomSource, Author, LoryAtom, Rejection};
    use chrono::Utc;
    use std::path::PathBuf;

    fn make_atom(intent: &str) -> LoryAtom {
        LoryAtom {
            commit_hash: "abc1234def5678".to_string(),
            timestamp: Utc::now(),
            author: Author {
                name: "Test".to_string(),
                email: "t@t.com".to_string(),
            },
            files_changed: vec![PathBuf::from("src/main.rs")],
            intent: intent.to_string(),
            body: Some("Detailed body text here.".to_string()),
            constraints: vec![
                "Must not break API".to_string(),
                "Keep backward compat".to_string(),
            ],
            rejected: vec![Rejection {
                alternative: "Rewrite everything".to_string(),
                reason: "too risky".to_string(),
            }],
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: vec!["Check upstream first".to_string()],
            tested: vec!["unit tests pass".to_string()],
            not_tested: vec!["load testing".to_string()],
            related: vec![],
            extensions: vec![],
            source: AtomSource::Trailer,
        }
    }

    #[test]
    fn compact_summary_includes_counts() {
        let atom = make_atom("Fix auth token refresh");
        let summary = compact_summary(&atom);
        assert!(summary.contains("Fix auth token refresh"));
        assert!(summary.contains("C:2"));
        assert!(summary.contains("R:1"));
        assert!(summary.contains("D:1"));
        assert!(summary.contains("abc1234"));
    }

    #[test]
    fn compact_summary_no_counts_when_empty() {
        let mut atom = make_atom("Simple commit");
        atom.constraints.clear();
        atom.rejected.clear();
        atom.directives.clear();
        let summary = compact_summary(&atom);
        assert!(!summary.contains("C:"));
        assert!(!summary.contains("R:"));
        assert!(!summary.contains("D:"));
    }

    #[test]
    fn should_compact_above_threshold() {
        assert!(should_compact(0.8, 0.7));
        assert!(should_compact(1.0, 0.7));
    }

    #[test]
    fn should_not_compact_below_threshold() {
        assert!(!should_compact(0.5, 0.7));
        assert!(!should_compact(0.7, 0.7)); // equal is not above
        assert!(!should_compact(0.0, 0.7));
    }

    #[test]
    fn compact_atom_in_place_clears_children() {
        let mut atom = make_atom("Fix auth token refresh");
        assert!(!atom.constraints.is_empty());
        assert!(!atom.rejected.is_empty());
        assert!(!atom.directives.is_empty());

        compact_atom_in_place(&mut atom);

        assert!(atom.constraints.is_empty());
        assert!(atom.rejected.is_empty());
        assert!(atom.directives.is_empty());
        assert!(atom.tested.is_empty());
        assert!(atom.not_tested.is_empty());
        // Intent preserved
        assert_eq!(atom.intent, "Fix auth token refresh");
        // Body is now the summary
        assert!(atom.body.as_ref().unwrap().contains("C:2"));
    }

    #[test]
    fn compact_atom_in_place_reduces_token_estimate() {
        let atom = make_atom("Fix auth token refresh");
        let before = crate::query::budget::estimate_tokens(&atom);

        let mut compacted = atom;
        compact_atom_in_place(&mut compacted);
        let after = crate::query::budget::estimate_tokens(&compacted);

        assert!(
            after < before,
            "compacted tokens ({after}) should be less than original ({before})"
        );
    }
}
