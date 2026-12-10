//! Shared test fixtures for `lory-core`.
//!
//! Provides:
//! - [`TestAtomBuilder`]: fluent construction of [`LoryAtom`] values with
//!   sensible defaults.
//! - [`TestRepo`]: temporary git repository with helpers for commits, notes,
//!   merge commits, and file deletions.

use std::path::{Path, PathBuf};

use crate::time::Timestamp;

use crate::atom::{
    AtomSource, Author, Confidence, LoryAtom, Rejection, Relationship, RelationshipKind,
    Reversibility, ScopeRisk,
};

/// Fluent builder for [`LoryAtom`] test instances.
///
/// Every field has a sensible default so tests only need to set the fields they
/// care about.
///
/// ```ignore
/// use crate::test_fixtures::TestAtomBuilder;
/// let atom = TestAtomBuilder::new().intent("Fix auth").build();
/// ```
pub(crate) struct TestAtomBuilder {
    commit_hash: String,
    timestamp: Timestamp,
    author: Author,
    files_changed: Vec<PathBuf>,
    intent: String,
    body: Option<String>,
    constraints: Vec<String>,
    rejected: Vec<Rejection>,
    confidence: Option<Confidence>,
    scope_risk: Option<ScopeRisk>,
    reversibility: Option<Reversibility>,
    directives: Vec<String>,
    tested: Vec<String>,
    not_tested: Vec<String>,
    related: Vec<Relationship>,
    extensions: Vec<(String, String)>,
    source: AtomSource,
}

impl Default for TestAtomBuilder {
    fn default() -> Self {
        Self {
            commit_hash: "abc123def456".to_string(),
            timestamp: crate::time::parse_rfc3339("2024-03-15T10:30:00Z").unwrap(),
            author: Author {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            files_changed: vec![PathBuf::from("src/main.rs")],
            intent: "Test commit".to_string(),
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
}

impl TestAtomBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commit_hash(mut self, hash: &str) -> Self {
        self.commit_hash = hash.to_string();
        self
    }

    pub fn timestamp(mut self, ts: Timestamp) -> Self {
        self.timestamp = ts;
        self
    }

    pub fn days_ago(mut self, days: i64) -> Self {
        self.timestamp = crate::time::now() - crate::time::SignedDuration::from_hours(days * 24);
        self
    }

    pub fn author(mut self, name: &str, email: &str) -> Self {
        self.author = Author {
            name: name.to_string(),
            email: email.to_string(),
        };
        self
    }

    pub fn files(mut self, files: &[&str]) -> Self {
        self.files_changed = files.iter().map(PathBuf::from).collect();
        self
    }

    pub fn intent(mut self, intent: &str) -> Self {
        self.intent = intent.to_string();
        self
    }

    pub fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_string());
        self
    }

    pub fn constraints(mut self, constraints: &[&str]) -> Self {
        self.constraints = constraints.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn rejected(mut self, pairs: &[(&str, &str)]) -> Self {
        self.rejected = pairs
            .iter()
            .map(|(alt, reason)| Rejection {
                alternative: alt.to_string(),
                reason: reason.to_string(),
            })
            .collect();
        self
    }

    pub fn confidence(mut self, c: Confidence) -> Self {
        self.confidence = Some(c);
        self
    }

    pub fn scope_risk(mut self, s: ScopeRisk) -> Self {
        self.scope_risk = Some(s);
        self
    }

    pub fn reversibility(mut self, r: Reversibility) -> Self {
        self.reversibility = Some(r);
        self
    }

    pub fn directives(mut self, directives: &[&str]) -> Self {
        self.directives = directives.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn tested(mut self, tested: &[&str]) -> Self {
        self.tested = tested.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn not_tested(mut self, not_tested: &[&str]) -> Self {
        self.not_tested = not_tested.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn related(mut self, commit_hash: &str, kind: RelationshipKind) -> Self {
        self.related.push(Relationship {
            commit_hash: commit_hash.to_string(),
            kind,
        });
        self
    }

    pub fn extensions(mut self, exts: &[(&str, &str)]) -> Self {
        self.extensions = exts
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self
    }

    #[cfg_attr(not(feature = "backfill"), allow(dead_code))]
    pub fn source(mut self, source: AtomSource) -> Self {
        self.source = source;
        self
    }

    pub fn build(self) -> LoryAtom {
        LoryAtom {
            commit_hash: self.commit_hash,
            timestamp: self.timestamp,
            author: self.author,
            files_changed: self.files_changed,
            intent: self.intent,
            body: self.body,
            constraints: self.constraints,
            rejected: self.rejected,
            confidence: self.confidence,
            scope_risk: self.scope_risk,
            reversibility: self.reversibility,
            directives: self.directives,
            tested: self.tested,
            not_tested: self.not_tested,
            related: self.related,
            extensions: self.extensions,
            source: self.source,
        }
    }
}

/// A temporary git repository for testing.
///
/// Creates a fresh git repo in a tempdir, provides helpers to add commits
/// with specific messages and file changes, git notes, merge commits, and
/// file deletions. Automatically cleaned up on drop.
pub(crate) struct TestRepo {
    _dir: tempfile::TempDir,
    pub repo: git2::Repository,
}

impl TestRepo {
    /// Create a new empty git repository in a temporary directory.
    pub fn new() -> Self {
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

    /// Return the path to the repository's working directory.
    pub fn path(&self) -> &Path {
        self.repo.workdir().expect("not a bare repo")
    }

    /// Return the `.lory` subdirectory path (for backfill/index state).
    ///
    /// Only the backfill engine tests consume this today, so under the
    /// default (no-backfill) feature set it is reachable from cfg-gated
    /// code only. The allow keeps clippy quiet when compiling without
    /// `--features backfill`.
    #[cfg_attr(not(feature = "backfill"), allow(dead_code))]
    pub fn lory_dir(&self) -> PathBuf {
        self.path().join(".lory")
    }

    /// Write a file to the working directory (without staging).
    pub fn write_file(&self, rel_path: &str, contents: &str) {
        let full_path = self.path().join(rel_path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).expect("failed to create dirs");
        }
        std::fs::write(&full_path, contents).expect("failed to write file");
    }

    /// Add a commit with the given message and file changes.
    ///
    /// Each entry in `files` is a `(relative_path, contents)` pair.
    /// Returns the new commit's OID as a hex string.
    pub fn commit(&self, message: &str, files: &[(&str, &str)]) -> String {
        let mut index = self.repo.index().expect("failed to get index");

        for (path, contents) in files {
            self.write_file(path, contents);
            index
                .add_path(Path::new(path))
                .expect("failed to add to index");
        }

        index.write().expect("failed to write index");
        let tree_oid = index.write_tree().expect("failed to write tree");
        let tree = self.repo.find_tree(tree_oid).expect("failed to find tree");

        let sig = self.repo.signature().expect("failed to get signature");
        let parent_commit = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit<'_>> = parent_commit.as_ref().map_or(vec![], |c| vec![c]);

        let oid = self
            .repo
            .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
            .expect("failed to create commit");

        oid.to_string()
    }

    /// Add a commit that also stages file deletions.
    ///
    /// `files` are written and staged as usual. `deletions` are removed
    /// from the index (and disk, if present).
    pub fn commit_with_deletions(
        &self,
        message: &str,
        files: &[(&str, &str)],
        deletions: &[&str],
    ) -> String {
        let mut index = self.repo.index().expect("failed to get index");

        for (path, contents) in files {
            self.write_file(path, contents);
            index
                .add_path(Path::new(path))
                .expect("failed to add to index");
        }

        for path in deletions {
            let full_path = self.path().join(path);
            if full_path.exists() {
                std::fs::remove_file(&full_path).expect("failed to delete file");
            }
            index
                .remove_path(Path::new(path))
                .expect("failed to remove from index");
        }

        index.write().expect("failed to write index");
        let tree_oid = index.write_tree().expect("failed to write tree");
        let tree = self.repo.find_tree(tree_oid).expect("failed to find tree");

        let sig = self.repo.signature().expect("failed to get signature");
        let parent_commit = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit<'_>> = parent_commit.as_ref().map_or(vec![], |c| vec![c]);

        let oid = self
            .repo
            .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
            .expect("failed to create commit");

        oid.to_string()
    }

    /// Add a git note to `refs/notes/lory` for the given commit hash.
    pub fn add_note(&self, commit_hash: &str, note_body: &str) {
        let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
        let sig = self.repo.signature().expect("failed to get signature");
        self.repo
            .note(
                &sig,
                &sig,
                Some(crate::git::LORY_NOTES_REF),
                oid,
                note_body,
                false,
            )
            .expect("failed to create note");
    }

    /// Like [`Self::add_note`] but force-overwrites an existing note on
    /// the same commit, simulating a re-backfill scenario. Needed
    /// because `add_note` with `force: false` panics on a duplicate —
    /// tests that exercise the re-backfill pipeline had no way to stage
    /// the "note already exists" precondition without using this
    /// explicit overwrite helper (lory-kcyq).
    #[cfg(test)]
    pub fn overwrite_note(&self, commit_hash: &str, note_body: &str) {
        let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
        let sig = self.repo.signature().expect("failed to get signature");
        self.repo
            .note(
                &sig,
                &sig,
                Some(crate::git::LORY_NOTES_REF),
                oid,
                note_body,
                true, // force
            )
            .expect("failed to overwrite note");
    }

    /// Delete the note `refs/notes/lory` holds for the given commit hash.
    pub fn remove_note(&self, commit_hash: &str) {
        let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
        let sig = self.repo.signature().expect("failed to get signature");
        self.repo
            .note_delete(oid, Some(crate::git::LORY_NOTES_REF), &sig, &sig)
            .expect("failed to delete note");
    }

    /// Write content to a file and stage it in the index (without committing).
    ///
    /// Useful for testing `diff_staged()` and similar pre-commit operations.
    pub fn stage_file(&self, path: &str, content: &str) {
        self.write_file(path, content);
        let mut index = self.repo.index().expect("failed to open index");
        index
            .add_path(std::path::Path::new(path))
            .expect("failed to stage file");
        index.write().expect("failed to write index");
    }

    /// Replace HEAD with a commit that has the same parents and tree but a
    /// new message, like `git commit --amend`. The old commit stays in the
    /// object database, as it does after a real amend.
    pub fn amend_head(&self, message: &str) -> String {
        let head = self
            .repo
            .head()
            .expect("no HEAD")
            .peel_to_commit()
            .expect("HEAD not a commit");
        head.amend(Some("HEAD"), None, None, None, Some(message), None)
            .expect("failed to amend HEAD")
            .to_string()
    }

    /// Move the current branch and working tree to `commit_hash`, like
    /// `git reset --hard`.
    pub fn reset_hard(&self, commit_hash: &str) {
        let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
        let obj = self.repo.find_object(oid, None).expect("commit not found");
        self.repo
            .reset(&obj, git2::ResetType::Hard, None)
            .expect("failed to reset");
    }

    /// Create a new branch pointing at HEAD.
    pub fn create_branch(&self, name: &str) {
        let head = self.repo.head().expect("failed to get HEAD");
        let commit = head.peel_to_commit().expect("failed to peel to commit");
        self.repo
            .branch(name, &commit, false)
            .expect("failed to create branch");
    }

    /// Check out an existing branch by name.
    pub fn checkout_branch(&self, name: &str) {
        let obj = self
            .repo
            .revparse_single(&format!("refs/heads/{name}"))
            .expect("failed to find branch");
        self.repo
            .checkout_tree(&obj, None)
            .expect("failed to checkout tree");
        self.repo
            .set_head(&format!("refs/heads/{name}"))
            .expect("failed to set HEAD");
    }

    /// Create a merge commit combining the current HEAD with another branch tip.
    ///
    /// Returns the merge commit's OID as a hex string.
    pub fn merge_commit(&self, message: &str, other_hash: &str) -> String {
        let head_commit = self
            .repo
            .head()
            .expect("no HEAD")
            .peel_to_commit()
            .expect("HEAD not a commit");
        let other_oid = git2::Oid::from_str(other_hash).expect("invalid hash");
        let other_commit = self.repo.find_commit(other_oid).expect("commit not found");

        let sig = self.repo.signature().expect("failed to get signature");
        let tree = head_commit.tree().expect("failed to get tree");

        let oid = self
            .repo
            .commit(
                Some("HEAD"),
                &sig,
                &sig,
                message,
                &tree,
                &[&head_commit, &other_commit],
            )
            .expect("failed to create merge commit");

        oid.to_string()
    }

    /// Write an untracked file to the working tree — never staged, never committed.
    ///
    /// Use for tests that need "working tree has untracked files" as a state,
    /// e.g. preflight edge cases or diff_staged filtering checks (lory-vuxn).
    pub fn add_untracked_file(&self, rel_path: &str, contents: &str) {
        self.write_file(rel_path, contents);
        // Explicitly do NOT stage — the point of the helper is that the
        // file does not appear in the index.
    }

    /// Detach HEAD at the given commit hash.
    ///
    /// Sets `HEAD` to the raw OID rather than a branch ref, putting the
    /// repo in the same "detached HEAD" state `git checkout <sha>` creates.
    /// Use for preflight edge case tests that must exercise the no-current-
    /// branch path (lory-vuxn, blocks lory-w1b2).
    pub fn detach_head(&self, commit_hash: &str) {
        let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
        self.repo
            .set_head_detached(oid)
            .expect("failed to detach HEAD");
    }

    /// Put the working tree into a conflicted merge state.
    ///
    /// Creates two divergent commits on two branches (each modifying the
    /// same `rel_path` with conflicting content) then attempts to merge
    /// `other` into the current branch. The index is left with conflict
    /// entries; the caller is responsible for resolving or asserting.
    /// Returns the conflicted branch name. (lory-vuxn, blocks lory-c38u)
    pub fn with_conflict(&self, rel_path: &str) -> String {
        // Ensure there is at least one commit so branches have a base.
        if self.repo.head().is_err() {
            self.commit("base", &[("__base__.txt", "base")]);
        }
        // Record the current branch so we can return to it after building
        // the conflicting side.
        let base_branch = self
            .repo
            .head()
            .ok()
            .and_then(|h| h.shorthand().ok().map(str::to_string))
            .unwrap_or_else(|| "main".to_string());

        // Side A: modify rel_path on the current branch.
        self.commit(
            &format!("side A: {rel_path}"),
            &[(rel_path, "conflicting content from side A\n")],
        );

        // Side B: create a branch from the base (one commit back) and
        // modify the same file with different content.
        let a_head = self
            .repo
            .head()
            .expect("no HEAD")
            .peel_to_commit()
            .expect("not a commit");
        let b_parent = a_head
            .parent(0)
            .expect("need at least 2 commits for conflict");
        self.repo
            .branch("conflict-side-b", &b_parent, false)
            .expect("failed to create branch");
        self.checkout_branch("conflict-side-b");
        self.commit(
            &format!("side B: {rel_path}"),
            &[(rel_path, "conflicting content from side B\n")],
        );
        let b_hash = self
            .repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id()
            .to_string();

        // Return to the base branch and merge B — producing a conflict.
        self.checkout_branch(&base_branch);
        let b_oid = git2::Oid::from_str(&b_hash).unwrap();
        let annotated = self
            .repo
            .find_annotated_commit(b_oid)
            .expect("failed to find annotated commit");
        self.repo
            .merge(&[&annotated], None, None)
            .expect("merge failed to start");
        // The index is now conflicted — caller can inspect state via
        // self.repo.index()?.has_conflicts() etc.
        base_branch
    }

    /// Create a commit directly, returning the OID (for low-level test setup).
    pub fn seed_commit(&self, message: &str, files: &[(&str, &str)]) -> git2::Oid {
        let mut index = self.repo.index().expect("failed to get index");
        for (path, contents) in files {
            self.write_file(path, contents);
            index
                .add_path(Path::new(path))
                .expect("failed to add to index");
        }
        index.write().expect("failed to write index");
        let tree_oid = index.write_tree().expect("failed to write tree");
        let tree = self.repo.find_tree(tree_oid).expect("failed to find tree");
        let sig = self.repo.signature().expect("failed to get signature");
        let parent = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit<'_>> = parent.as_ref().map_or(vec![], |c| vec![c]);
        self.repo
            .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
            .expect("failed to create commit")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_file_stages_without_committing() {
        let repo = TestRepo::new();
        repo.commit("initial", &[("init.txt", "init")]);
        repo.stage_file("staged.txt", "staged content");
        // The file should be staged but not committed
        let statuses = repo.repo.statuses(None).unwrap();
        let staged_entry = statuses
            .iter()
            .find(|s| s.path().ok() == Some("staged.txt"));
        assert!(staged_entry.is_some(), "staged.txt should appear in status");
    }

    #[test]
    fn create_and_checkout_branch() {
        let repo = TestRepo::new();
        repo.commit("initial", &[("init.txt", "init")]);
        repo.create_branch("feature");
        repo.checkout_branch("feature");
        let head = repo.repo.head().unwrap();
        assert!(head.shorthand().ok() == Some("feature"));
    }

    #[test]
    fn add_untracked_file_is_not_staged() {
        let repo = TestRepo::new();
        repo.commit("initial", &[("init.txt", "init")]);
        repo.add_untracked_file("untracked.txt", "hello");
        let statuses = repo.repo.statuses(None).unwrap();
        let entry = statuses
            .iter()
            .find(|s| s.path().ok() == Some("untracked.txt"))
            .expect("untracked file should appear in status");
        assert!(
            entry.status().is_wt_new(),
            "file should be marked as worktree-new (untracked)"
        );
    }

    #[test]
    fn detach_head_puts_repo_in_detached_state() {
        let repo = TestRepo::new();
        let h1 = repo.commit("c1", &[("a.txt", "1")]);
        repo.commit("c2", &[("b.txt", "2")]);
        repo.detach_head(&h1);
        assert!(
            repo.repo.head_detached().expect("head_detached failed"),
            "HEAD should be detached after detach_head()",
        );
    }

    #[test]
    fn with_conflict_leaves_index_with_conflicts() {
        let repo = TestRepo::new();
        repo.commit("base", &[("src/main.rs", "fn main() {}\n")]);
        repo.with_conflict("src/main.rs");
        let index = repo.repo.index().unwrap();
        assert!(
            index.has_conflicts(),
            "index should be in a conflicted state after with_conflict"
        );
    }
}
