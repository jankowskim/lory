//! Diff review engine for constraint enforcement.
//!
//! Checks a git diff against the decision context index and reports
//! constraint violations, re-implemented rejections, and relevant directives.
//!
//! The matching algorithm is heuristic-based (keyword extraction + overlap
//! scoring), following the same approach as [`crate::stale::detector`].

pub mod checker;

use serde::Serialize;

/// Severity of a review finding.
///
/// Derived `PartialOrd`/`Ord` in declaration order: `Warning` (0) < `Violation` (1).
/// Descending sort puts violations first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum ReviewSeverity {
    /// Informational: a directive applies to a modified file.
    Warning,
    /// The diff may violate a known constraint or re-implement a rejected approach.
    Violation,
}

/// The specific type of finding with its source record data.
#[derive(Debug, Clone, Serialize)]
pub enum FindingKind {
    /// Diff contradicts a known constraint.
    ConstraintViolation {
        content: String,
        commit_hash: String,
        timestamp: String,
        matched_keywords: Vec<String>,
    },
    /// Diff re-implements a previously rejected alternative.
    RejectionReimplemented {
        alternative: String,
        reason: String,
        commit_hash: String,
        timestamp: String,
        matched_keywords: Vec<String>,
    },
    /// A directive applies to a file in the diff.
    DirectiveRelevant {
        content: String,
        commit_hash: String,
        timestamp: String,
    },
}

impl FindingKind {
    /// Return the commit hash of the source record that triggered this
    /// finding. Useful as a deterministic tiebreak key when sorting
    /// findings whose severity and score are equal (lory-ze0b).
    #[must_use]
    pub fn commit_hash(&self) -> &str {
        match self {
            FindingKind::ConstraintViolation { commit_hash, .. }
            | FindingKind::RejectionReimplemented { commit_hash, .. }
            | FindingKind::DirectiveRelevant { commit_hash, .. } => commit_hash,
        }
    }

    /// Variant rank plus the source record's own text: the last tiebreak
    /// when sorting findings (lory-z1vm). One commit can carry several
    /// constraints, rejections or directives for the same file, so
    /// `(diff_path, commit_hash)` alone leaves them in SQL row order.
    pub(crate) fn tiebreak_key(&self) -> (u8, &str, &str) {
        match self {
            FindingKind::ConstraintViolation { content, .. } => (0, content, ""),
            FindingKind::RejectionReimplemented {
                alternative,
                reason,
                ..
            } => (1, alternative, reason),
            FindingKind::DirectiveRelevant { content, .. } => (2, content, ""),
        }
    }
}

/// A single finding from the review process.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewFinding {
    /// What kind of finding this is.
    pub kind: FindingKind,
    /// Severity level.
    pub severity: ReviewSeverity,
    /// The file path in the diff that triggered this finding.
    pub diff_path: String,
    /// Keyword overlap score in \[0.0, 1.0\].
    pub match_score: f64,
    /// Human-readable explanation.
    pub explanation: String,
}

/// The full report produced by a review run.
#[derive(Debug, Serialize)]
pub struct ReviewReport {
    /// Base ref used for the diff.
    pub base_ref: String,
    /// Head ref (or "staged" / "HEAD").
    pub head_ref: String,
    /// List of files in the diff.
    pub changed_files: Vec<String>,
    /// The most important findings, at most 50 (lory-ceyr): violations
    /// first, then by score desc, with deterministic tiebreaks (lory-z1vm).
    /// Compare with [`Self::total_findings`] to see whether any were dropped.
    pub findings: Vec<ReviewFinding>,
    /// Number of findings before the cap, so consumers can tell that
    /// `findings` is a prefix (lory-ygj1).
    pub total_findings: usize,
    /// Count of all findings with severity `Violation`, including any the
    /// cap dropped from `findings`.
    pub violation_count: usize,
    /// Count of all findings with severity `Warning`, including any the
    /// cap dropped from `findings`.
    pub warning_count: usize,
}

impl ReviewReport {
    /// Number of findings the cap dropped from [`Self::findings`].
    #[must_use]
    pub fn dropped_findings(&self) -> usize {
        self.total_findings.saturating_sub(self.findings.len())
    }
}
