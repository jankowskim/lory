//! Stale detection heuristics.
//!
//! Implements the staleness scoring algorithm from spec Section 10.1.
//! Three heuristics are evaluated independently; the final staleness score
//! for an atom is the **maximum** of all individual scores.
//!
//! # Algorithm overview
//!
//! ```text
//! for each atom in atoms:
//!     scores = []
//!     scores.push(time_based_score(atom, config.staleness_threshold_days))
//!     if let Some(commit) = contradiction_score(atom, newer_atoms):
//!         scores.push((0.5, Contradicted { by_commit: commit }))
//!     scores.push(code_drift_score(repo, atom, config.drift_threshold))
//!     final_score = max(scores)
//!     if final_score > 0.0:
//!         emit StaleFinding { atom, score: final_score, reason, explanation }
//! ```
//!
//! Results are sorted by staleness score descending.

use tracing::warn;

use crate::time::Timestamp;

use crate::atom::LoryAtom;
use crate::config::StaleConfig;
use crate::output::short_hash;
use crate::stale::{StaleFinding, StaleReason};

use crate::git::parser::GitParser;
use std::collections::HashSet;

use crate::text::{extract_keywords, keyword_matches};

/// Run all stale detection heuristics against a set of atoms.
///
/// Returns findings sorted by staleness score descending. Only atoms with a
/// non-zero staleness score are included.
#[must_use]
pub fn detect_stale<'a>(
    parser: &GitParser,
    atoms: &'a [LoryAtom],
    config: &StaleConfig,
) -> Vec<StaleFinding<'a>> {
    let repo = parser.repo();
    let mut findings = Vec::new();
    let now = crate::time::now();

    // Pre-sort atoms by timestamp ascending so we can slice for newer atoms
    // instead of filtering (O(N log N) sort + O(N) slices vs O(N²) filters).
    let mut sorted_atoms: Vec<&LoryAtom> = atoms.iter().collect();
    sorted_atoms.sort_by_key(|a| a.timestamp);

    // Resolve HEAD tree once before the loop to avoid redundant lookups (lory-m5hr).
    // Each failure point logs via tracing::warn! (mirroring resolve_commit_tree)
    // so that when HEAD is detached at an invalid ref or the repo is corrupted,
    // the user sees a clear signal — previously the code silently skipped the
    // code-drift heuristic for every atom and only time/contradiction scoring
    // was applied.
    let head_tree = repo
        .head()
        .map_err(|e| warn!(error = %e, "stale: cannot resolve HEAD — code-drift analysis disabled"))
        .ok()
        .and_then(|r| {
            r.peel_to_commit()
                .map_err(|e| {
                    warn!(error = %e, "stale: cannot peel HEAD to commit — code-drift analysis disabled")
                })
                .ok()
        })
        .and_then(|c| {
            c.tree()
                .map_err(|e| {
                    warn!(error = %e, "stale: cannot read HEAD tree — code-drift analysis disabled")
                })
                .ok()
        });

    for (i, &atom) in sorted_atoms.iter().enumerate() {
        // Skip atoms with no decision content — there's nothing to go stale.
        // `has_child_records` names this narrower predicate (child-record
        // trailers only, ignoring scalars) so the decision isn't buried
        // in an open-coded conditional (lory-2y01).
        if !atom.has_child_records() {
            continue;
        }

        // Collect (score, reason, explanation) from each heuristic.
        let mut best_score: f64 = 0.0;
        let mut best_reason = None;
        let mut best_explanation = String::new();

        // 1. Time-based
        let time_score = time_based_score(atom, config.staleness_threshold_days, now);
        if time_score > best_score {
            let days_old = days_since(atom, now);
            best_score = time_score;
            best_reason = Some(StaleReason::TimeBased { days_old });
            best_explanation = format!(
                "Constraint is {days_old} days old (threshold: {} days)",
                config.staleness_threshold_days,
            );
        }

        // 2. Contradiction — all atoms after index i are newer (due to sort)
        if let Some((by_commit, detail)) = contradiction_score(atom, &sorted_atoms[i + 1..]) {
            // Contradiction scores 0.5 for keyword-based matches (lory-ju6p).
            // Only upgrade if this beats the current best (don't overwrite a
            // higher time-based or drift score).
            if 0.5 > best_score {
                best_score = 0.5;
                best_reason = Some(StaleReason::Contradicted { by_commit });
                best_explanation = detail;
            }
        }

        // 3. Code drift — compute ratio once, derive score from it
        let raw_ratio = code_drift_ratio(repo, atom, head_tree.as_ref());
        let drift = if config.drift_threshold > 0.0 {
            (raw_ratio / config.drift_threshold).min(1.0)
        } else {
            0.0
        };
        if drift > best_score {
            best_score = drift;
            best_reason = Some(StaleReason::CodeDrift {
                drift_ratio: raw_ratio,
            });
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pct = (raw_ratio * 100.0).round() as u32;
            let files: Vec<_> = atom
                .files_changed
                .iter()
                .map(|f| f.to_string_lossy().to_string())
                .collect();
            best_explanation = format!(
                "{pct}% of {} has changed since this constraint was written",
                files.join(", "),
            );
        }

        if best_score > 0.0
            && let Some(reason) = best_reason
        {
            findings.push(StaleFinding {
                atom,
                score: best_score,
                reason,
                explanation: best_explanation,
            });
        }
    }

    // Sort by score descending
    findings.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    findings
}

/// Compute the number of whole days since the atom's commit timestamp.
/// Returns 0 for future timestamps.
fn days_since(atom: &LoryAtom, now: Timestamp) -> u64 {
    let days = crate::time::days_between(atom.timestamp, now);
    if days < 0 { 0 } else { days as u64 }
}

/// Time-based staleness: `score = min(1.0, days_since_commit / threshold)`.
///
/// See spec Section 10.1 — Time-Based Staleness.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn time_based_score(atom: &LoryAtom, threshold_days: u64, now: Timestamp) -> f64 {
    if threshold_days == 0 {
        return 1.0;
    }
    let days = days_since(atom, now);
    let score = days as f64 / threshold_days as f64;
    score.min(1.0)
}

/// Contradiction detection: check if a rejected alternative was later implemented.
///
/// Returns `Some((commit_hash, explanation))` if a contradiction is found,
/// or `None` otherwise. Score is 0.5 for keyword-based matches (lory-ju6p).
///
/// # Adversarial risk (lory-2cnb)
///
/// A malicious committer can craft commit messages that keyword-match a
/// rejected alternative, causing a false-positive contradiction that marks the
/// original constraint as stale. Contradictions should therefore be treated as
/// **warnings** (surfacing review candidates) rather than automatic
/// suppressions of constraints. Downstream consumers must not silently discard
/// constraints solely because a contradiction was detected.
///
/// See spec Section 10.1 — Contradiction Detection.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn contradiction_score(
    atom: &LoryAtom,
    newer_atoms: &[&LoryAtom],
) -> Option<(String, String)> {
    // Pre-compute lowercase text AND the tokenized word set for all
    // newer atoms once, sorted by timestamp descending so the first
    // match is the most recent (lory-47d). Hoisting the tokenization
    // out of the inner loop reduces the asymptotic cost from
    // O(R × N × L) to O(N × L + R × N × K) where R is rejections per
    // atom, N is newer atoms, L is text length, K is keywords —
    // non-trivial when a single commit has many Rejected: trailers
    // against a large newer-atom set (lory-s5nb).
    //
    // Note: `text_words` borrows from `text`, so we keep `text` alive
    // by storing it alongside the borrowed set in the same tuple.
    let mut newer_with_words: Vec<(&LoryAtom, String)> = newer_atoms
        .iter()
        .map(|&a| {
            let mut text = a.intent.to_lowercase();
            if let Some(ref body) = a.body {
                text.push(' ');
                text.push_str(&body.to_lowercase());
            }
            (a, text)
        })
        .collect();
    newer_with_words.sort_by_key(|b| std::cmp::Reverse(b.0.timestamp));
    let newer_with_words: Vec<(&LoryAtom, HashSet<&str>)> = newer_with_words
        .iter()
        .map(|(atom, text)| {
            let words: HashSet<&str> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() > 2)
                .collect();
            (*atom, words)
        })
        .collect();

    for rejection in &atom.rejected {
        let keywords = extract_keywords(&rejection.alternative);
        if keywords.len() < 3 {
            continue; // Not enough keywords for reliable matching
        }

        for (newer, text_words) in &newer_with_words {
            let matched = keywords
                .iter()
                .filter(|kw| keyword_matches(kw, text_words))
                .count();
            let ratio = matched as f64 / keywords.len() as f64;

            if ratio >= 0.80 {
                let short_hash = short_hash(&newer.commit_hash, 7);
                let detail = format!(
                    "Rejected alternative {:?} was contradicted by {} {:?} (keyword-match confidence: moderate)",
                    rejection.alternative, short_hash, newer.intent,
                );
                return Some((newer.commit_hash.clone(), detail));
            }
        }
    }
    None
}

/// Code drift: measure how much the affected files have changed since the atom.
///
/// Returns `min(1.0, drift_ratio / threshold)`.
///
/// See spec Section 10.1 — Code Drift.
#[cfg(test)]
#[must_use]
fn code_drift_score(parser: &GitParser, atom: &LoryAtom, threshold: f64) -> f64 {
    if atom.files_changed.is_empty() || threshold <= 0.0 {
        return 0.0;
    }
    let ratio = code_drift_ratio(parser.repo(), atom, None);
    (ratio / threshold).min(1.0)
}

/// Resolve the tree snapshot for a given commit hash.
///
/// Returns `None` (with a warning) if the OID is invalid, the commit is
/// missing, or the tree cannot be read. Each warning now includes the
/// full `git2::Error` (not just a fixed label) so operators tracing a
/// "stale analysis skipped commit X" report can distinguish a corrupt
/// object store from a simple "not found" and act accordingly (lory-mn7j).
fn resolve_commit_tree<'a>(
    repo: &'a git2::Repository,
    commit_hash: &str,
) -> Option<git2::Tree<'a>> {
    let oid = git2::Oid::from_str(commit_hash)
        .map_err(|e| warn!(commit = %commit_hash, error = %e, "resolve_commit_tree: invalid OID"))
        .ok()?;
    let commit = repo
        .find_commit(oid)
        .map_err(|e| warn!(commit = %commit_hash, error = %e, "resolve_commit_tree: commit lookup failed"))
        .ok()?;
    commit
        .tree()
        .map_err(
            |e| warn!(commit = %commit_hash, error = %e, "resolve_commit_tree: cannot read tree"),
        )
        .ok()
}

/// Count total lines across `files` in the given tree.
///
/// Deleted files (not present in tree) are counted as `deleted_proxy` lines
/// so that drift still registers for them.
fn count_lines_in_tree(
    repo: &git2::Repository,
    tree: &git2::Tree<'_>,
    files: &[std::path::PathBuf],
    deleted_proxy: usize,
) -> usize {
    let mut total: usize = 0;
    for path in files {
        let path_str = path.to_string_lossy();
        match tree.get_path(std::path::Path::new(path_str.as_ref())) {
            Ok(entry) => {
                if let Ok(blob) = repo.find_blob(entry.id())
                    && !blob.is_binary()
                {
                    #[allow(clippy::naive_bytecount)]
                    let newlines = blob.content().iter().filter(|&&b| b == b'\n').count();
                    total += newlines;
                    if !blob.content().is_empty() && blob.content().last() != Some(&b'\n') {
                        total += 1;
                    }
                }
            }
            Err(_) => total += deleted_proxy,
        }
    }
    total
}

/// Compute the raw drift ratio for an atom (`changed_lines` / `total_lines`).
///
/// If `pre_resolved_head` is `Some`, uses that tree as HEAD (avoids redundant
/// HEAD resolution per atom — lory-m5hr). Otherwise resolves HEAD from the repo.
///
/// Returns 0.0 if there's nothing to compare (no files, or git errors).
#[allow(clippy::cast_precision_loss)]
fn code_drift_ratio(
    repo: &git2::Repository,
    atom: &LoryAtom,
    pre_resolved_head: Option<&git2::Tree<'_>>,
) -> f64 {
    if atom.files_changed.is_empty() {
        return 0.0;
    }

    let Some(old_tree) = resolve_commit_tree(repo, &atom.commit_hash) else {
        return 0.0;
    };

    // Use pre-resolved HEAD tree if available, otherwise resolve from repo (lory-m5hr)
    let fallback_tree;
    let new_tree = if let Some(head_tree) = pre_resolved_head {
        head_tree
    } else {
        let Ok(head_ref) = repo.head() else {
            warn!(commit = %atom.commit_hash, "code_drift_ratio: cannot resolve HEAD");
            return 0.0;
        };
        let Ok(head_commit) = head_ref.peel_to_commit() else {
            warn!(commit = %atom.commit_hash, "code_drift_ratio: HEAD is not a commit");
            return 0.0;
        };
        let Ok(tree) = head_commit.tree() else {
            warn!(commit = %atom.commit_hash, "code_drift_ratio: cannot read HEAD tree");
            return 0.0;
        };
        fallback_tree = tree;
        &fallback_tree
    };

    let mut opts = git2::DiffOptions::new();
    for path in &atom.files_changed {
        opts.pathspec(path);
    }

    let Ok(diff) = repo.diff_tree_to_tree(Some(&old_tree), Some(new_tree), Some(&mut opts)) else {
        warn!(commit = %atom.commit_hash, "code_drift_ratio: tree-to-tree diff failed");
        return 0.0;
    };

    let Ok(stats) = diff.stats() else {
        warn!(commit = %atom.commit_hash, "code_drift_ratio: diff stats failed");
        return 0.0;
    };

    let changed_lines = stats.insertions().saturating_add(stats.deletions());
    let total_lines = count_lines_in_tree(repo, new_tree, &atom.files_changed, changed_lines);

    if total_lines == 0 {
        return 0.0;
    }

    changed_lines as f64 / total_lines as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::Rejection;
    use crate::test_fixtures::TestAtomBuilder;
    use std::path::PathBuf;

    fn make_atom(days_ago: i64, commit_hash: &str) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash(commit_hash)
            .days_ago(days_ago)
            .constraints(&["Some constraint"])
            .build()
    }

    // ── Time-based staleness ──────────────────────────────────────────
    //
    // FLAKINESS WINDOW NOTE (lory-smyv)
    //
    // These tests call `crate::time::now()` directly rather than injecting a clock.
    // That is intentional — the risk window is narrow because
    // `TestAtomBuilder::days_ago(N)` constructs timestamps relative to the
    // same wall clock each test will read, and the tests never compare
    // against a constant timestamp. A test is flaky only if the monotonic
    // clock crosses an assertion boundary *between* the
    // `make_atom(N).build()` call (which captures `now - N days`) and the
    // `time_based_score(atom, threshold, crate::time::now())` call immediately
    // below it. That gap is microseconds, well under the one-day
    // resolution of the staleness score. We accept the sub-second window
    // rather than add clock-injection plumbing for negligible benefit.
    //
    // If these tests ever flake, the fix is to capture `let now =
    // crate::time::now();` once and pass it to both `days_ago(...)` (via a new
    // `at(now)` helper) and `time_based_score(...)` — not to add a full
    // clock trait. Filing a new bead is preferred to piecemeal changes.

    #[test]
    fn time_based_old_constraint_flagged() {
        let atom = make_atom(200, "aaa1111aaa1111");
        let score = time_based_score(&atom, 180, crate::time::now());
        assert!((score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn time_based_recent_constraint_not_flagged() {
        let atom = make_atom(30, "bbb2222bbb2222");
        let score = time_based_score(&atom, 180, crate::time::now());
        assert!(score > 0.1 && score < 0.25, "score was {score}");
    }

    #[test]
    fn time_based_exactly_at_threshold() {
        let atom = make_atom(180, "ccc3333ccc3333");
        let score = time_based_score(&atom, 180, crate::time::now());
        assert!((score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn time_based_future_atom_returns_zero() {
        let atom = make_atom(-10, "ddd4444ddd4444");
        let score = time_based_score(&atom, 180, crate::time::now());
        assert!((score - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn time_based_zero_threshold_everything_stale() {
        let atom = make_atom(1, "eee5555eee5555");
        let score = time_based_score(&atom, 0, crate::time::now());
        assert!((score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn time_based_huge_threshold_near_zero() {
        let atom = make_atom(365, "fff6666fff6666");
        let score = time_based_score(&atom, u64::MAX, crate::time::now());
        assert!(score < 0.001, "score was {score}");
    }

    // ── Contradiction detection ───────────────────────────────────────

    #[test]
    fn contradiction_rejected_alt_later_implemented() {
        let mut atom = make_atom(200, "aaa1111aaa1111");
        atom.rejected = vec![Rejection {
            alternative: "Background token refresh using periodic timer scheduler rotation"
                .to_string(),
            reason: "race condition".to_string(),
        }];

        let mut newer = make_atom(50, "bbb2222bbb2222");
        newer.intent =
            "Implement background token refresh using periodic timer scheduler".to_string();

        let newer_refs = vec![&newer];
        let result = contradiction_score(&atom, &newer_refs);
        assert!(result.is_some(), "should detect contradiction");
        let (commit, _detail) = result.unwrap();
        assert_eq!(commit, "bbb2222bbb2222");
    }

    #[test]
    fn contradiction_no_match_returns_none() {
        let mut atom = make_atom(200, "aaa1111aaa1111");
        atom.rejected = vec![Rejection {
            alternative: "extend token TTL to 24h".to_string(),
            reason: "security violation".to_string(),
        }];

        let mut newer = make_atom(50, "bbb2222bbb2222");
        newer.intent = "Fix database connection pooling".to_string();

        let newer_refs = vec![&newer];
        let result = contradiction_score(&atom, &newer_refs);
        assert!(result.is_none());
    }

    #[test]
    fn contradiction_ignores_older_atoms() {
        let mut atom = make_atom(100, "aaa1111aaa1111");
        atom.rejected = vec![Rejection {
            alternative: "Background token refresh using periodic timer scheduler rotation"
                .to_string(),
            reason: "race condition".to_string(),
        }];

        // This atom is older, so it should not be in newer_atoms
        let mut older = make_atom(200, "bbb2222bbb2222");
        older.intent =
            "Implement background token refresh using periodic timer scheduler".to_string();

        // newer_atoms is empty (older shouldn't be included)
        let newer_refs: Vec<&LoryAtom> = vec![];
        let result = contradiction_score(&atom, &newer_refs);
        assert!(result.is_none());
    }

    #[test]
    fn contradiction_stop_words_filtered() {
        // "Use the simple approach with caching"
        // stop words: "the", "with" -> filtered
        // short words: "Use" (3 chars) -> filtered
        // significant: "simple", "approach", "caching"
        let keywords = extract_keywords("Use the simple approach with caching");
        assert_eq!(keywords.len(), 3);
        assert!(keywords.contains(&"simple".to_string()));
        assert!(keywords.contains(&"approach".to_string()));
        assert!(keywords.contains(&"caching".to_string()));
    }

    #[test]
    fn contradiction_common_short_words_not_over_matching() {
        // Rejected alternative with common short words should not trigger
        // contradiction when fewer than 3 keywords are extracted.
        let mut atom = make_atom(200, "aaa1111aaa1111");
        atom.rejected = vec![Rejection {
            alternative: "Use the add method".to_string(),
            reason: "too slow".to_string(),
        }];

        // "method" is the only keyword (>= 4 chars, not a stop word).
        // "Use"=3, "the"=stop, "add"=3 → only "method" remains.
        // With min-3-keyword guard, this is skipped as unreliable.
        let mut newer = make_atom(50, "bbb2222bbb2222");
        newer.intent = "Refactor method dispatch".to_string();

        let newer_refs = vec![&newer];
        let result = contradiction_score(&atom, &newer_refs);
        // Only 1 keyword extracted — below the minimum of 3, so no contradiction.
        assert!(result.is_none());
    }

    #[test]
    fn contradiction_four_char_words_included() {
        // "auth" is 4 chars and should now be included (>= 4, not > 4)
        let keywords = extract_keywords("auth token refresh");
        assert!(keywords.contains(&"auth".to_string()));
    }

    #[test]
    fn contradiction_cross_directory_still_flags() {
        // Rejected alternative later implemented in a different directory
        // should still flag — contradiction is keyword-based, not path-based.
        let mut atom = make_atom(200, "aaa1111aaa1111");
        atom.files_changed = vec![PathBuf::from("src/auth/mod.rs")];
        atom.rejected = vec![Rejection {
            alternative: "Background token refresh using periodic timer scheduler rotation"
                .to_string(),
            reason: "race condition".to_string(),
        }];

        let mut newer = make_atom(50, "bbb2222bbb2222");
        newer.files_changed = vec![PathBuf::from("src/scheduler/refresh.rs")];
        newer.intent =
            "Implement background token refresh using periodic timer scheduler".to_string();

        let newer_refs = vec![&newer];
        let result = contradiction_score(&atom, &newer_refs);
        assert!(
            result.is_some(),
            "cross-directory contradiction should flag"
        );
    }

    #[test]
    fn contradiction_multiple_newer_matches_returns_most_recent() {
        let mut atom = make_atom(200, "aaa1111aaa1111");
        atom.rejected = vec![Rejection {
            alternative: "Background token refresh using periodic timer scheduler rotation"
                .to_string(),
            reason: "race condition".to_string(),
        }];

        let mut newer1 = make_atom(100, "bbb2222bbb2222");
        newer1.intent =
            "Implement background token refresh using periodic timer scheduler".to_string();

        let mut newer2 = make_atom(50, "ccc3333ccc3333");
        newer2.intent =
            "Refactor background token refresh using periodic timer scheduler rotation".to_string();

        let newer_refs = vec![&newer1, &newer2];
        let result = contradiction_score(&atom, &newer_refs);
        assert!(result.is_some());
        let (commit, _) = result.unwrap();
        assert_eq!(commit, "ccc3333ccc3333", "should return most recent match");
    }

    // ── Code drift (unit-testable parts) ──────────────────────────────

    #[test]
    fn code_drift_empty_files_changed_returns_zero() {
        let td = tempfile::tempdir().unwrap();
        let _repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let mut atom = make_atom(100, "aaa1111aaa1111");
        atom.files_changed = vec![];

        let score = code_drift_score(&parser, &atom, 0.7);
        assert!((score - 0.0).abs() < f64::EPSILON);
    }

    // ── Code drift (integration with real repo) ───────────────────────

    #[test]
    fn code_drift_significant_changes_flagged() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let file_path = td.path().join("test.rs");
        std::fs::write(&file_path, "line1\nline2\nline3\nline4\nline5\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("test.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        let initial_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();

        std::fs::write(
            &file_path,
            "new1\nnew2\nnew3\nnew4\nnew5\nnew6\nnew7\nnew8\nnew9\nnew10\n",
        )
        .unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("test.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.find_commit(initial_oid).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Big change", &tree, &[&parent])
            .unwrap();

        let mut atom = make_atom(100, &initial_oid.to_string());
        atom.files_changed = vec![PathBuf::from("test.rs")];

        let score = code_drift_score(&parser, &atom, 0.7);
        assert!(score > 0.5, "score was {score}, expected > 0.5");
    }

    #[test]
    fn code_drift_minor_changes_low_score() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let content: String = (1..=20).map(|i| format!("line{i}\n")).collect();
        let file_path = td.path().join("big.rs");
        std::fs::write(&file_path, &content).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("big.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        let initial_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let new_content: String = (1..=20)
            .map(|i| {
                if i == 1 {
                    "changed\n".to_string()
                } else {
                    format!("line{i}\n")
                }
            })
            .collect();
        std::fs::write(&file_path, &new_content).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("big.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.find_commit(initial_oid).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Small fix", &tree, &[&parent])
            .unwrap();

        let mut atom = make_atom(100, &initial_oid.to_string());
        atom.files_changed = vec![PathBuf::from("big.rs")];

        let score = code_drift_score(&parser, &atom, 0.7);
        assert!(score < 0.3, "score was {score}, expected < 0.3");
    }

    #[test]
    fn code_drift_deleted_file_treated_as_full_drift() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let file_path = td.path().join("gone.rs");
        std::fs::write(&file_path, "line1\nline2\nline3\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("gone.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        let initial_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Add file", &tree, &[])
            .unwrap();

        std::fs::remove_file(&file_path).unwrap();
        let mut index = repo.index().unwrap();
        index.remove_path(std::path::Path::new("gone.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.find_commit(initial_oid).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Delete file", &tree, &[&parent])
            .unwrap();

        let mut atom = make_atom(100, &initial_oid.to_string());
        atom.files_changed = vec![PathBuf::from("gone.rs")];

        let score = code_drift_score(&parser, &atom, 0.7);
        assert!(
            score > 0.9,
            "score was {score}, expected > 0.9 for deleted file"
        );
    }

    #[test]
    fn code_drift_empty_file_no_division_by_zero() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        // Create commit with an empty file
        let file_path = td.path().join("empty.rs");
        std::fs::write(&file_path, "").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("empty.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        let initial_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Add empty file", &tree, &[])
            .unwrap();

        let mut atom = make_atom(100, &initial_oid.to_string());
        atom.files_changed = vec![PathBuf::from("empty.rs")];

        // Should not panic (no division by zero) — total_lines = 0 → returns 0.0
        let score = code_drift_score(&parser, &atom, 0.7);
        assert!(score.is_finite(), "score should be finite, not NaN");
    }

    // ── Combined / integration ────────────────────────────────────────

    #[test]
    fn combined_multiple_heuristics_takes_max() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let file_path = td.path().join("test.rs");
        std::fs::write(&file_path, "a\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("test.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Init", &tree, &[])
            .unwrap();

        // Atom from 90 days ago — time score = 90/180 = 0.5
        let atom = make_atom(90, "0000000000000000000000000000000000000000");
        let config = StaleConfig {
            staleness_threshold_days: 180,
            drift_threshold: 0.7,
        };

        let atoms = [atom];
        let findings = detect_stale(&parser, &atoms, &config);
        assert_eq!(findings.len(), 1);
        let score = findings[0].score;
        assert!(score > 0.4 && score < 0.6, "score was {score}");
    }

    #[test]
    fn no_stale_atoms_returns_empty() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let file_path = td.path().join("test.rs");
        std::fs::write(&file_path, "a\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("test.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Init", &tree, &[])
            .unwrap();

        let mut atom = make_atom(0, "0000000000000000000000000000000000000000");
        atom.files_changed = vec![];
        atom.constraints = vec![];

        let config = StaleConfig {
            staleness_threshold_days: 180,
            drift_threshold: 0.7,
        };

        let atoms = [atom];
        let findings = detect_stale(&parser, &atoms, &config);
        assert!(findings.is_empty());
    }

    #[test]
    fn results_sorted_by_score_descending() {
        let td = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(td.path()).unwrap();
        let parser = GitParser::open(td.path()).unwrap();

        let file_path = td.path().join("test.rs");
        std::fs::write(&file_path, "a\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("test.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "t@t.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Init", &tree, &[])
            .unwrap();

        let config = StaleConfig {
            staleness_threshold_days: 180,
            drift_threshold: 0.7,
        };

        let atom_old = make_atom(200, "1111111111111111111111111111111111111111");
        let atom_mid = make_atom(90, "2222222222222222222222222222222222222222");
        let atom_new = make_atom(10, "3333333333333333333333333333333333333333");

        let atoms = [atom_old, atom_mid, atom_new];
        let findings = detect_stale(&parser, &atoms, &config);
        assert!(findings.len() >= 2);
        for w in findings.windows(2) {
            assert!(
                w[0].score >= w[1].score,
                "not sorted: {} < {}",
                w[0].score,
                w[1].score,
            );
        }
    }

    // ── Keyword extraction ────────────────────────────────────────────

    #[test]
    fn extract_keywords_filters_short_and_stop_words() {
        let kws = extract_keywords("Use the simple approach with caching");
        assert!(!kws.contains(&"use".to_string())); // 3 chars
        assert!(!kws.contains(&"the".to_string())); // stop word (also < 4)
        assert!(!kws.contains(&"with".to_string())); // stop word
        assert!(kws.contains(&"simple".to_string()));
        assert!(kws.contains(&"approach".to_string()));
        assert!(kws.contains(&"caching".to_string()));
    }

    #[test]
    fn extract_keywords_empty_on_all_short() {
        let kws = extract_keywords("go do it");
        assert!(kws.is_empty());
    }

    #[test]
    fn extract_keywords_includes_four_char_words() {
        let kws = extract_keywords("auth user role");
        assert!(kws.contains(&"auth".to_string()));
        assert!(kws.contains(&"user".to_string()));
        assert!(kws.contains(&"role".to_string()));
    }

    #[test]
    fn extract_keywords_handles_unicode() {
        let kws = extract_keywords("Müller Ñoño café résumé");
        // All are >= 4 chars after trimming
        assert!(!kws.is_empty());
        assert!(kws.contains(&"müller".to_string()));
        assert!(kws.contains(&"café".to_string()));
        assert!(kws.contains(&"résumé".to_string()));
    }
}
