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

use crate::LoryAtom;
use crate::index::IndexError;
use crate::index::store::IndexStore;

/// Default cap on atoms loaded for whole-repository stale scans.
///
/// Prevents unbounded memory/CPU usage when no path filter is specified.
pub const DEFAULT_MAX_STALE_ATOMS: usize = 1000;

/// Result of loading and filtering atoms for stale detection.
pub struct StaleAtomSet {
    /// The atoms that passed all filters (older-than, truncation).
    pub atoms: Vec<LoryAtom>,
    /// Whether the result was truncated to `max_atoms`.
    pub truncated: bool,
}

/// Load and filter atoms for stale detection.
///
/// Performs the shared orchestration that both CLI and MCP need:
/// 1. Load atoms by path (or all atoms if `path` is `None`)
/// 2. Apply `older_than_days` pre-filter (keep only atoms older than cutoff)
/// 3. Truncate to `max_atoms` and set the truncation flag
///
/// # Arguments
///
/// * `store` — The index store to load atoms from
/// * `path` — Optional path filter; `None` loads all atoms (capped)
/// * `older_than_days` — If `Some(d)`, keep only atoms older than `d` days
/// * `max_atoms` — Maximum number of atoms to return
pub fn load_atoms_for_stale(
    store: &IndexStore,
    path: Option<&str>,
    older_than_days: Option<u64>,
    max_atoms: usize,
) -> Result<StaleAtomSet, IndexError> {
    // Load atoms by path or all, both with SQL-level caps so an attacker
    // can't force materialisation of the full repo history by targeting
    // a broad path like "" / "." / "src/" (lory-un3). The path cap is
    // `max_atoms + 1` so the truncation-flag signal still fires
    // correctly when the true result count is >= max_atoms.
    let atoms = match path {
        Some(p) => store.query_by_path(p, Some(max_atoms + 1))?,
        None => store.all_atoms(Some(max_atoms))?,
    };

    // Apply older-than-days pre-filter. Reject values >= 2^63 explicitly
    // rather than relying on callers: a wrap-around would silently produce a
    // cutoff far in the future and treat every atom as stale (lory-xh1z).
    // Smaller values that still reach past the representable range saturate
    // in `days_before` instead of panicking (lory-sdhz).
    let atoms = if let Some(days) = older_than_days {
        if i64::try_from(days).is_err() {
            return Err(IndexError::SyncError {
                operation: "load_atoms_for_stale",
                details: format!("older_than_days too large: {days}"),
            });
        }
        let cutoff = crate::time::days_before(crate::time::now(), days);
        atoms.into_iter().filter(|a| a.timestamp < cutoff).collect()
    } else {
        atoms
    };

    // Truncate to max_atoms
    let truncated = atoms.len() > max_atoms;
    let atoms = if truncated {
        atoms[..max_atoms].to_vec()
    } else {
        atoms
    };

    Ok(StaleAtomSet { atoms, truncated })
}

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

/// Serializable representation of a stale finding for JSON output.
///
/// `StaleFinding` borrows atoms, so it cannot derive `Serialize` directly.
/// This owned struct provides a clean JSON schema for CLI and MCP output.
#[derive(Debug, serde::Serialize)]
pub struct StaleFindingOutput {
    pub commit_hash: String,
    pub timestamp: String,
    pub intent: String,
    pub score: f64,
    pub reason: StaleReasonOutput,
    pub explanation: String,
}

/// Serializable representation of a stale reason for JSON output.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "type")]
pub enum StaleReasonOutput {
    #[serde(rename = "time_based")]
    TimeBased { days_old: u64 },
    #[serde(rename = "contradicted")]
    Contradicted { by_commit: String },
    #[serde(rename = "code_drift")]
    CodeDrift { drift_ratio: f64 },
}

impl<'a> From<&StaleFinding<'a>> for StaleFindingOutput {
    fn from(f: &StaleFinding<'a>) -> Self {
        StaleFindingOutput {
            commit_hash: f.atom.commit_hash.clone(),
            timestamp: crate::time::to_rfc3339(f.atom.timestamp),
            intent: f.atom.intent.clone(),
            score: f.score,
            reason: match &f.reason {
                StaleReason::TimeBased { days_old } => StaleReasonOutput::TimeBased {
                    days_old: *days_old,
                },
                StaleReason::Contradicted { by_commit } => StaleReasonOutput::Contradicted {
                    by_commit: by_commit.clone(),
                },
                StaleReason::CodeDrift { drift_ratio } => StaleReasonOutput::CodeDrift {
                    drift_ratio: *drift_ratio,
                },
            },
            explanation: f.explanation.clone(),
        }
    }
}
