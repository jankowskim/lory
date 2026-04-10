//! Stale detection — identifies outdated assumptions and constraints.
//!
//! Analyzes [`LoryAtom`] records against current repository state to flag
//! decisions that may need revisiting. Three independent heuristics produce
//! a staleness score in `[0.0, 1.0]`; the final score is the **maximum** of
//! all individual scores (spec Section 10).
//!
//! # Heuristics (spec Section 10.1)
//!
//! | Heuristic | Score formula | Default threshold |
//! |---|---|---|
//! | **Time-based** | `min(1.0, days_since_commit / threshold)` | 180 days |
//! | **Contradiction** | `0.5` if a rejected alternative was later implemented | — |
//! | **Code drift** | `min(1.0, drift_ratio / threshold)` | 0.7 (70%) |
//!
//! ## Time-based staleness
//!
//! Simply measures how long ago a constraint was written. A constraint at
//! exactly the threshold date scores 1.0. Newer constraints score
//! proportionally less. The threshold is configurable via
//! [`StaleConfig::staleness_threshold_days`].
//!
//! ## Contradiction detection
//!
//! Checks whether a rejected alternative (`Rejected: <alt> | <reason>`) was
//! later implemented in a newer commit. Detection is keyword-based in v1:
//!
//! 1. Extract significant words from the alternative (length >= 4, not stop words).
//! 2. For each newer atom, check if its intent or body contains >= 75% of those keywords.
//! 3. If a match is found, score = 0.5 and the newer commit hash is recorded.
//!
//! This is intentionally coarse — false positives are acceptable for a
//! heuristic that surfaces items for human review.
//!
//! ## Code drift
//!
//! Measures how much the files referenced by a constraint have changed since
//! it was written:
//!
//! ```text
//! changed_lines = git_diff_stat(atom.commit_hash, HEAD, atom.files_changed)
//! total_lines   = sum(line_count(f) for f in atom.files_changed)
//! drift_ratio   = changed_lines / total_lines
//! score         = min(1.0, drift_ratio / drift_threshold)
//! ```
//!
//! The threshold is configurable via [`StaleConfig::drift_threshold`].
//!
//! # Output format (spec Section 10.2)
//!
//! ```text
//! ⚠ STALE (0.85): Constraint from a1b2c3d (2024-01-15)
//!   "Auth service does not support token introspection"
//!   Reason: 87% of src/auth/interceptor.rs has changed since this constraint was written
//!   Recommendation: Verify if this constraint still applies
//!
//! ⚠ CONTRADICTED (0.50): Rejection from b2c3d4e (2024-02-20)
//!   "Background refresh on timer | race condition"
//!   Contradicted by: c3d4e5f (2024-09-10) "Implement background token refresh"
//!   Recommendation: Review whether the race condition was resolved
//! ```
//!
//! [`LoryAtom`]: crate::atom::LoryAtom
//! [`StaleConfig::staleness_threshold_days`]: crate::config::StaleConfig::staleness_threshold_days
//! [`StaleConfig::drift_threshold`]: crate::config::StaleConfig::drift_threshold

pub mod detector;

/// A stale detection finding. See spec Section 10.2 for output format.
///
/// Each finding ties a single [`LoryAtom`] to the heuristic that flagged it,
/// with a numeric score and a human-readable explanation suitable for CLI
/// output.
///
/// When multiple heuristics fire for the same atom, only the highest-scoring
/// finding is returned (the final staleness score is the max of all
/// individual scores).
///
/// [`LoryAtom`]: crate::atom::LoryAtom
#[derive(Debug)]
pub struct StaleFinding<'a> {
    /// Reference to the atom containing the stale information
    pub atom: &'a crate::atom::LoryAtom,
    /// Staleness score in [0.0, 1.0] — the maximum across all heuristics
    pub score: f64,
    /// Which heuristic produced the highest score
    pub reason: StaleReason,
    /// Human-readable explanation (displayed under the finding header)
    pub explanation: String,
}

/// The heuristic that flagged a finding as stale. See spec Section 10.1.
#[derive(Debug, Clone, PartialEq)]
pub enum StaleReason {
    /// Constraint is older than the staleness threshold.
    ///
    /// Score: `min(1.0, days_old / threshold_days)`.
    TimeBased { days_old: u64 },

    /// A rejected alternative was later implemented in `by_commit`.
    ///
    /// Score is always `0.5` when detected.
    Contradicted { by_commit: String },

    /// Files have changed significantly since the constraint was written.
    ///
    /// Score: `min(1.0, drift_ratio / drift_threshold)`.
    CodeDrift { drift_ratio: f64 },
}
