//! Incremental index synchronization.
//!
//! [`IndexSync`] orchestrates populating and updating the SQLite index
//! by reading atoms from [`GitParser`] and
//! writing them through [`IndexStore`].
//!
//! See spec Section 5.2 (Index Lifecycle).

use super::store::{IndexStore, SyncState};
use crate::git::parser::GitParser;

/// Sentinel value written to `sync_state.last_commit` before a full scan begins.
/// If the process crashes mid-scan, recovery can detect this marker and rebuild.
const SCAN_IN_PROGRESS_MARKER: &str = "SCAN_IN_PROGRESS";

/// Report returned after a sync operation completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Number of new atoms added during this sync.
    pub atoms_added: usize,
    /// Total atoms in the index after this sync.
    pub total_atoms: usize,
    /// Hash of the latest indexed commit (HEAD at sync time).
    pub head_commit: String,
    /// Whether this was a full scan or incremental sync.
    pub full_scan: bool,
}

/// Orchestrates index synchronization between git history and SQLite.
pub struct IndexSync {
    parser: GitParser,
    store: IndexStore,
}

impl IndexSync {
    /// Create a new `IndexSync` from a parser and store.
    #[must_use]
    pub fn new(parser: GitParser, store: IndexStore) -> Self {
        Self { parser, store }
    }

    /// Consume self and return the inner `IndexStore`.
    ///
    /// Useful when the caller needs continued access to the store after sync.
    #[must_use]
    pub fn into_store(self) -> IndexStore {
        self.store
    }

    /// Borrow the inner `IndexStore`.
    #[must_use]
    pub fn store(&self) -> &IndexStore {
        &self.store
    }

    /// Mutably borrow the inner `IndexStore`.
    pub fn store_mut(&mut self) -> &mut IndexStore {
        &mut self.store
    }

    /// Default chunk size used by [`full_scan`](Self::full_scan) when
    /// processing atoms in batches to bound peak memory.
    const FULL_SCAN_CHUNK_SIZE: usize = 500;

    /// Perform a full scan of the entire git history.
    ///
    /// Uses [`GitParser::walk_all_chunked`] to process atoms in batches of
    /// [`FULL_SCAN_CHUNK_SIZE`](Self::FULL_SCAN_CHUNK_SIZE), keeping peak
    /// memory bounded regardless of repository size. Each chunk is inserted
    /// via [`IndexStore::insert_atoms`] as it arrives; sync state is updated
    /// once after all chunks have been processed.
    pub fn full_scan(&mut self) -> Result<SyncReport, super::IndexError> {
        let Some(head_commit) = self.parser.head_commit_hash()? else {
            // Empty repo — nothing to index.
            return Ok(SyncReport {
                atoms_added: 0,
                total_atoms: 0,
                head_commit: String::new(),
                full_scan: true,
            });
        };

        // Mark scan as in-progress so recovery can detect incomplete scans.
        self.store.update_sync_state(&SyncState {
            last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
            last_sync: chrono::Utc::now().to_rfc3339(),
            total_atoms: 0,
        })?;

        let mut atoms_added: usize = 0;

        // Process atoms in chunks to bound peak memory.
        // We need to move `store` out temporarily because the closure
        // borrows it mutably while `parser` is also borrowed.
        let store = &mut self.store;
        self.parser
            .walk_all_chunked(Self::FULL_SCAN_CHUNK_SIZE, |chunk| {
                atoms_added += chunk.len();
                store
                    .insert_atoms(&chunk)
                    .map_err(|e| crate::git::GitError::Internal(e.to_string()))
            })?;

        // Update sync state once after all chunks are processed.
        let total_atoms = self.store.atom_count()?;
        self.store.update_sync_state(&SyncState {
            last_commit: head_commit.clone(),
            last_sync: chrono::Utc::now().to_rfc3339(),
            total_atoms,
        })?;

        Ok(SyncReport {
            atoms_added,
            total_atoms,
            head_commit,
            full_scan: true,
        })
    }

    /// Perform an incremental sync, indexing only commits newer than
    /// the last indexed commit.
    ///
    /// Requires a prior `full_scan` (sync state must exist).
    pub fn incremental_sync(&mut self) -> Result<SyncReport, super::IndexError> {
        let state = self.store.get_sync_state()?.ok_or_else(|| {
            super::IndexError::SyncError("no sync state found — run a full scan first".to_string())
        })?;

        let Some(head_commit) = self.parser.head_commit_hash()? else {
            return Ok(SyncReport {
                atoms_added: 0,
                total_atoms: state.total_atoms,
                head_commit: state.last_commit,
                full_scan: false,
            });
        };

        // If HEAD hasn't moved, nothing to do.
        if head_commit == state.last_commit {
            return Ok(SyncReport {
                atoms_added: 0,
                total_atoms: state.total_atoms,
                head_commit,
                full_scan: false,
            });
        }

        let atoms = match self.parser.walk_since(&state.last_commit) {
            Ok(a) => a,
            Err(crate::git::GitError::CommitNotFound(_)) => {
                // The last indexed commit no longer exists — likely a force-push
                // or rebase. Fall back to a full rebuild.
                tracing::warn!(
                    "last indexed commit {} no longer exists, performing full rescan",
                    state.last_commit
                );
                self.store.drop_and_rebuild()?;
                return self.full_scan();
            }
            Err(e) => return Err(e.into()),
        };
        let atoms_added = atoms.len();

        let existing = self.store.atom_count()?;
        let total_estimate = existing + atoms_added;

        self.store.insert_atoms_and_update_sync(
            &atoms,
            &SyncState {
                last_commit: head_commit.clone(),
                last_sync: chrono::Utc::now().to_rfc3339(),
                total_atoms: total_estimate,
            },
        )?;

        let total_atoms = self.store.atom_count()?;
        if total_atoms != total_estimate {
            self.store.update_sync_state(&SyncState {
                last_commit: head_commit.clone(),
                last_sync: chrono::Utc::now().to_rfc3339(),
                total_atoms,
            })?;
        }

        Ok(SyncReport {
            atoms_added,
            total_atoms,
            head_commit,
            full_scan: false,
        })
    }

    /// Auto-detect whether to perform a full scan or incremental sync.
    ///
    /// - If `sync_state` is `None` → `full_scan()`
    /// - If `sync_state` exists → `incremental_sync()`
    pub fn ensure_current(&mut self) -> Result<SyncReport, super::IndexError> {
        match self.store.get_sync_state()? {
            None => self.full_scan(),
            Some(state) if state.last_commit == SCAN_IN_PROGRESS_MARKER => {
                // Previous scan was interrupted — rebuild from scratch.
                self.store.drop_and_rebuild()?;
                self.full_scan()
            }
            Some(_) => self.incremental_sync(),
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // ── Test Fixture ─────────────────────────────────────────────────

    /// A temporary git repository for testing (mirrors git::parser::tests::TestRepo).
    struct TestRepo {
        _dir: tempfile::TempDir,
        repo: git2::Repository,
    }

    impl TestRepo {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("failed to create tempdir");
            let repo = git2::Repository::init(dir.path()).expect("failed to init repo");

            let mut config = repo.config().expect("failed to get config");
            config
                .set_str("user.name", "Test Author")
                .expect("failed to set user.name");
            config
                .set_str("user.email", "test@example.com")
                .expect("failed to set user.email");

            Self { _dir: dir, repo }
        }

        fn path(&self) -> &Path {
            self.repo.workdir().expect("not a bare repo")
        }

        fn commit(&self, message: &str, files: &[(&str, &str)]) -> String {
            let mut index = self.repo.index().expect("failed to get index");

            for (path, contents) in files {
                let full_path = self.path().join(path);
                if let Some(parent) = full_path.parent() {
                    std::fs::create_dir_all(parent).expect("failed to create dirs");
                }
                std::fs::write(&full_path, contents).expect("failed to write file");
                index
                    .add_path(Path::new(path))
                    .expect("failed to add to index");
            }

            index.write().expect("failed to write index");
            let tree_oid = index.write_tree().expect("failed to write tree");
            let tree = self.repo.find_tree(tree_oid).expect("failed to find tree");

            let sig = self.repo.signature().expect("failed to get signature");
            let parent_commit = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
            let parents: Vec<&git2::Commit<'_>> =
                parent_commit.as_ref().map_or(vec![], |c| vec![c]);

            let oid = self
                .repo
                .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
                .expect("failed to create commit");

            oid.to_string()
        }

        fn add_note(&self, commit_hash: &str, note_body: &str) {
            let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
            let sig = self.repo.signature().expect("failed to get signature");
            self.repo
                .note(&sig, &sig, Some("refs/notes/lory"), oid, note_body, false)
                .expect("failed to create note");
        }

        /// Build an IndexSync for this repo.
        fn make_sync(&self) -> IndexSync {
            let parser = GitParser::open(self.path()).unwrap();
            let lory_dir = self.path().join(".lory");
            let store = IndexStore::open_or_create(&lory_dir).unwrap();
            IndexSync::new(parser, store)
        }
    }

    // ── Test: full_scan ──────────────────────────────────────────────

    #[test]
    fn full_scan_indexes_entire_history() {
        let test_repo = TestRepo::new();
        test_repo.commit("First commit\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second commit\n\nConstraint: c2", &[("b.txt", "bbb")]);
        let hash3 = test_repo.commit("Third commit\n\nConstraint: c3", &[("c.txt", "ccc")]);

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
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

        let atoms = sync.store().query_by_path("src/auth/").unwrap();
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

        let mut sync = test_repo.make_sync();
        sync.full_scan().unwrap();
        assert_eq!(sync.store().atom_count().unwrap(), 2);

        // Add a new commit after the full scan.
        let hash3 = test_repo.commit("Third\n\nConstraint: c3", &[("c.txt", "ccc")]);

        // Need a fresh parser to see the new commit.
        let parser = GitParser::open(test_repo.path()).unwrap();
        sync.parser = parser;

        let report = sync.incremental_sync().unwrap();

        assert_eq!(report.atoms_added, 1);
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

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
        sync.full_scan().unwrap();
        assert_eq!(sync.store().atom_count().unwrap(), 2);

        // Simulate a force-push by pointing sync_state to a nonexistent commit.
        // We do this by updating the sync_state to point to a nonexistent hash.
        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: "0000000000000000000000000000000000000000".to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 2,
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

        let mut sync = test_repo.make_sync();
        let result = sync.incremental_sync();

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, super::super::IndexError::SyncError(_)),
            "expected SyncError, got {err:?}"
        );
    }

    // ── Test: ensure_current ─────────────────────────────────────────

    #[test]
    fn ensure_current_runs_full_scan_on_first_call() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("B\n\nConstraint: c2", &[("b.txt", "b")]);
        test_repo.commit("C\n\nConstraint: c3", &[("c.txt", "c")]);

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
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

        let mut sync = test_repo.make_sync();
        sync.full_scan().unwrap();

        let auth = sync.store().query_by_path("src/auth/").unwrap();
        assert_eq!(auth.len(), 2);

        let db = sync.store().query_by_path("src/db/").unwrap();
        assert_eq!(db.len(), 1);

        let all = sync.store().query_by_path("src/").unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn query_returns_atoms_in_timestamp_order() {
        let test_repo = TestRepo::new();
        // Commits are created sequentially so timestamps increase.
        test_repo.commit("Old\n\nConstraint: c1", &[("src/f.rs", "v1")]);
        test_repo.commit("Middle\n\nConstraint: c2", &[("src/f.rs", "v2")]);
        test_repo.commit("New\n\nConstraint: c3", &[("src/f.rs", "v3")]);

        let mut sync = test_repo.make_sync();
        sync.full_scan().unwrap();

        let results = sync.store().query_by_path("src/").unwrap();
        assert_eq!(results.len(), 3);
        // Newest first
        assert_eq!(results[0].intent, "New");
        assert_eq!(results[1].intent, "Middle");
        assert_eq!(results[2].intent, "Old");
    }

    // ── Test: git notes integration ──────────────────────────────────

    #[test]
    fn ensure_current_recovers_from_interrupted_scan() {
        let test_repo = TestRepo::new();
        test_repo.commit("A\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("B\n\nConstraint: c2", &[("b.txt", "b")]);

        let mut sync = test_repo.make_sync();

        // Simulate an interrupted scan by writing the sentinel marker.
        sync.store_mut()
            .update_sync_state(&SyncState {
                last_commit: SCAN_IN_PROGRESS_MARKER.to_string(),
                last_sync: "2024-01-01T00:00:00Z".to_string(),
                total_atoms: 0,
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

        let mut sync = test_repo.make_sync();
        sync.full_scan().unwrap();

        let constraints = sync.store().query_constraints("src/auth/").unwrap();
        assert_eq!(constraints.len(), 1);
        assert_eq!(constraints[0].content, "Added via note");

        let atoms = sync.store().query_by_path("src/auth/").unwrap();
        assert_eq!(atoms[0].source, crate::atom::AtomSource::GitNote);
    }
}
