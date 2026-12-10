//! Incremental index synchronization.
//!
//! [`IndexSync`] orchestrates populating and updating the SQLite index
//! by reading atoms from [`GitParser`] and
//! writing them through [`IndexStore`].
//!
//! See spec Section 5.2 (Index Lifecycle).

use std::borrow::BorrowMut;
use std::collections::HashSet;

use super::store::{IndexStore, SyncState};
use crate::atom::LoryAtom;
use crate::git::parser::GitParser;

/// Sentinel value written to `sync_state.last_commit` before a full scan begins.
/// If the process crashes mid-scan, recovery can detect this marker and rebuild.
const SCAN_IN_PROGRESS_MARKER: &str = "SCAN_IN_PROGRESS";

/// Sync semantics recorded in the index (see [`IndexStore::sync_version`]).
///
/// Version 1: the index holds exactly the atoms of HEAD's history, because
/// incremental syncs also delete atoms of commits HEAD no longer reaches
/// (lory-mzs6). Indexes from earlier versions only ever added atoms, so they
/// may still hold amended or rebased commits; [`IndexSync::ensure_current`]
/// rebuilds them once.
pub const SYNC_VERSION: u32 = 1;

/// Report returned after a sync operation completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Number of new atoms added during this sync.
    pub atoms_added: usize,
    /// Number of atoms an incremental sync deleted: HEAD no longer reaches
    /// their commits (amend, rebase, reset, branch switch), or the commit
    /// lost its lory note and has no trailers. Always 0 for a full scan,
    /// which starts from an empty index.
    pub atoms_removed: usize,
    /// Number of indexed atoms an incremental sync read again because their
    /// lory note was added, changed or removed (lory-zoz6). Always 0 for a
    /// full scan.
    pub atoms_updated: usize,
    /// Total atoms in the index after this sync.
    pub total_atoms: usize,
    /// Hash of the latest indexed commit (HEAD at sync time).
    pub head_commit: String,
    /// Whether this was a full scan or incremental sync.
    pub full_scan: bool,
}

/// Orchestrates index synchronization between git history and SQLite.
///
/// Owns its [`IndexStore`] by default. `S` may also be `&mut IndexStore`, so
/// a store that lives elsewhere, such as the one inside a long-lived
/// [`QueryEngine`](crate::query::engine::QueryEngine), can be synced in
/// place (lory-2m0u).
pub struct IndexSync<S: BorrowMut<IndexStore> = IndexStore> {
    parser: GitParser,
    store: S,
}

impl IndexSync {
    /// Default chunk size used by [`full_scan`](Self::full_scan) when
    /// processing atoms in batches to bound peak memory.
    ///
    /// Shared with the parser's in-memory collector
    /// (see `crates/lory-core/src/git/parser.rs::walk_revwalk`) so the
    /// two memory-peak knobs stay in lockstep — tuning one without the
    /// other made no sense (lory-ojhx). Changes here should be mirrored
    /// there.
    pub const FULL_SCAN_CHUNK_SIZE: usize = 500;
}

impl<S: BorrowMut<IndexStore>> IndexSync<S> {
    /// Create a new `IndexSync` from a parser and store.
    #[must_use]
    pub fn new(parser: GitParser, store: S) -> Self {
        Self { parser, store }
    }

    /// Consume self and return the inner store.
    ///
    /// Useful when the caller needs continued access to the store after sync.
    #[must_use]
    pub fn into_store(self) -> S {
        self.store
    }

    /// Borrow the inner `IndexStore`.
    #[must_use]
    pub fn store(&self) -> &IndexStore {
        self.store.borrow()
    }

    /// Mutably borrow the inner `IndexStore`.
    pub fn store_mut(&mut self) -> &mut IndexStore {
        self.store.borrow_mut()
    }

    /// Perform a full scan of the entire git history.
    ///
    /// The index ends up holding exactly the atoms of HEAD's history: atoms
    /// already in it are deleted first, so re-running `lory init` without
    /// `--rebuild` does not keep commits HEAD no longer reaches (lory-mzs6).
    ///
    /// Uses [`GitParser::walk_all_chunked`] to process atoms in batches of
    /// [`FULL_SCAN_CHUNK_SIZE`](IndexSync::FULL_SCAN_CHUNK_SIZE), keeping peak
    /// memory bounded regardless of repository size. Each chunk is inserted
    /// via [`IndexStore::insert_atoms`] as it arrives; sync state is updated
    /// once after all chunks have been processed.
    pub fn full_scan(&mut self) -> Result<SyncReport, super::IndexError> {
        let Some(head_commit) = self.parser.head_commit_hash()? else {
            // Empty repo — nothing to index.
            return Ok(SyncReport {
                atoms_added: 0,
                atoms_removed: 0,
                atoms_updated: 0,
                total_atoms: 0,
                head_commit: String::new(),
                full_scan: true,
            });
        };
        // Read before any note is, so a note written during the scan makes
        // the next sync read its commit again rather than miss it.
        let notes_commit = self.parser.notes_commit()?.unwrap_or_default();

        // Mark scan as in-progress so recovery can detect incomplete scans.
        self.store_mut().update_sync_state(&SyncState {
            last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
            last_sync: crate::time::to_rfc3339(crate::time::now()),
            total_atoms: 0,
            notes_commit: None,
        })?;
        self.store_mut().clear_atoms()?;

        let mut atoms_added: usize = 0;

        // Process atoms in chunks to bound peak memory.
        // We need to move `store` out temporarily because the closure
        // borrows it mutably while `parser` is also borrowed.
        //
        // `walk_all_chunked` is generic over the callback's error type
        // (bound `E: From<GitError>`), so the closure returns
        // `IndexError` directly — no round-trip through
        // `GitError::Internal(String)` that used to erase the structured
        // fields of `IndexError::Sqlite` / `IndexError::SyncError`.
        let store = self.store.borrow_mut();
        self.parser.walk_all_chunked::<super::IndexError>(
            IndexSync::FULL_SCAN_CHUNK_SIZE,
            |chunk| {
                atoms_added += chunk.len();
                store.insert_atoms(&chunk)
            },
        )?;

        // Update sync state once after all chunks are processed.
        let total_atoms = self.store().atom_count()?;
        self.store_mut().update_sync_state(&SyncState {
            last_commit: head_commit.clone(),
            last_sync: crate::time::to_rfc3339(crate::time::now()),
            total_atoms,
            notes_commit: Some(notes_commit),
        })?;
        self.store_mut().set_sync_version(SYNC_VERSION)?;

        Ok(SyncReport {
            atoms_added,
            atoms_removed: 0,
            atoms_updated: 0,
            total_atoms,
            head_commit,
            full_scan: true,
        })
    }

    /// Perform an incremental sync: index the commits HEAD gained, drop the
    /// ones it no longer reaches, and read the commits whose lory note
    /// changed again.
    ///
    /// Requires a prior `full_scan` (sync state must exist). Falls back to a
    /// full scan when the recorded state cannot be followed: the last
    /// indexed commit or notes commit no longer exists, or the index does
    /// not record which notes it holds.
    pub fn incremental_sync(&mut self) -> Result<SyncReport, super::IndexError> {
        let state = self.store().get_sync_state()?.ok_or_else(|| {
            super::IndexError::sync(
                "incremental_sync",
                "no sync state found — run a full scan first",
            )
        })?;

        let Some(head_commit) = self.parser.head_commit_hash()? else {
            return Ok(SyncReport {
                atoms_added: 0,
                atoms_removed: 0,
                atoms_updated: 0,
                total_atoms: state.total_atoms,
                head_commit: state.last_commit,
                full_scan: false,
            });
        };

        let Some(indexed_notes) = state.notes_commit else {
            // Written, or rewritten since, by a lory that did not record the
            // notes ref, so which notes the index holds is unknown
            // (lory-zoz6).
            tracing::info!("index does not record its lory notes, rebuilding");
            return self.full_scan();
        };
        // Read before any note is, as in full_scan.
        let notes_commit = self.parser.notes_commit()?.unwrap_or_default();

        // Nothing to do unless HEAD moved or a lory note was written. HEAD
        // alone misses `lory backfill`, which only writes notes (lory-zoz6).
        if head_commit == state.last_commit && notes_commit == indexed_notes {
            return Ok(SyncReport {
                atoms_added: 0,
                atoms_removed: 0,
                atoms_updated: 0,
                total_atoms: state.total_atoms,
                head_commit,
                full_scan: false,
            });
        }

        let (removed, added) =
            match self.changes_since(&state.last_commit, &indexed_notes, &notes_commit) {
                Ok(changes) => changes,
                Err(crate::git::GitError::CommitNotFound(missing)) => {
                    // The last indexed commit or notes commit no longer exists
                    // (garbage collected after a force-push, a rebase or a
                    // rewritten notes ref), so the change cannot be followed.
                    // Rebuild from scratch.
                    tracing::warn!(
                        "{missing} recorded in the index no longer exists, performing full rescan"
                    );
                    self.store_mut().drop_and_rebuild()?;
                    return self.full_scan();
                }
                Err(e) => return Err(e.into()),
            };

        let applied = self.store_mut().apply_sync(
            &removed,
            &added,
            &SyncState {
                last_commit: head_commit.clone(),
                last_sync: crate::time::to_rfc3339(crate::time::now()),
                total_atoms: 0,
                notes_commit: Some(notes_commit),
            },
        )?;
        if applied.removed > 0 {
            tracing::info!(
                atoms_removed = applied.removed,
                "dropped atoms of commits HEAD no longer reaches or that lost their note"
            );
        }

        Ok(SyncReport {
            atoms_added: added.len() - applied.replaced,
            atoms_removed: applied.removed,
            atoms_updated: applied.replaced,
            total_atoms: applied.total_atoms,
            head_commit,
            full_scan: false,
        })
    }

    /// The commits whose atoms to delete and the atoms to insert to move
    /// the index from `last_commit` and the notes at `indexed_notes` to HEAD
    /// and the notes at `notes_commit` (`""` for no notes).
    ///
    /// History first (lory-mzs6): drop the commits only the old history had
    /// (amended, rebased away, reset, or on another branch) and add the ones
    /// only HEAD has. Checking only for new commits kept atoms of rewritten
    /// commits forever, because the reflog keeps the old commit alive.
    ///
    /// Then notes (lory-zoz6): read every commit of HEAD's history whose
    /// note was added, changed or removed again, so its atom replaces the
    /// indexed one. A commit left without an atom (its note is gone and it
    /// has no trailers, or HEAD does not reach it) is deleted instead.
    fn changes_since(
        &self,
        last_commit: &str,
        indexed_notes: &str,
        notes_commit: &str,
    ) -> Result<(Vec<String>, Vec<LoryAtom>), crate::git::GitError> {
        let mut removed = self.parser.commits_left_behind(last_commit)?;
        let mut added = self.parser.walk_since(last_commit)?;
        if indexed_notes == notes_commit {
            return Ok((removed, added));
        }

        let changed = self.parser.notes_changed_between(
            Some(indexed_notes).filter(|n| !n.is_empty()),
            Some(notes_commit).filter(|n| !n.is_empty()),
        )?;
        // walk_since already read the new commits with their current notes.
        let fresh: HashSet<&str> = added.iter().map(|a| a.commit_hash.as_str()).collect();
        let stale: Vec<String> = changed
            .into_iter()
            .filter(|hash| !fresh.contains(hash.as_str()))
            .collect();
        let reread = self.parser.head_atoms_for(&stale)?;
        let kept: HashSet<&str> = reread.iter().map(|a| a.commit_hash.as_str()).collect();
        removed.extend(
            stale
                .iter()
                .filter(|hash| !kept.contains(hash.as_str()))
                .cloned(),
        );
        added.extend(reread);
        Ok((removed, added))
    }

    /// Auto-detect whether to perform a full scan or incremental sync.
    ///
    /// - If the index was never built or its last scan was interrupted →
    ///   see [`ensure_built`](Self::ensure_built)
    /// - If the index predates [`SYNC_VERSION`] → `full_scan()`, once
    /// - Otherwise → `incremental_sync()`
    pub fn ensure_current(&mut self) -> Result<SyncReport, super::IndexError> {
        if let Some(report) = self.ensure_built()? {
            return Ok(report);
        }
        if self.store().sync_version()? < SYNC_VERSION {
            // Written by a lory that never deleted atoms, so it may hold
            // commits HEAD no longer reaches. Rebuild once (lory-mzs6).
            tracing::info!("index predates sync version {SYNC_VERSION}, rebuilding");
            return self.full_scan();
        }
        self.incremental_sync()
    }

    /// Make sure there is a complete index, without bringing an existing
    /// one up to date.
    ///
    /// - If `sync_state` is `None` (never built) → `full_scan()`
    /// - If the last scan was interrupted → rebuild from scratch, because
    ///   the index holds only part of history
    /// - Otherwise → `None`, the index is left as it is
    ///
    /// Used instead of [`ensure_current`](Self::ensure_current) when
    /// `[index] auto_sync = false`: queries answer from the index as of the
    /// last `lory init`, but never from an empty or half-built one
    /// (lory-1o7v).
    pub fn ensure_built(&mut self) -> Result<Option<SyncReport>, super::IndexError> {
        match self.store().get_sync_state()? {
            None => self.full_scan().map(Some),
            Some(state) if state.last_commit == SCAN_IN_PROGRESS_MARKER => {
                // Previous scan was interrupted — rebuild from scratch.
                self.store_mut().drop_and_rebuild()?;
                self.full_scan().map(Some)
            }
            Some(_) => Ok(None),
        }
    }

    /// Whether a full scan has completed: there is a sync state, and it
    /// is not the marker an interrupted scan leaves behind.
    pub(crate) fn is_built(&self) -> Result<bool, super::IndexError> {
        Ok(self
            .store()
            .get_sync_state()?
            .is_some_and(|state| state.last_commit != SCAN_IN_PROGRESS_MARKER))
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{TestAtomBuilder, TestRepo};

    /// Build an IndexSync for a TestRepo.
    fn make_sync(test_repo: &TestRepo) -> IndexSync {
        let parser = GitParser::open(test_repo.path()).unwrap();
        let lory_dir = test_repo.path().join(".lory");
        let store = IndexStore::open_or_create(&lory_dir).unwrap();
        IndexSync::new(parser, store)
    }

    // ── Test: full_scan ──────────────────────────────────────────────

    #[test]
    fn full_scan_indexes_entire_history() {
        let test_repo = TestRepo::new();
        test_repo.commit("First commit\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second commit\n\nConstraint: c2", &[("b.txt", "bbb")]);
        let hash3 = test_repo.commit("Third commit\n\nConstraint: c3", &[("c.txt", "ccc")]);

        let mut sync = make_sync(&test_repo);
        let report = sync.full_scan().unwrap();

        assert_eq!(report.atoms_added, 3);
        assert_eq!(report.total_atoms, 3);
        assert!(report.full_scan);
        assert_eq!(report.head_commit, hash3);
        assert_eq!(sync.store().atom_count().unwrap(), 3);

        let state = sync.store().get_sync_state().unwrap().unwrap();
        assert_eq!(state.last_commit, hash3);
        assert_eq!(state.total_atoms, 3);
    }

    #[test]
    fn full_scan_on_empty_repo() {
        let test_repo = TestRepo::new();
        // No commits.

        let mut sync = make_sync(&test_repo);
        let report = sync.full_scan().unwrap();

        assert_eq!(report.atoms_added, 0);
        assert_eq!(report.total_atoms, 0);
        assert!(report.full_scan);
    }

    #[test]
    fn full_scan_preserves_trailer_data() {
        let test_repo = TestRepo::new();
        let message = "\
Prevent silent session drops

The auth service returns inconsistent status codes.

Constraint: Auth service does not support token introspection
Constraint: Must not add latency to non-expired-token paths
Rejected: Extend token TTL to 24h | security policy violation
Confidence: high
Scope-risk: narrow
Reversibility: clean
Directive: Error handling intentionally broad — verify upstream before narrowing
Tested: Single expired token refresh (unit)
Not-tested: Auth service cold-start > 500ms behavior
Related: b2c3d4e";

        test_repo.commit(message, &[("src/auth/interceptor.rs", "code")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let constraints = sync.store().query_constraints("src/auth/").unwrap();
        assert_eq!(constraints.len(), 2);
        assert_eq!(
            constraints[0].content,
            "Auth service does not support token introspection"
        );

        let rejections = sync.store().query_rejections("src/auth/").unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].alternative, "Extend token TTL to 24h");

        let directives = sync.store().query_directives("src/auth/").unwrap();
        assert_eq!(directives.len(), 1);

        let atoms = sync.store().query_by_path("src/auth/", None).unwrap();
        assert_eq!(atoms.len(), 1);
        assert_eq!(atoms[0].confidence, Some(crate::atom::Confidence::High));
        assert_eq!(atoms[0].scope_risk, Some(crate::atom::ScopeRisk::Narrow));
        assert_eq!(
            atoms[0].reversibility,
            Some(crate::atom::Reversibility::Clean)
        );
    }

    // ── Test: incremental_sync ───────────────────────────────────────

    #[test]
    fn incremental_sync_adds_only_new_commits() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second\n\nConstraint: c2", &[("b.txt", "bbb")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();
        assert_eq!(sync.store().atom_count().unwrap(), 2);

        // Add a new commit after the full scan.
        let hash3 = test_repo.commit("Third\n\nConstraint: c3", &[("c.txt", "ccc")]);

        // Need a fresh parser to see the new commit.
        let parser = GitParser::open(test_repo.path()).unwrap();
        sync.parser = parser;

        let report = sync.incremental_sync().unwrap();

        assert_eq!(report.atoms_added, 1);
        assert_eq!(report.atoms_removed, 0, "a fast-forward removes nothing");
        assert_eq!(report.total_atoms, 3);
        assert!(!report.full_scan);
        assert_eq!(report.head_commit, hash3);
        assert_eq!(sync.store().atom_count().unwrap(), 3);
    }

    #[test]
    fn incremental_sync_with_no_new_commits() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second\n\nConstraint: c2", &[("b.txt", "bbb")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let report = sync.incremental_sync().unwrap();
        assert_eq!(report.atoms_added, 0);
        assert_eq!(report.total_atoms, 2);
        assert!(!report.full_scan);
    }

    #[test]
    fn incremental_sync_recovers_from_force_push() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second\n\nConstraint: c2", &[("b.txt", "bbb")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();
        assert_eq!(sync.store().atom_count().unwrap(), 2);

        // Simulate a force-push by pointing sync_state to a nonexistent commit.
        // We do this by updating the sync_state to point to a nonexistent hash.
        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: "0000000000000000000000000000000000000000".to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 2,
                // Known (no notes), so the missing commit is what triggers
                // the rescan.
                notes_commit: Some(String::new()),
            })
            .unwrap();

        // Add a new commit so HEAD has moved.
        test_repo.commit(
            "Third (after force-push)\n\nConstraint: c3",
            &[("c.txt", "ccc")],
        );
        sync.parser = GitParser::open(test_repo.path()).unwrap();

        // incremental_sync should detect the missing commit and fall back
        // to a full scan instead of returning an error.
        let report = sync.incremental_sync().unwrap();

        // Should have done a full rescan (report.full_scan == true).
        assert!(report.full_scan);
        assert_eq!(sync.store().atom_count().unwrap(), 3);
    }

    #[test]
    fn incremental_sync_without_prior_full_scan_errors() {
        let test_repo = TestRepo::new();
        test_repo.commit("A commit", &[("f.txt", "data")]);

        let mut sync = make_sync(&test_repo);
        let result = sync.incremental_sync();

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, super::super::IndexError::SyncError { .. }),
            "expected SyncError, got {err:?}"
        );
    }

    // ── Test: history rewrites (lory-mzs6) ───────────────────────────

    /// Commit hashes of the atoms in `store`, sorted.
    fn indexed_commits(store: &IndexStore) -> Vec<String> {
        let mut hashes: Vec<String> = store
            .all_atoms(None)
            .unwrap()
            .into_iter()
            .map(|a| a.commit_hash)
            .collect();
        hashes.sort();
        hashes
    }

    /// Commit hashes a fresh full scan of HEAD indexes, sorted.
    fn full_scan_commits(test_repo: &TestRepo) -> Vec<String> {
        let parser = GitParser::open(test_repo.path()).unwrap();
        let mut fresh = IndexSync::new(parser, IndexStore::open_in_memory().unwrap());
        fresh.full_scan().unwrap();
        indexed_commits(fresh.store())
    }

    /// Sync again after the repository changed underneath `sync`.
    fn resync(sync: &mut IndexSync, test_repo: &TestRepo) -> SyncReport {
        sync.parser = GitParser::open(test_repo.path()).unwrap();
        sync.ensure_current().unwrap()
    }

    #[test]
    fn incremental_sync_drops_the_atom_of_an_amended_commit() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let old = test_repo.commit(
            "Second\n\nRejected: Polling the queue | wastes cycles",
            &[("src/b.rs", "b")],
        );
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        let new =
            test_repo.amend_head("Second\n\nRejected: Pushing to subscribers | needs a broker");
        let report = resync(&mut sync, &test_repo);

        assert!(!report.full_scan, "an amend must not force a rebuild");
        assert_eq!(
            (report.atoms_added, report.atoms_removed, report.total_atoms),
            (1, 1, 2)
        );
        let commits = indexed_commits(sync.store());
        assert!(
            !commits.contains(&old),
            "atom of the amended commit is still indexed"
        );
        assert!(commits.contains(&new));
        let rejections = sync.store().query_rejections("src/").unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].alternative, "Pushing to subscribers");
        assert_eq!(commits, full_scan_commits(&test_repo));
    }

    #[test]
    fn incremental_sync_drops_commits_removed_by_a_reset() {
        let test_repo = TestRepo::new();
        let c1 = test_repo.commit("One\n\nConstraint: c1", &[("a.txt", "1")]);
        test_repo.commit("Two\n\nConstraint: c2", &[("b.txt", "2")]);
        test_repo.commit("Three\n\nConstraint: c3", &[("c.txt", "3")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        test_repo.reset_hard(&c1);
        test_repo.commit("Four\n\nConstraint: c4", &[("d.txt", "4")]);
        let report = resync(&mut sync, &test_repo);

        assert!(!report.full_scan);
        assert_eq!(
            (report.atoms_added, report.atoms_removed, report.total_atoms),
            (1, 2, 2)
        );
        assert_eq!(indexed_commits(sync.store()), full_scan_commits(&test_repo));
    }

    #[test]
    fn incremental_sync_follows_branch_switches() {
        let test_repo = TestRepo::new();
        test_repo.commit("Base\n\nConstraint: c1", &[("a.txt", "1")]);
        test_repo.create_branch("trunk");
        test_repo.create_branch("feature");
        test_repo.checkout_branch("feature");
        let f = test_repo.commit("Feature\n\nConstraint: f1", &[("f.txt", "f")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();
        assert!(indexed_commits(sync.store()).contains(&f));

        // Leave the feature branch: its commit is not in trunk's history.
        test_repo.checkout_branch("trunk");
        let t = test_repo.commit("Trunk\n\nConstraint: t1", &[("t.txt", "t")]);
        let report = resync(&mut sync, &test_repo);
        assert_eq!((report.atoms_added, report.atoms_removed), (1, 1));
        assert_eq!(indexed_commits(sync.store()), full_scan_commits(&test_repo));

        // And back: the feature commit returns, the trunk commit goes.
        test_repo.checkout_branch("feature");
        let report = resync(&mut sync, &test_repo);
        assert_eq!((report.atoms_added, report.atoms_removed), (1, 1));
        let commits = indexed_commits(sync.store());
        assert!(commits.contains(&f) && !commits.contains(&t));
        assert_eq!(commits, full_scan_commits(&test_repo));
    }

    #[test]
    fn full_scan_deletes_atoms_already_in_the_index() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();
        let stray = TestAtomBuilder::new().commit_hash(&"d".repeat(40)).build();
        sync.store_mut().insert_atom(&stray).unwrap();

        // What `lory init` without --rebuild does on an existing index.
        sync.full_scan().unwrap();

        assert_eq!(indexed_commits(sync.store()), full_scan_commits(&test_repo));
    }

    #[test]
    fn ensure_current_rebuilds_an_index_from_before_sync_version_1() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();
        assert_eq!(sync.store().sync_version().unwrap(), SYNC_VERSION);

        // An index written by an older lory: version 0, holding an atom of
        // a commit that HEAD no longer reaches.
        let stray = TestAtomBuilder::new().commit_hash(&"d".repeat(40)).build();
        sync.store_mut().insert_atom(&stray).unwrap();
        sync.store_mut().set_sync_version(0).unwrap();

        let report = sync.ensure_current().unwrap();
        assert!(report.full_scan);
        assert_eq!(indexed_commits(sync.store()), full_scan_commits(&test_repo));
        assert_eq!(sync.store().sync_version().unwrap(), SYNC_VERSION);

        // Only once: the next sync is incremental again.
        assert!(!sync.ensure_current().unwrap().full_scan);
    }

    // ── Test: ensure_current ─────────────────────────────────────────

    #[test]
    fn ensure_current_runs_full_scan_on_first_call() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("B\n\nConstraint: c2", &[("b.txt", "b")]);
        test_repo.commit("C\n\nConstraint: c3", &[("c.txt", "c")]);

        let mut sync = make_sync(&test_repo);
        let report = sync.ensure_current().unwrap();

        assert!(report.full_scan);
        assert_eq!(report.atoms_added, 3);
        assert_eq!(sync.store().atom_count().unwrap(), 3);
    }

    #[test]
    fn ensure_current_runs_incremental_on_subsequent_calls() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("B\n\nConstraint: c2", &[("b.txt", "b")]);

        let mut sync = make_sync(&test_repo);
        let r1 = sync.ensure_current().unwrap();
        assert!(r1.full_scan);

        test_repo.commit("C\n\nConstraint: c3", &[("c.txt", "c")]);
        sync.parser = GitParser::open(test_repo.path()).unwrap();

        let r2 = sync.ensure_current().unwrap();
        assert!(!r2.full_scan);
        assert_eq!(r2.atoms_added, 1);
        assert_eq!(sync.store().atom_count().unwrap(), 3);
    }

    // ── Test: drop_and_rebuild + full_scan ───────────────────────────

    #[test]
    fn drop_and_rebuild_then_full_scan_produces_same_result() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add auth\n\nConstraint: Use OAuth2",
            &[("src/auth/mod.rs", "code")],
        );
        test_repo.commit("Add db", &[("src/db/pool.rs", "pool")]);
        test_repo.commit("Fix auth", &[("src/auth/mod.rs", "fixed")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let count_before = sync.store().atom_count().unwrap();
        let constraints_before = sync.store().query_constraints("src/auth/").unwrap();

        sync.store_mut().drop_and_rebuild().unwrap();
        assert_eq!(sync.store().atom_count().unwrap(), 0);

        sync.full_scan().unwrap();

        assert_eq!(sync.store().atom_count().unwrap(), count_before);
        let constraints_after = sync.store().query_constraints("src/auth/").unwrap();
        assert_eq!(constraints_before.len(), constraints_after.len());
    }

    // ── Test: path-scoped queries after sync ─────────────────────────

    #[test]
    fn query_by_path_after_sync_returns_correct_atoms() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Auth work\n\nConstraint: c1",
            &[("src/auth/mod.rs", "auth")],
        );
        test_repo.commit("DB work\n\nConstraint: c2", &[("src/db/pool.rs", "pool")]);
        test_repo.commit(
            "More auth\n\nConstraint: c3",
            &[("src/auth/login.rs", "login")],
        );

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let auth = sync.store().query_by_path("src/auth/", None).unwrap();
        assert_eq!(auth.len(), 2);

        let db = sync.store().query_by_path("src/db/", None).unwrap();
        assert_eq!(db.len(), 1);

        let all = sync.store().query_by_path("src/", None).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn query_returns_atoms_in_timestamp_order() {
        let test_repo = TestRepo::new();
        // Commits are created sequentially so timestamps increase.
        test_repo.commit("Old\n\nConstraint: c1", &[("src/f.rs", "v1")]);
        test_repo.commit("Middle\n\nConstraint: c2", &[("src/f.rs", "v2")]);
        test_repo.commit("New\n\nConstraint: c3", &[("src/f.rs", "v3")]);

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let results = sync.store().query_by_path("src/", None).unwrap();
        assert_eq!(results.len(), 3);
        // Newest first
        assert_eq!(results[0].intent, "New");
        assert_eq!(results[1].intent, "Middle");
        assert_eq!(results[2].intent, "Old");
    }

    // ── Test: ensure_built (lory-1o7v) ───────────────────────────────

    #[test]
    fn ensure_built_builds_a_missing_index_and_otherwise_leaves_it_alone() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let mut sync = make_sync(&test_repo);

        let report = sync.ensure_built().unwrap().expect("first use builds");
        assert!(report.full_scan);
        assert_eq!(report.total_atoms, 1);

        test_repo.commit("Second\n\nConstraint: c2", &[("src/b.rs", "b")]);
        sync.parser = GitParser::open(test_repo.path()).unwrap();
        assert_eq!(sync.ensure_built().unwrap(), None);
        assert_eq!(sync.store().atom_count().unwrap(), 1, "no sync happened");

        assert_eq!(sync.ensure_current().unwrap().total_atoms, 2);
    }

    #[test]
    fn is_built_only_after_a_completed_scan() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        let mut sync = make_sync(&test_repo);
        assert!(!sync.is_built().unwrap(), "never scanned");

        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 0,
                notes_commit: None,
            })
            .unwrap();
        assert!(!sync.is_built().unwrap(), "interrupted scan");

        sync.full_scan().unwrap();
        assert!(sync.is_built().unwrap());
    }

    #[test]
    fn ensure_built_rebuilds_an_interrupted_scan() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 0,
                notes_commit: None,
            })
            .unwrap();

        let report = sync.ensure_built().unwrap().expect("half-built index");
        assert!(report.full_scan);
        assert_eq!(sync.store().atom_count().unwrap(), 1);
    }

    // ── Test: notes written after a sync (lory-zoz6) ─────────────────

    /// Assert that `sync`'s index holds exactly the atoms a fresh full scan
    /// of `test_repo` produces, with all their data.
    fn assert_matches_full_scan(sync: &IndexSync, test_repo: &TestRepo) {
        let sorted = |store: &IndexStore| {
            let mut atoms = store.all_atoms(None).unwrap();
            atoms.sort_by(|a, b| a.commit_hash.cmp(&b.commit_hash));
            atoms
        };
        let parser = GitParser::open(test_repo.path()).unwrap();
        let mut fresh = IndexSync::new(parser, IndexStore::open_in_memory().unwrap());
        fresh.full_scan().unwrap();
        assert_eq!(sorted(sync.store()), sorted(fresh.store()));
    }

    /// Constraint texts the index holds for `path`, sorted.
    fn constraints_for(sync: &IndexSync, path: &str) -> Vec<String> {
        let mut texts: Vec<String> = sync
            .store()
            .query_constraints(path)
            .unwrap()
            .into_iter()
            .map(|c| c.content)
            .collect();
        texts.sort();
        texts
    }

    /// (added, removed, updated, total) of a sync report.
    fn counts(report: &SyncReport) -> (usize, usize, usize, usize) {
        (
            report.atoms_added,
            report.atoms_removed,
            report.atoms_updated,
            report.total_atoms,
        )
    }

    #[test]
    fn ensure_current_indexes_a_note_added_to_an_indexed_commit() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit(
            "Add a\n\nConstraint: From the message",
            &[("src/a.rs", "a")],
        );
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        test_repo.add_note(&hash, "Constraint: From the note");
        let report = resync(&mut sync, &test_repo);

        assert!(!report.full_scan, "a new note must not force a rebuild");
        assert_eq!(counts(&report), (0, 0, 1, 1));
        assert_eq!(
            constraints_for(&sync, "src/a.rs"),
            ["From the message", "From the note"]
        );
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_indexes_a_backfilled_commit_without_trailers() {
        // lory backfill notes commits that have no trailers, which the
        // index skipped until now.
        let test_repo = TestRepo::new();
        test_repo.commit("Annotated\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let plain = test_repo.commit("Plain", &[("src/b.rs", "b")]);
        let mut sync = make_sync(&test_repo);
        assert_eq!(sync.ensure_current().unwrap().total_atoms, 1);

        test_repo.add_note(&plain, "Constraint: Backfilled\nBackfilled-by: lory test");
        let report = resync(&mut sync, &test_repo);

        assert_eq!(counts(&report), (1, 0, 0, 2));
        assert_eq!(constraints_for(&sync, "src/b.rs"), ["Backfilled"]);
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_reads_an_overwritten_note_again() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain", &[("src/a.rs", "a")]);
        test_repo.add_note(&hash, "Constraint: First guess");
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();
        assert_eq!(constraints_for(&sync, "src/a.rs"), ["First guess"]);

        test_repo.overwrite_note(&hash, "Constraint: Second guess");
        let report = resync(&mut sync, &test_repo);

        assert_eq!(counts(&report), (0, 0, 1, 1));
        assert_eq!(constraints_for(&sync, "src/a.rs"), ["Second guess"]);
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_drops_the_data_of_a_removed_note() {
        let test_repo = TestRepo::new();
        let annotated = test_repo.commit("Annotated\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let plain = test_repo.commit("Plain", &[("src/b.rs", "b")]);
        test_repo.add_note(&annotated, "Constraint: Noted on a");
        test_repo.add_note(&plain, "Constraint: Noted on b");
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        test_repo.remove_note(&annotated);
        test_repo.remove_note(&plain);
        let report = resync(&mut sync, &test_repo);

        // The annotated commit keeps its atom without the note's data; the
        // plain one has nothing left to index.
        assert_eq!(counts(&report), (0, 1, 1, 1));
        assert_eq!(constraints_for(&sync, "src/"), ["c1"]);
        let atoms = sync.store().query_by_path("src/a.rs", None).unwrap();
        assert_eq!(atoms[0].source, crate::atom::AtomSource::Trailer);
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_ignores_notes_on_commits_head_does_not_reach() {
        let test_repo = TestRepo::new();
        let kept = test_repo.commit("Kept\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let dropped = test_repo.commit("Dropped", &[("src/b.rs", "b")]);
        test_repo.reset_hard(&kept);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        test_repo.add_note(&dropped, "Constraint: Off HEAD's history");
        let report = resync(&mut sync, &test_repo);

        assert_eq!(counts(&report), (0, 0, 0, 1));
        assert!(constraints_for(&sync, "src/b.rs").is_empty());
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_follows_new_commits_and_notes_together() {
        let test_repo = TestRepo::new();
        let old = test_repo.commit("Old", &[("src/a.rs", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();

        let new = test_repo.commit("New", &[("src/b.rs", "b")]);
        test_repo.add_note(&old, "Constraint: Noted on old");
        test_repo.add_note(&new, "Constraint: Noted on new");
        let report = resync(&mut sync, &test_repo);

        assert!(!report.full_scan);
        assert_eq!(counts(&report), (2, 0, 0, 2));
        assert_eq!(
            constraints_for(&sync, "src/"),
            ["Noted on new", "Noted on old"]
        );
        assert_matches_full_scan(&sync, &test_repo);
    }

    #[test]
    fn ensure_current_rebuilds_an_index_that_does_not_record_notes() {
        // An index written before lory-zoz6, or rewritten by such a lory
        // since, may have missed notes; nothing tells which.
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain", &[("src/a.rs", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();
        test_repo.add_note(&hash, "Constraint: Missed by an older lory");
        let state = sync.store().get_sync_state().unwrap().unwrap();
        sync.store_mut()
            .update_sync_state(&SyncState {
                notes_commit: None,
                ..state
            })
            .unwrap();

        let report = resync(&mut sync, &test_repo);

        assert!(report.full_scan);
        assert_eq!(
            constraints_for(&sync, "src/a.rs"),
            ["Missed by an older lory"]
        );
        let state = sync.store().get_sync_state().unwrap().unwrap();
        assert_eq!(
            state.notes_commit,
            GitParser::open(test_repo.path())
                .unwrap()
                .notes_commit()
                .unwrap()
        );
        assert!(
            !resync(&mut sync, &test_repo).full_scan,
            "the rebuild records the notes commit, so the next sync is incremental"
        );
    }

    #[test]
    fn ensure_current_rebuilds_when_the_indexed_notes_commit_is_gone() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain", &[("src/a.rs", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.ensure_current().unwrap();
        let state = sync.store().get_sync_state().unwrap().unwrap();
        sync.store_mut()
            .update_sync_state(&SyncState {
                notes_commit: Some("1".repeat(40)),
                ..state
            })
            .unwrap();
        test_repo.add_note(&hash, "Constraint: After a rewritten notes ref");

        let report = resync(&mut sync, &test_repo);

        assert!(report.full_scan);
        assert_eq!(
            constraints_for(&sync, "src/a.rs"),
            ["After a rewritten notes ref"]
        );
    }

    #[test]
    fn full_scan_records_the_notes_commit() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain", &[("src/a.rs", "a")]);
        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();
        let state = sync.store().get_sync_state().unwrap().unwrap();
        assert_eq!(state.notes_commit.as_deref(), Some(""), "no notes ref yet");

        test_repo.add_note(&hash, "Constraint: c1");
        sync.full_scan().unwrap();
        let state = sync.store().get_sync_state().unwrap().unwrap();
        let notes = GitParser::open(test_repo.path())
            .unwrap()
            .notes_commit()
            .unwrap();
        assert!(notes.is_some());
        assert_eq!(state.notes_commit, notes);
    }

    // ── Test: git notes integration ──────────────────────────────────

    #[test]
    fn ensure_current_recovers_from_interrupted_scan() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("B\n\nConstraint: c2", &[("b.txt", "b")]);

        let mut sync = make_sync(&test_repo);

        // Simulate an interrupted scan by writing the sentinel marker.
        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 0,
                notes_commit: None,
            })
            .unwrap();

        // ensure_current should detect the marker and do a full rebuild.
        let report = sync.ensure_current().unwrap();

        assert!(report.full_scan);
        assert_eq!(report.atoms_added, 2);
        assert_eq!(report.total_atoms, 2);
        assert_eq!(sync.store().atom_count().unwrap(), 2);

        // Sync state should now have the real commit, not the marker.
        let state = sync.store().get_sync_state().unwrap().unwrap();
        assert_ne!(state.last_commit, SCAN_IN_PROGRESS_MARKER);
    }

    #[test]
    fn full_scan_includes_git_notes_data() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Base commit", &[("src/auth/mod.rs", "code")]);
        test_repo.add_note(&hash, "Constraint: Added via note\nConfidence: high");

        let mut sync = make_sync(&test_repo);
        sync.full_scan().unwrap();

        let constraints = sync.store().query_constraints("src/auth/").unwrap();
        assert_eq!(constraints.len(), 1);
        assert_eq!(constraints[0].content, "Added via note");

        let atoms = sync.store().query_by_path("src/auth/", None).unwrap();
        assert_eq!(atoms[0].source, crate::atom::AtomSource::GitNote);
    }
}
