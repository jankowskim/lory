//! Git parser — reads commits, trailers, and notes from a git repository.
//!
//! Extracts [`LoryAtom`] data from commit messages and git notes.
//! See spec Section 4 (Layer A) for trailer format details.
//!
//! # Architecture
//!
//! [`GitParser`] wraps a `git2::Repository` and provides high-level methods
//! for walking commit history and extracting structured decision records.
//! It delegates trailer parsing to [`crate::trailer::message_to_atom`] and
//! uses `git2`'s revwalk API for commit traversal.
//!
//! # Edge cases
//!
//! - **Merge commits**: `files_changed` is computed by diffing against the
//!   first parent only (consistent with `git log --first-parent`).
//! - **Initial commits**: Diffed against the empty tree.
//! - **Shallow clones**: Revwalk stops at the shallow boundary; no error
//!   is raised, but fewer atoms may be returned.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use git2::{Oid, Sort};
use tracing::warn;

use crate::atom::{AtomSource, Author, LoryAtom};
use crate::trailer;

/// High-level interface for extracting [`LoryAtom`] records from a git
/// repository's commit history and notes.
///
/// # Usage
///
/// ```no_run
/// use std::path::Path;
/// use lory_core::git::parser::GitParser;
///
/// let parser = GitParser::open(Path::new(".")).unwrap();
///
/// // Walk all commits
/// let atoms = parser.walk_all().unwrap();
///
/// // Walk commits touching a specific path
/// let auth_atoms = parser.walk_path(Path::new("src/auth")).unwrap();
///
/// // Incremental: walk commits since a known hash
/// let new_atoms = parser.walk_since("abc1234").unwrap();
///
/// // Read a git note for a specific commit
/// let note = parser.read_note("abc1234def5678").unwrap();
/// ```
pub struct GitParser {
    repo: git2::Repository,
}

/// Convert a `git2::Error` from a commit-lookup call (`revparse_single`,
/// `find_commit`, `peel_to_commit`) into a `GitError` that preserves the
/// source.
///
/// Only genuine `NotFound` errors collapse to `CommitNotFound(hash)`; every
/// other failure mode — corrupt object store, permission denied on
/// `.git/objects`, shallow-clone boundary, non-commit object — keeps its
/// full `git2::Error` via `GitError::Git2`. Previously every category was
/// mis-reported as "commit not found" and the underlying cause was thrown
/// away, making operator diagnosis much harder (lory-woti). The template
/// for this pattern lived only in `read_note` (`ErrorCode::NotFound` →
/// `Ok(None)`); this helper generalises it for every other call site.
///
/// `Oid::from_str` calls are intentionally NOT routed through this helper
/// because they only fail on invalid hex — `CommitNotFound` is semantically
/// correct there and there is no git2 source to preserve anyway.
fn map_commit_lookup_err(e: git2::Error, hash: &str) -> super::GitError {
    match e.code() {
        git2::ErrorCode::NotFound => super::GitError::CommitNotFound(hash.to_string()),
        _ => super::GitError::Git2(e),
    }
}

impl GitParser {
    /// Open a git repository at the given path.
    ///
    /// Uses `git2::Repository::discover` to walk up from `path` and find
    /// the repository root, matching the behavior of `git` itself. Works
    /// with both regular and bare repositories.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError::RepoNotFound`] if no git repository is
    /// found at or above `path`.
    pub fn open(path: &Path) -> Result<Self, super::GitError> {
        let repo = git2::Repository::discover(path).map_err(|e| match e.code() {
            git2::ErrorCode::NotFound => super::GitError::RepoNotFound(path.display().to_string()),
            _ => super::GitError::Git2(e),
        })?;
        Ok(Self { repo })
    }

    /// Borrow the underlying `git2::Repository`.
    ///
    /// This is intentionally `pub(crate)` so internal modules (e.g. stale
    /// detection) can access the repo without forcing external consumers to
    /// depend on `git2` directly.
    pub(crate) fn repo(&self) -> &git2::Repository {
        &self.repo
    }

    /// Return the working directory (repository root) as a canonicalized path.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError::NotAWorkTree`] if the repository is bare.
    pub fn workdir(&self) -> Result<PathBuf, super::GitError> {
        self.repo
            .workdir()
            .ok_or(super::GitError::NotAWorkTree)
            .and_then(|p| p.canonicalize().map_err(super::GitError::Io))
    }

    /// Return the commit hash of HEAD, or `None` if the repo is empty.
    ///
    /// Used by [`IndexSync`](crate::index::sync::IndexSync) to record the
    /// latest indexed commit in `sync_state`.
    pub fn head_commit_hash(&self) -> Result<Option<String>, super::GitError> {
        match self.repo.head() {
            Ok(head) => {
                let oid = head.peel_to_commit().map_err(super::GitError::Git2)?.id();
                Ok(Some(oid.to_string()))
            }
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(None),
            Err(e) => Err(super::GitError::Git2(e)),
        }
    }

    /// Walk all commits reachable from HEAD and parse each into a [`LoryAtom`].
    ///
    /// Commits are yielded in reverse chronological order (newest first).
    /// For each commit, the full message is parsed for Lory trailers via
    /// [`crate::trailer::message_to_atom`], and `files_changed` is extracted
    /// from the diff against the first parent (or the empty tree for the
    /// initial commit).
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError`] if the repository has no HEAD (empty repo)
    /// or if a git2 operation fails during traversal.
    pub fn walk_all(&self) -> Result<Vec<LoryAtom>, super::GitError> {
        self.walk_revwalk(None, None, None, false)
    }

    /// Walk all annotated commits in chunks, calling `on_chunk` for each batch.
    ///
    /// This is the memory-bounded alternative to [`walk_all`](Self::walk_all).
    /// Instead of collecting every atom into a single `Vec`, it yields atoms
    /// in batches of at most `chunk_size`, allowing the caller to persist each
    /// batch before the next one is produced.
    ///
    /// # Errors
    ///
    /// The callback's error type `E` is free so that callers whose chunk
    /// handler produces e.g. `IndexError` can surface it without coercing
    /// it through a `GitError::Internal(String)` hop (lory-7c6.21). The
    /// bound `E: From<GitError>` means this function's internal git2
    /// failures reach the caller as the same `E`, so the chain stays
    /// intact either way.
    pub fn walk_all_chunked<E>(
        &self,
        chunk_size: usize,
        mut on_chunk: impl FnMut(Vec<LoryAtom>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<super::GitError>,
    {
        self.walk_revwalk_chunked(None, None, None, false, chunk_size, &mut on_chunk)
    }

    /// Walk up to `max_commits` commits reachable from HEAD.
    ///
    /// Identical to [`walk_all`](Self::walk_all) but stops the revwalk after
    /// collecting `max_commits` atoms, avoiding the cost of diffing every
    /// commit in a large repository when only a small batch is needed.
    pub fn walk_limited(&self, max_commits: usize) -> Result<Vec<LoryAtom>, super::GitError> {
        self.walk_revwalk(None, None, Some(max_commits), true)
    }

    /// Walk commits that touch files under a specific path.
    ///
    /// Equivalent to `git log -- <path>`: for each commit in the revwalk,
    /// only yields atoms where the diff against the first parent includes
    /// changes under `path`.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError`] if the revwalk or diff operations fail.
    pub fn walk_path(&self, path: &Path) -> Result<Vec<LoryAtom>, super::GitError> {
        self.walk_revwalk(None, Some(path), None, false)
    }

    /// Walk commits reachable from HEAD that are newer than `since_hash`.
    ///
    /// Used for incremental indexing (spec Section 5.2). The commit
    /// identified by `since_hash` is excluded from the results.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError::CommitNotFound`] if `since_hash` cannot
    /// be resolved, or other git2 errors on traversal failure.
    pub fn walk_since(&self, since_hash: &str) -> Result<Vec<LoryAtom>, super::GitError> {
        // Parse as a hex OID rather than using revparse_single, which would
        // also resolve refs like "main" or "HEAD~3". We only accept commit hashes.
        let oid = git2::Oid::from_str(since_hash)
            .map_err(|_| super::GitError::CommitNotFound(since_hash.to_string()))?;
        // Verify it resolves to an actual commit in this repo.
        self.repo
            .find_commit(oid)
            .map_err(|e| map_commit_lookup_err(e, since_hash))?;
        self.walk_revwalk(Some(oid), None, None, false)
    }

    /// Hashes of the commits reachable from `since_hash` but not from HEAD.
    ///
    /// After an amend, rebase, reset or branch switch, these are the commits
    /// an index synced at `since_hash` holds that HEAD's history no longer
    /// contains (lory-mzs6). Empty when `since_hash` is an ancestor of HEAD.
    /// The old commits usually still exist after such a rewrite, because the
    /// reflog keeps them, so [`walk_since`](Self::walk_since) alone does not
    /// notice that history changed.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError::CommitNotFound`] if `since_hash` is not a
    /// commit in this repository, for example after garbage collection.
    pub(crate) fn commits_left_behind(
        &self,
        since_hash: &str,
    ) -> Result<Vec<String>, super::GitError> {
        let oid = git2::Oid::from_str(since_hash)
            .map_err(|_| super::GitError::CommitNotFound(since_hash.to_string()))?;
        self.repo
            .find_commit(oid)
            .map_err(|e| map_commit_lookup_err(e, since_hash))?;

        let mut revwalk = self.repo.revwalk()?;
        revwalk.push(oid)?;
        if let Some(head) = self.head_commit_hash()? {
            revwalk.hide(git2::Oid::from_str(&head)?)?;
        }
        revwalk
            .map(|oid| oid.map(|o| o.to_string()).map_err(super::GitError::from))
            .collect()
    }

    /// Hash of the commit `refs/notes/lory` points to, or `None` while no
    /// lory note exists.
    ///
    /// Every note write moves this ref to a new notes commit. An index that
    /// records the hash can therefore tell that notes changed even though
    /// HEAD did not move, which is what `lory backfill` does (lory-zoz6).
    pub(crate) fn notes_commit(&self) -> Result<Option<String>, super::GitError> {
        match self.repo.refname_to_id(super::LORY_NOTES_REF) {
            Ok(oid) => Ok(Some(oid.to_string())),
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Hashes of the commits whose lory note was added, changed or removed
    /// between two notes commits, sorted.
    ///
    /// `None` on either side means no notes. Notes are compared per
    /// annotated commit, not per path: when git moves a note into a fan-out
    /// directory (`ab/cdef…` instead of `abcdef…`, done once a notes tree
    /// grows large), the note itself has not changed.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError::CommitNotFound`] if either notes commit
    /// does not exist, for example because the notes ref was force-updated
    /// and the old notes commit garbage collected.
    pub(crate) fn notes_changed_between(
        &self,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<Vec<String>, super::GitError> {
        let old_tree = old.map(|hash| self.notes_tree(hash)).transpose()?;
        let new_tree = new.map(|hash| self.notes_tree(hash)).transpose()?;
        let diff = self
            .repo
            .diff_tree_to_tree(old_tree.as_ref(), new_tree.as_ref(), None)?;

        // Annotated commit -> note blob on each side, for the entries the
        // diff touches. A zero id marks the side a file is missing from.
        let mut before: HashMap<Oid, Oid> = HashMap::new();
        let mut after: HashMap<Oid, Oid> = HashMap::new();
        for delta in diff.deltas() {
            for (file, side) in [
                (delta.old_file(), &mut before),
                (delta.new_file(), &mut after),
            ] {
                if !file.id().is_zero()
                    && let Some(target) = file.path().and_then(note_target)
                {
                    side.insert(target, file.id());
                }
            }
        }

        let mut changed: Vec<String> = before
            .keys()
            .chain(after.keys())
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|target| before.get(target) != after.get(target))
            .map(Oid::to_string)
            .collect();
        changed.sort();
        Ok(changed)
    }

    /// Tree of the notes commit `hash`.
    fn notes_tree(&self, hash: &str) -> Result<git2::Tree<'_>, super::GitError> {
        let oid =
            Oid::from_str(hash).map_err(|_| super::GitError::CommitNotFound(hash.to_string()))?;
        let commit = self
            .repo
            .find_commit(oid)
            .map_err(|e| map_commit_lookup_err(e, hash))?;
        Ok(commit.tree()?)
    }

    /// The atoms a full scan of HEAD indexes for `commits`, read with their
    /// current notes.
    ///
    /// Leaves out the commits HEAD does not reach and, like
    /// [`walk_all`](Self::walk_all), those with neither trailers nor a lory
    /// note. Used to read the commits whose note changed since the last
    /// sync again (lory-zoz6). Walks HEAD's history until every commit is
    /// found, so a commit off HEAD's history costs a walk to the root.
    pub(crate) fn head_atoms_for(
        &self,
        commits: &[String],
    ) -> Result<Vec<LoryAtom>, super::GitError> {
        let mut wanted: HashSet<Oid> = commits
            .iter()
            .filter_map(|hash| Oid::from_str(hash).ok())
            .collect();
        let head = match self.head_commit_hash()? {
            Some(head) if !wanted.is_empty() => Oid::from_str(&head)?,
            _ => return Ok(Vec::new()),
        };

        let noted = self.noted_oids();
        let mut revwalk = self.repo.revwalk()?;
        revwalk.push(head)?;
        let mut atoms = Vec::new();
        for oid in revwalk {
            let oid = oid?;
            if !wanted.remove(&oid) {
                continue;
            }
            let commit = self.repo.find_commit(oid)?;
            if let Some(atom) = self.commit_atom(&commit, noted.contains(&oid), false, None)? {
                atoms.push(atom);
            }
            if wanted.is_empty() {
                break;
            }
        }
        Ok(atoms)
    }

    /// Walk commits in a range specified as `"A..B"` (commits reachable from B
    /// but not from A).
    ///
    /// Both A and B are resolved via `revparse_single`, so they can be commit
    /// hashes, branch names, tags, or expressions like `HEAD~10`.
    ///
    /// Includes unannotated commits (for backfill use).
    pub fn walk_range(
        &self,
        range: &str,
        max_atoms: Option<usize>,
    ) -> Result<Vec<LoryAtom>, super::GitError> {
        let parts: Vec<&str> = range.splitn(2, "..").collect();
        if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
            return Err(super::GitError::CommitNotFound(format!(
                "invalid range '{range}' (expected A..B)"
            )));
        }

        // Validate both halves to prevent revparse injection
        for part in &parts {
            if !Self::validate_git_ref(part) {
                return Err(super::GitError::InvalidRef(format!(
                    "invalid ref '{part}' in range"
                )));
            }
        }

        let from_oid = self
            .repo
            .revparse_single(parts[0])
            .map_err(|e| map_commit_lookup_err(e, parts[0]))?
            .peel_to_commit()
            .map_err(|e| map_commit_lookup_err(e, parts[0]))?
            .id();

        let to_obj = self
            .repo
            .revparse_single(parts[1])
            .map_err(|e| map_commit_lookup_err(e, parts[1]))?;
        let to_oid = to_obj
            .peel_to_commit()
            .map_err(|e| map_commit_lookup_err(e, parts[1]))?
            .id();

        self.walk_revwalk_range(from_oid, to_oid, max_atoms)
    }

    /// Read the git note from `refs/notes/lory` for a specific commit.
    ///
    /// Returns `Ok(None)` if no note exists for the given commit.
    /// The note content is the raw string body (which may contain trailer
    /// lines to be parsed separately).
    ///
    /// See spec Section 4.3 rule 6: notes are treated as if appended to
    /// the commit message, with `source = AtomSource::GitNote`.
    ///
    /// # Errors
    ///
    /// Returns [`super::GitError`] if `commit_hash` cannot be resolved
    /// or if reading the note fails for reasons other than "not found".
    pub fn read_note(&self, commit_hash: &str) -> Result<Option<String>, super::GitError> {
        let oid = git2::Oid::from_str(commit_hash)
            .map_err(|_| super::GitError::CommitNotFound(commit_hash.to_string()))?;

        match self.repo.find_note(Some(super::LORY_NOTES_REF), oid) {
            Ok(note) => Ok(note.message().ok().map(String::from)),
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(super::GitError::Git2(e)),
        }
    }

    /// Return the raw patch text for a commit (diff against first parent).
    ///
    /// For initial commits, diffs against the empty tree. For merge commits,
    /// diffs against the first parent (consistent with `git log --first-parent`).
    ///
    /// Used by the backfill engine to send diff context to the LLM.
    pub fn diff_text_for_commit(&self, commit_hash: &str) -> Result<String, super::GitError> {
        let oid = git2::Oid::from_str(commit_hash)
            .map_err(|_| super::GitError::CommitNotFound(commit_hash.to_string()))?;
        let commit = self
            .repo
            .find_commit(oid)
            .map_err(|e| map_commit_lookup_err(e, commit_hash))?;

        let commit_tree = commit.tree()?;
        let parent_tree = if commit.parent_count() > 0 {
            Some(commit.parent(0)?.tree()?)
        } else {
            None
        };

        let diff = self
            .repo
            .diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), None)?;

        let mut patch = String::new();
        diff.print(git2::DiffFormat::Patch, |_delta, _hunk, line| {
            match line.origin() {
                '+' | '-' | ' ' => patch.push(line.origin()),
                _ => {}
            }
            // Intentionally skip non-UTF8 diff content (binary files);
            // LLM analysis only needs text diffs.
            if let Ok(content) = std::str::from_utf8(line.content()) {
                patch.push_str(content);
            }
            true
        })?;

        Ok(patch)
    }

    // ── Diff methods for review ──────────────────────────────────────

    /// Validate a git ref string to prevent injection of dangerous revparse syntax.
    ///
    /// Allows simple refs (alphanumeric, `/`, `-`, `_`, `.`, `~`, `^`),
    /// including short hex hashes and branch names. Full 40-char hex commit
    /// hashes are fast-pathed. Rejects `@{` (reflog/upstream traversal),
    /// `:/` (commit search), empty strings, and special characters.
    #[must_use]
    pub(crate) fn validate_git_ref(s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        // Allow full hex hashes
        if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
            return true;
        }
        // Allow simple refs: alphanumeric, /, -, _, ., ~, ^
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-_.~^".contains(c))
            && !s.contains("@{")
            && !s.contains(":/")
            && !s.contains("..")
    }

    /// Compute the diff between two refs and return the added lines per file.
    ///
    /// Both `base` and `head` are ref strings accepted by `git revparse`
    /// (branch names, commit hashes, `HEAD`, `HEAD~3`, etc.).
    pub fn diff_between(
        &self,
        base: &str,
        head: &str,
    ) -> Result<super::DiffContent, super::GitError> {
        if !Self::validate_git_ref(base) {
            return Err(super::GitError::InvalidRef(base.to_string()));
        }
        if !Self::validate_git_ref(head) {
            return Err(super::GitError::InvalidRef(head.to_string()));
        }
        let base_commit = self
            .repo
            .revparse_single(base)
            .map_err(|e| map_commit_lookup_err(e, base))?
            .peel_to_commit()
            .map_err(|e| map_commit_lookup_err(e, base))?;
        let base_tree = base_commit.tree()?;
        let head_commit = self
            .repo
            .revparse_single(head)
            .map_err(|e| map_commit_lookup_err(e, head))?
            .peel_to_commit()
            .map_err(|e| map_commit_lookup_err(e, head))?;
        let head_tree = head_commit.tree()?;
        let diff = self
            .repo
            .diff_tree_to_tree(Some(&base_tree), Some(&head_tree), None)?;
        let mut content = Self::parse_diff_added_lines(&diff)?;

        let mut revwalk = self.repo.revwalk()?;
        revwalk.push(head_commit.id())?;
        revwalk.hide(base_commit.id())?;
        content.commits = revwalk
            .map(|oid| oid.map(|o| o.to_string()))
            .collect::<Result<_, _>>()?;
        Ok(content)
    }

    /// Compute the diff of staged changes (index vs HEAD).
    ///
    /// Returns added lines per file for everything currently in the git index
    /// but not yet committed.
    pub fn diff_staged(&self) -> Result<super::DiffContent, super::GitError> {
        let head_ref = self.repo.head()?;
        let head_tree = head_ref
            .peel_to_commit()
            .map_err(super::GitError::Git2)?
            .tree()?;
        let index = self.repo.index()?;
        let diff = self
            .repo
            .diff_tree_to_index(Some(&head_tree), Some(&index), None)?;
        Self::parse_diff_added_lines(&diff)
    }

    /// Resolve diff for review: either staged changes or diff against a base ref.
    ///
    /// Returns `(diff, base_label, head_label)`. If `base` is `None`,
    /// auto-detects the merge base. If `staged` is true, diffs staged changes.
    pub fn resolve_review_diff(
        &self,
        base: Option<&str>,
        staged: bool,
    ) -> Result<(super::DiffContent, String, String), super::GitError> {
        if staged {
            let dc = self.diff_staged()?;
            return Ok((dc, "HEAD".to_string(), "staged".to_string()));
        }
        let resolved_base = match base {
            Some(b) => {
                if !Self::validate_git_ref(b) {
                    return Err(super::GitError::InvalidRef(b.to_string()));
                }
                b.to_string()
            }
            None => self.auto_merge_base()?,
        };
        let dc = self.diff_between(&resolved_base, "HEAD")?;
        Ok((dc, resolved_base, "HEAD".to_string()))
    }

    /// Auto-detect the merge base between HEAD and the default branch.
    ///
    /// Tries local `main`, `master`, then remote `origin/main`, `origin/master`.
    /// Returns the merge-base commit hash as a hex string.
    pub fn auto_merge_base(&self) -> Result<String, super::GitError> {
        let head_oid = self
            .repo
            .head()?
            .peel_to_commit()
            .map_err(super::GitError::Git2)?
            .id();

        for name in ["main", "master"] {
            // Try local branch first.
            if let Ok(branch) = self.repo.find_branch(name, git2::BranchType::Local)
                && let Ok(commit) = branch.get().peel_to_commit()
                && let Ok(base) = self.repo.merge_base(head_oid, commit.id())
            {
                return Ok(base.to_string());
            }
            // Try remote tracking branch.
            let remote_ref = format!("refs/remotes/origin/{name}");
            if let Ok(reference) = self.repo.find_reference(&remote_ref)
                && let Ok(commit) = reference.peel_to_commit()
                && let Ok(base) = self.repo.merge_base(head_oid, commit.id())
            {
                return Ok(base.to_string());
            }
        }

        Err(super::GitError::CommitNotFound(
            "could not auto-detect merge base (no main or master branch found)".to_string(),
        ))
    }

    /// Parse a `git2::Diff` into a [`DiffContent`](super::DiffContent) containing
    /// only the added lines per file.
    fn parse_diff_added_lines(
        diff: &git2::Diff<'_>,
    ) -> Result<super::DiffContent, super::GitError> {
        /// Maximum number of added lines to collect per file to prevent
        /// unbounded memory growth on large diffs (see beads issue lory-b6l).
        const MAX_DIFF_LINES_PER_FILE: usize = 500;

        let mut file_diffs: std::collections::HashMap<String, (String, usize)> =
            std::collections::HashMap::new();
        diff.print(git2::DiffFormat::Patch, |delta, _hunk, line| {
            if line.origin() == '+'
                && let Some(path) = delta.new_file().path()
            {
                let path_str = path.to_string_lossy().to_string();
                let entry = file_diffs
                    .entry(path_str)
                    .or_insert_with(|| (String::new(), 0));
                if entry.1 < MAX_DIFF_LINES_PER_FILE {
                    // Intentionally fall back to "" for non-UTF8 binary diff lines.
                    let content = std::str::from_utf8(line.content()).unwrap_or("");
                    entry.0.push_str(content);
                    entry.1 += 1;
                }
            }
            true
        })?;
        Ok(super::DiffContent {
            file_diffs: file_diffs.into_iter().map(|(k, (v, _))| (k, v)).collect(),
            commits: std::collections::HashSet::new(),
        })
    }

    // ── Internal helpers ───────────────────────────────────────────────

    /// Core revwalk implementation shared by `walk_all`, `walk_limited`,
    /// `walk_path`, and `walk_since`.
    ///
    /// When `max_atoms` is `Some(n)`, the walk stops after collecting `n`
    /// atoms, avoiding unnecessary diff computation on large histories.
    /// Collect all atoms matching the given criteria into a `Vec`.
    ///
    /// Delegates to [`walk_revwalk_chunked`] and reassembles the chunks.
    fn walk_revwalk(
        &self,
        hide_oid: Option<Oid>,
        filter_path: Option<&Path>,
        max_atoms: Option<usize>,
        include_unannotated: bool,
    ) -> Result<Vec<LoryAtom>, super::GitError> {
        let mut all = Vec::new();
        self.walk_revwalk_chunked::<super::GitError>(
            hide_oid,
            filter_path,
            max_atoms,
            include_unannotated,
            // Reuse the index sync's memory-peak knob so the two stay
            // in lockstep (lory-ojhx).
            crate::index::sync::IndexSync::FULL_SCAN_CHUNK_SIZE,
            &mut |chunk| {
                all.extend(chunk);
                Ok(())
            },
        )?;
        Ok(all)
    }

    /// Chunked variant of [`walk_revwalk`] that yields atoms in batches.
    ///
    /// Instead of collecting all atoms into a single `Vec`, this method
    /// accumulates up to `chunk_size` atoms and then calls `on_chunk` with
    /// each batch. This bounds peak memory to O(chunk_size) atoms.
    ///
    /// The callback error type `E` is generic over any error that `GitError`
    /// can be converted into, so callers that need to surface their own
    /// domain errors (e.g. `IndexError` during a full-scan sync) do not
    /// have to round-trip through `GitError::Internal(String)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn walk_revwalk_chunked<E>(
        &self,
        hide_oid: Option<Oid>,
        filter_path: Option<&Path>,
        max_atoms: Option<usize>,
        include_unannotated: bool,
        chunk_size: usize,
        on_chunk: &mut impl FnMut(Vec<LoryAtom>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<super::GitError>,
    {
        // Local shorthand: lift a `git2::Error` into `E` via `GitError`.
        // The bound `E: From<GitError>` plus the existing
        // `GitError: From<git2::Error>` (`#[from]`) chain gives us the
        // full conversion in one hop per call site.
        fn g2e<E: From<super::GitError>>(e: git2::Error) -> E {
            super::GitError::from(e).into()
        }

        // Handle empty repos (no HEAD).
        let head = match self.repo.head() {
            Ok(h) => h,
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(()),
            Err(e) => return Err(g2e(e)),
        };

        let mut revwalk = self.repo.revwalk().map_err(g2e::<E>)?;
        revwalk
            .set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
            .map_err(g2e::<E>)?;
        revwalk
            .push(
                head.target()
                    .ok_or_else(|| super::GitError::CommitNotFound("HEAD".to_string()))?,
            )
            .map_err(g2e::<E>)?;

        if let Some(oid) = hide_oid {
            revwalk.hide(oid).map_err(g2e::<E>)?;
        }

        let noted_oids = self.noted_oids();

        let mut chunk = Vec::with_capacity(chunk_size);
        let mut total_emitted: usize = 0;

        for oid_result in revwalk {
            let oid = oid_result.map_err(g2e::<E>)?;
            let commit = self.repo.find_commit(oid).map_err(g2e::<E>)?;

            let Some(atom) = self.commit_atom(
                &commit,
                noted_oids.contains(&oid),
                include_unannotated,
                filter_path,
            )?
            else {
                continue;
            };

            chunk.push(atom);
            total_emitted += 1;

            if chunk.len() >= chunk_size {
                on_chunk(std::mem::replace(
                    &mut chunk,
                    Vec::with_capacity(chunk_size),
                ))?;
            }

            if let Some(max) = max_atoms
                && total_emitted >= max
            {
                break;
            }
        }

        // Flush any remaining atoms.
        if !chunk.is_empty() {
            on_chunk(chunk)?;
        }

        Ok(())
    }

    /// The atom a walk emits for `commit`, with its lory note applied, or
    /// `None` when the walk skips the commit: it has neither trailers nor a
    /// note (unless `include_unannotated`), or it touches nothing under
    /// `filter_path`.
    ///
    /// Shared by the walks and [`head_atoms_for`](Self::head_atoms_for), so
    /// an atom read again after its note changed equals the one a full scan
    /// produces (lory-zoz6).
    fn commit_atom(
        &self,
        commit: &git2::Commit<'_>,
        has_note: bool,
        include_unannotated: bool,
        filter_path: Option<&Path>,
    ) -> Result<Option<LoryAtom>, super::GitError> {
        let message = commit.message().unwrap_or("");
        if !include_unannotated && !has_note && crate::trailer::parse_trailers(message).is_empty() {
            return Ok(None);
        }

        let files = self.files_changed(commit)?;
        if let Some(path) = filter_path
            && !files_touch_path(&files, path)
        {
            return Ok(None);
        }

        let mut atom = Self::commit_to_atom(commit, files);
        let note_body = if has_note {
            self.read_note_by_oid(commit.id())?
        } else {
            None
        };
        if let Some(note_body) = note_body {
            let note_trailers = crate::trailer::parse_trailers(&note_body);
            if !note_trailers.is_empty() {
                crate::trailer::apply_trailers(&mut atom, &note_trailers);
                atom.source = AtomSource::GitNote;
            }
        }
        Ok(Some(atom))
    }

    /// The commits that carry a note in `refs/notes/lory`, read once per
    /// walk so each commit is an O(1) lookup (lory-rt35). Unreadable notes
    /// are skipped.
    fn noted_oids(&self) -> HashSet<Oid> {
        if self.repo.find_reference(super::LORY_NOTES_REF).is_err() {
            return HashSet::new();
        }
        self.repo
            .notes(Some(super::LORY_NOTES_REF))
            .map(|iter| {
                iter.filter_map(|r| match r {
                    Ok(v) => Some(v),
                    Err(e) => {
                        tracing::debug!("skipping unreadable git note: {e}");
                        None
                    }
                })
                .map(|(_note, target)| target)
                .collect()
            })
            .unwrap_or_else(|e| {
                warn!("failed to iterate git notes: {e}");
                HashSet::new()
            })
    }

    /// Convert a `git2::Commit` into a [`LoryAtom`].
    fn commit_to_atom(commit: &git2::Commit<'_>, files: Vec<PathBuf>) -> LoryAtom {
        // Intentionally fall back to "" for non-UTF8 messages/author fields;
        // git2 returns None only for invalid UTF-8, which is rare.
        let message = commit.message().unwrap_or("");
        let hash = commit.id().to_string();
        let timestamp = git_time_to_timestamp(&commit.time());
        let author = Author {
            name: commit.author().name().unwrap_or("").to_string(),
            email: commit.author().email().unwrap_or("").to_string(),
        };

        trailer::message_to_atom(
            message,
            &hash,
            timestamp,
            author,
            files,
            AtomSource::Trailer,
        )
    }

    /// Extract the list of changed files by diffing a commit against its first parent.
    /// For initial commits (no parents), diffs against the empty tree.
    fn files_changed(&self, commit: &git2::Commit<'_>) -> Result<Vec<PathBuf>, super::GitError> {
        let commit_tree = commit.tree()?;

        let parent_tree = if commit.parent_count() > 0 {
            Some(commit.parent(0)?.tree()?)
        } else {
            None
        };

        let diff = self
            .repo
            .diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), None)?;

        let mut files = Vec::new();
        // Track seen paths for O(1) dedup in the rename/copy branch,
        // avoiding O(N^2) Vec::contains lookups (lory-rs6i).
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for delta in diff.deltas() {
            let new_path = delta.new_file().path();
            let old_path = delta.old_file().path();

            match delta.status() {
                // Renames/copies: include BOTH old and new paths so that
                // walk_path and the query engine can match either location.
                git2::Delta::Renamed | git2::Delta::Copied => {
                    if let Some(p) = old_path {
                        let pb = PathBuf::from(p);
                        if seen.insert(pb.clone()) {
                            files.push(pb);
                        }
                    }
                    if let Some(p) = new_path {
                        let new = PathBuf::from(p);
                        if seen.insert(new.clone()) {
                            files.push(new);
                        }
                    }
                }
                // Deletions: use old_file path (new_file has zero OID).
                git2::Delta::Deleted => {
                    if let Some(p) = old_path {
                        files.push(PathBuf::from(p));
                    }
                }
                // Added, Modified, Typechange, etc.: use new_file path.
                _ => {
                    if let Some(p) = new_path {
                        files.push(PathBuf::from(p));
                    }
                }
            }
        }

        Ok(files)
    }

    /// Range-based revwalk: commits reachable from `to_oid` but not from
    /// `from_oid` (equivalent to `git log from..to`).
    fn walk_revwalk_range(
        &self,
        from_oid: Oid,
        to_oid: Oid,
        max_atoms: Option<usize>,
    ) -> Result<Vec<LoryAtom>, super::GitError> {
        let mut revwalk = self.repo.revwalk()?;
        revwalk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        revwalk.push(to_oid)?;
        revwalk.hide(from_oid)?;

        let noted_oids = self.noted_oids();

        let mut atoms = Vec::new();
        for oid_result in revwalk {
            if let Some(max) = max_atoms
                && atoms.len() >= max
            {
                break;
            }

            let oid = oid_result?;
            let commit = self.repo.find_commit(oid)?;
            let files = self.files_changed(&commit)?;
            let mut atom = Self::commit_to_atom(&commit, files);

            // Merge git notes if present.
            let note_body = if noted_oids.contains(&oid) {
                self.read_note_by_oid(oid)?
            } else {
                None
            };
            if let Some(ref body) = note_body {
                let note_trailers = crate::trailer::parse_trailers(body);
                if !note_trailers.is_empty() {
                    crate::trailer::apply_trailers(&mut atom, &note_trailers);
                    atom.source = crate::atom::AtomSource::GitNote;
                }
            }

            atoms.push(atom);
        }

        Ok(atoms)
    }

    /// Read note by OID directly (avoids re-parsing the hash string).
    fn read_note_by_oid(&self, oid: Oid) -> Result<Option<String>, super::GitError> {
        match self.repo.find_note(Some(super::LORY_NOTES_REF), oid) {
            Ok(note) => Ok(note.message().ok().map(String::from)),
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(super::GitError::Git2(e)),
        }
    }
}

/// The object a path in a notes tree annotates: its hex digits with the
/// fan-out slashes removed, so `ab/cdef…` and `abcdef…` name the same
/// commit. `None` for anything that is not a full object id.
fn note_target(path: &Path) -> Option<Oid> {
    let hex: String = path.to_str()?.chars().filter(|&c| c != '/').collect();
    let oid = Oid::from_str(&hex).ok()?;
    // from_str also accepts a short prefix and pads it with zeros.
    (oid.to_string() == hex).then_some(oid)
}

/// Check whether any file in `files` falls under `dir_path`.
///
/// Uses proper path-component boundary checking: `src/auth/mod.rs` matches
/// `src/auth`, but `src/authorize.rs` does NOT match `src/auth`.
fn files_touch_path(files: &[PathBuf], dir_path: &Path) -> bool {
    files.iter().any(|f| f.starts_with(dir_path))
}

/// Convert a [`git2::Time`] to a UTC [`Timestamp`](crate::time::Timestamp).
///
/// Git's offset is ignored: the instant is what matters, and lory renders
/// every timestamp in UTC.
fn git_time_to_timestamp(time: &git2::Time) -> crate::time::Timestamp {
    crate::time::Timestamp::from_second(time.seconds()).unwrap_or_else(|_| {
        tracing::warn!("out-of-range git timestamp {}; using epoch", time.seconds());
        crate::time::Timestamp::UNIX_EPOCH
    })
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_fixtures::TestRepo;

    // ── Test: Open and Walk ────────────────────────────────────────────

    #[test]
    fn open_valid_repo() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial commit", &[("README.md", "# Hello")]);

        let parser = GitParser::open(test_repo.path()).expect("should open repo");
        // Parser wraps a valid repository — no panic, no error.
        drop(parser);
    }

    #[test]
    fn open_nonexistent_path_returns_error() {
        let result = GitParser::open(Path::new("/nonexistent/path/to/repo"));
        assert!(result.is_err(), "should fail for nonexistent path");
    }

    #[test]
    fn walk_all_returns_commits_in_reverse_chronological_order() {
        let test_repo = TestRepo::new();
        let hash1 = test_repo.commit("First commit\n\nConstraint: c1", &[("a.txt", "aaa")]);
        let hash2 = test_repo.commit("Second commit\n\nConstraint: c2", &[("b.txt", "bbb")]);
        let hash3 = test_repo.commit("Third commit\n\nConstraint: c3", &[("c.txt", "ccc")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        assert_eq!(atoms.len(), 3);
        // Newest first
        assert_eq!(atoms[0].commit_hash, hash3);
        assert_eq!(atoms[1].commit_hash, hash2);
        assert_eq!(atoms[2].commit_hash, hash1);
    }

    // ── Test: Parse Commit with Lory Trailers ──────────────────────────

    #[test]
    fn parse_commit_with_lory_trailers_into_atom() {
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

        let hash = test_repo.commit(message, &[("src/auth/interceptor.rs", "code")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();
        assert_eq!(atoms.len(), 1);

        let atom = &atoms[0];
        assert_eq!(atom.commit_hash, hash);
        assert_eq!(atom.intent, "Prevent silent session drops");
        assert_eq!(
            atom.body.as_deref(),
            Some("The auth service returns inconsistent status codes.")
        );
        assert_eq!(atom.constraints.len(), 2);
        assert_eq!(
            atom.constraints[0],
            "Auth service does not support token introspection"
        );
        assert_eq!(atom.rejected.len(), 1);
        assert_eq!(atom.rejected[0].alternative, "Extend token TTL to 24h");
        assert_eq!(atom.rejected[0].reason, "security policy violation");
        assert_eq!(atom.confidence, Some(crate::atom::Confidence::High));
        assert_eq!(atom.scope_risk, Some(crate::atom::ScopeRisk::Narrow));
        assert_eq!(atom.reversibility, Some(crate::atom::Reversibility::Clean));
        assert_eq!(atom.directives.len(), 1);
        assert_eq!(atom.tested.len(), 1);
        assert_eq!(atom.not_tested.len(), 1);
        assert_eq!(atom.related.len(), 1);
        assert_eq!(atom.related[0].commit_hash, "b2c3d4e");
        assert_eq!(
            atom.related[0].kind,
            crate::atom::RelationshipKind::RelatesTo
        );
        assert_eq!(atom.source, crate::atom::AtomSource::Trailer);
    }

    // ── Test: Parse Commit without Trailers ────────────────────────────

    #[test]
    fn parse_commit_without_trailers_produces_minimal_atom() {
        let test_repo = TestRepo::new();
        test_repo.commit("Fix typo in README", &[("README.md", "# Fixed heading")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();
        // Commits without lory trailers are now skipped (no expensive diff).
        assert_eq!(atoms.len(), 0);
    }

    // ── Test: Extract files_changed from Diff ──────────────────────────

    #[test]
    fn files_changed_extracted_from_commit_diff() {
        let test_repo = TestRepo::new();
        let _hash = test_repo.commit(
            "Add auth module\n\nConstraint: test",
            &[
                ("src/auth/mod.rs", "pub mod interceptor;"),
                ("src/auth/interceptor.rs", "// interceptor"),
                ("tests/auth_test.rs", "// test"),
            ],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        let mut files: Vec<String> = atoms[0]
            .files_changed
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        files.sort();

        assert_eq!(
            files,
            vec![
                "src/auth/interceptor.rs",
                "src/auth/mod.rs",
                "tests/auth_test.rs",
            ]
        );
    }

    #[test]
    fn files_changed_for_initial_commit_includes_all_added_files() {
        // The initial commit has no parent — diff against the empty tree.
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Initial commit\n\nConstraint: test",
            &[("README.md", "# Hello"), ("Cargo.toml", "[package]")],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();
        assert_eq!(atoms.len(), 1);

        let mut files: Vec<String> = atoms[0]
            .files_changed
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        files.sort();
        assert_eq!(files, vec!["Cargo.toml", "README.md"]);
    }

    #[test]
    fn files_changed_detects_modification_and_deletion() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add files\n\nConstraint: test",
            &[("a.txt", "original"), ("b.txt", "to delete")],
        );

        // Modify a.txt and stage deletion of b.txt
        test_repo.commit_with_deletions(
            "Modify a and delete b\n\nConstraint: test",
            &[("a.txt", "modified")],
            &["b.txt"],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        // The second commit should show both a.txt (modified) and b.txt (deleted)
        let second_commit = &atoms[0]; // newest first
        let mut files: Vec<String> = second_commit
            .files_changed
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        files.sort();
        assert_eq!(files, vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn files_changed_includes_both_paths_for_renames() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add file\n\nConstraint: test",
            &[("src/old_name.rs", "content")],
        );

        // Rename by deleting old and adding new with same content.
        // git2 detect-renames is off by default, so we enable it via DiffOptions.
        // Actually, our implementation uses default diff options. Let's just
        // verify that both an add and a delete appear in the delta list.
        test_repo.commit_with_deletions(
            "Rename file\n\nConstraint: test",
            &[("src/new_name.rs", "content")],
            &["src/old_name.rs"],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        let rename_commit = &atoms[0];
        let mut files: Vec<String> = rename_commit
            .files_changed
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        files.sort();
        // Without rename detection: shows as delete + add (both paths present)
        assert_eq!(files, vec!["src/new_name.rs", "src/old_name.rs"]);
    }

    // ── Test: notes_changed_between (lory-zoz6) ──────────────────────────

    /// Write a notes commit whose tree maps each commit to a note, fanned
    /// out into `ab/cdef…` directories when `fanout` is set, plus a file
    /// that is not a note and differs between the two layouts.
    fn notes_commit_with(test_repo: &TestRepo, notes: &[(&str, &str)], fanout: bool) -> String {
        let repo = &test_repo.repo;
        let mut root = repo.treebuilder(None).unwrap();
        let mut dirs: std::collections::BTreeMap<&str, Vec<(&str, Oid)>> = Default::default();
        for (target, body) in notes {
            let blob = repo.blob(body.as_bytes()).unwrap();
            if fanout {
                dirs.entry(&target[..2])
                    .or_default()
                    .push((&target[2..], blob));
            } else {
                root.insert(target, blob, 0o100_644).unwrap();
            }
        }
        for (dir, entries) in dirs {
            let mut sub = repo.treebuilder(None).unwrap();
            for (name, blob) in entries {
                sub.insert(name, blob, 0o100_644).unwrap();
            }
            root.insert(dir, sub.write().unwrap(), 0o040_000).unwrap();
        }
        let stray = repo.blob(format!("fanout: {fanout}").as_bytes()).unwrap();
        root.insert("README", stray, 0o100_644).unwrap();
        let tree = repo.find_tree(root.write().unwrap()).unwrap();
        let sig = repo.signature().unwrap();
        repo.commit(None, &sig, &sig, "notes", &tree, &[])
            .unwrap()
            .to_string()
    }

    #[test]
    fn notes_changed_between_compares_notes_per_commit() {
        let test_repo = TestRepo::new();
        let a = test_repo.commit("A", &[("a.txt", "a")]);
        let b = test_repo.commit("B", &[("b.txt", "b")]);
        let c = test_repo.commit("C", &[("c.txt", "c")]);
        let flat = notes_commit_with(
            &test_repo,
            &[(&a, "Constraint: a"), (&b, "Constraint: b")],
            false,
        );
        // a moves into a fan-out directory unchanged, b's note changes and
        // c gains one. README changes too but is not a note.
        let fanned = notes_commit_with(
            &test_repo,
            &[
                (&a, "Constraint: a"),
                (&b, "Constraint: b2"),
                (&c, "Constraint: c"),
            ],
            true,
        );
        let parser = GitParser::open(test_repo.path()).unwrap();
        let sorted = |mut hashes: Vec<&String>| {
            hashes.sort();
            hashes.into_iter().cloned().collect::<Vec<_>>()
        };

        let changed =
            |old: Option<&str>, new: Option<&str>| parser.notes_changed_between(old, new).unwrap();
        assert_eq!(changed(Some(&flat), Some(&fanned)), sorted(vec![&b, &c]));
        assert_eq!(changed(Some(&fanned), Some(&flat)), sorted(vec![&b, &c]));
        assert_eq!(changed(None, Some(&flat)), sorted(vec![&a, &b]));
        assert_eq!(changed(Some(&flat), None), sorted(vec![&a, &b]));
        assert!(changed(Some(&fanned), Some(&fanned)).is_empty());
    }

    #[test]
    fn notes_changed_between_reports_a_missing_notes_commit() {
        let test_repo = TestRepo::new();
        test_repo.commit("A", &[("a.txt", "a")]);
        let parser = GitParser::open(test_repo.path()).unwrap();

        let err = parser
            .notes_changed_between(Some(&"1".repeat(40)), None)
            .unwrap_err();
        assert!(
            matches!(err, crate::git::GitError::CommitNotFound(_)),
            "got {err:?}"
        );
    }

    #[test]
    fn note_target_accepts_only_full_object_ids() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let expected = Oid::from_str(hash).unwrap();
        assert_eq!(note_target(Path::new(hash)), Some(expected));
        assert_eq!(
            note_target(Path::new(&format!("01/23/{}", &hash[4..]))),
            Some(expected)
        );
        assert_eq!(note_target(Path::new("0123")), None, "short prefix");
        assert_eq!(note_target(Path::new(&hash.to_uppercase())), None);
        assert_eq!(note_target(Path::new("README")), None);
    }

    #[test]
    fn notes_commit_follows_the_notes_ref() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("A", &[("a.txt", "a")]);
        let parser = GitParser::open(test_repo.path()).unwrap();
        assert_eq!(parser.notes_commit().unwrap(), None);

        test_repo.add_note(&hash, "Constraint: c1");
        let first = parser.notes_commit().unwrap().expect("notes ref exists");
        test_repo.overwrite_note(&hash, "Constraint: c2");
        let second = parser.notes_commit().unwrap().expect("notes ref exists");
        assert_ne!(first, second, "every note write moves the ref");
        assert_eq!(
            parser
                .notes_changed_between(Some(&first), Some(&second))
                .unwrap(),
            [hash]
        );
    }

    // ── Test: Git Notes from refs/notes/lory ───────────────────────────

    #[test]
    fn read_note_returns_note_body_for_annotated_commit() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Some commit", &[("file.txt", "content")]);
        test_repo.add_note(
            &hash,
            "Constraint: Added after the fact\nConfidence: medium",
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let note = parser.read_note(&hash).unwrap();

        assert!(note.is_some());
        let body = note.unwrap();
        assert!(body.contains("Constraint: Added after the fact"));
        assert!(body.contains("Confidence: medium"));
    }

    #[test]
    fn read_note_returns_none_when_no_note_exists() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("No note here", &[("file.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let note = parser.read_note(&hash).unwrap();
        assert_eq!(note, None);
    }

    #[test]
    fn git_note_trailers_merge_with_commit_trailers() {
        // Spec Section 4.3 rule 6: notes from refs/notes/lory are treated
        // as if appended to the commit message.
        let test_repo = TestRepo::new();
        let message = "\
Refactor auth module

Constraint: Must maintain backward compat";
        let hash = test_repo.commit(message, &[("src/auth.rs", "refactored")]);

        // Add a note with additional trailers
        test_repo.add_note(
            &hash,
            "Confidence: high\nDirective: Do not split this module further",
        );

        let parser = GitParser::open(test_repo.path()).unwrap();

        // read_note should return the raw note body
        let note = parser.read_note(&hash).unwrap().unwrap();
        assert!(note.contains("Confidence: high"));
        assert!(note.contains("Directive: Do not split this module further"));

        // walk_all should merge note trailers into the atom
        let atoms = parser.walk_all().unwrap();
        let atom = &atoms[0];

        // Commit trailers preserved
        assert_eq!(atom.constraints, vec!["Must maintain backward compat"]);
        // Note trailers merged in
        assert_eq!(atom.confidence, Some(crate::atom::Confidence::High));
        assert_eq!(atom.directives, vec!["Do not split this module further"]);
        // Source should be GitNote since notes were merged
        assert_eq!(atom.source, crate::atom::AtomSource::GitNote);
    }

    #[test]
    fn note_trailers_override_scalar_and_append_list_fields() {
        // Scalar fields: note wins (last-write). List fields: note appends.
        let test_repo = TestRepo::new();
        let message = "\
Implement auth

Constraint: Must use OAuth2
Confidence: low";
        let hash = test_repo.commit(message, &[("auth.rs", "code")]);

        // Note overrides confidence and adds a constraint
        test_repo.add_note(&hash, "Confidence: high\nConstraint: Must not store tokens");

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();
        let atom = &atoms[0];

        // Scalar: note's "high" overwrites commit's "low"
        assert_eq!(atom.confidence, Some(crate::atom::Confidence::High));
        // List: both constraints present (commit + note)
        assert_eq!(atom.constraints.len(), 2);
        assert_eq!(atom.constraints[0], "Must use OAuth2");
        assert_eq!(atom.constraints[1], "Must not store tokens");
    }

    // ── Test: Merge Commits ────────────────────────────────────────────

    #[test]
    fn merge_commit_diffs_against_first_parent() {
        let test_repo = TestRepo::new();
        let base_hash = test_repo.commit("Base", &[("base.txt", "base")]);

        // Create a side commit (we'll reference it as the second parent)
        let _side_hash = test_repo.commit("Side work", &[("side.txt", "side")]);

        // Reset HEAD back to base to simulate branch divergence, then merge
        // For simplicity, create a merge commit with two parents.
        let merge_hash = test_repo.merge_commit(
            "Merge side branch\n\nConstraint: Merge preserves both histories",
            &base_hash,
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        // Find the merge commit's atom
        let merge_atom = atoms.iter().find(|a| a.commit_hash == merge_hash);
        assert!(merge_atom.is_some(), "merge commit should produce an atom");

        let merge_atom = merge_atom.unwrap();
        // files_changed should be computed against first parent only
        // (not the union of diffs against all parents)
        assert_eq!(merge_atom.intent, "Merge side branch");
    }

    // ── Test: Walk by Path ─────────────────────────────────────────────

    #[test]
    fn walk_path_returns_only_commits_touching_path() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add auth\n\nConstraint: c1",
            &[("src/auth/mod.rs", "mod auth;")],
        );
        test_repo.commit(
            "Add docs\n\nConstraint: c2",
            &[("docs/guide.md", "# Guide")],
        );
        test_repo.commit(
            "Fix auth bug\n\nConstraint: c3",
            &[("src/auth/mod.rs", "mod auth; // fixed")],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_path(Path::new("src/auth")).unwrap();

        // Only the two commits touching src/auth should be returned
        assert_eq!(atoms.len(), 2);
        assert_eq!(atoms[0].intent, "Fix auth bug");
        assert_eq!(atoms[1].intent, "Add auth");
    }

    #[test]
    fn walk_path_does_not_match_partial_directory_names() {
        // Regression: "src/auth" must NOT match "src/authorize.rs"
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add auth\n\nConstraint: c1",
            &[("src/auth/mod.rs", "mod auth;")],
        );
        test_repo.commit(
            "Add authorize\n\nConstraint: c2",
            &[("src/authorize.rs", "fn authorize() {}")],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_path(Path::new("src/auth")).unwrap();

        // Only src/auth/mod.rs should match, NOT src/authorize.rs
        assert_eq!(atoms.len(), 1);
        assert_eq!(atoms[0].intent, "Add auth");
    }

    #[test]
    fn walk_path_matches_exact_file() {
        let test_repo = TestRepo::new();
        test_repo.commit(
            "Add file\n\nConstraint: c1",
            &[("src/auth/mod.rs", "mod auth;")],
        );
        test_repo.commit(
            "Other file\n\nConstraint: c2",
            &[("src/auth/login.rs", "fn login() {}")],
        );

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_path(Path::new("src/auth/mod.rs")).unwrap();

        assert_eq!(atoms.len(), 1);
        assert_eq!(atoms[0].intent, "Add file");
    }

    #[test]
    fn walk_path_returns_empty_for_untouched_path() {
        let test_repo = TestRepo::new();
        test_repo.commit("Add stuff", &[("src/main.rs", "fn main() {}")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_path(Path::new("nonexistent/path")).unwrap();
        assert!(atoms.is_empty());
    }

    // ── Test: Walk Since ───────────────────────────────────────────────

    #[test]
    fn walk_since_excludes_the_given_commit_and_older() {
        let test_repo = TestRepo::new();
        let _hash1 = test_repo.commit("Old commit\n\nConstraint: c1", &[("old.txt", "old")]);
        let hash2 = test_repo.commit("Middle commit\n\nConstraint: c2", &[("mid.txt", "mid")]);
        let hash3 = test_repo.commit("New commit\n\nConstraint: c3", &[("new.txt", "new")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_since(&hash2).unwrap();

        // Should only return commits AFTER hash2
        assert_eq!(atoms.len(), 1);
        assert_eq!(atoms[0].commit_hash, hash3);
    }

    #[test]
    fn walk_since_with_head_hash_returns_empty() {
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Only commit", &[("f.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_since(&hash).unwrap();
        assert!(atoms.is_empty());
    }

    #[test]
    fn walk_since_with_unknown_hash_returns_error() {
        let test_repo = TestRepo::new();
        test_repo.commit("A commit", &[("f.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let result = parser.walk_since("0000000000000000000000000000000000000000");
        assert!(result.is_err());
    }

    #[test]
    fn walk_since_rejects_ref_names() {
        // walk_since should only accept hex commit hashes, not ref names
        let test_repo = TestRepo::new();
        test_repo.commit("A commit", &[("f.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        // "HEAD" is a valid ref but not a hex hash — should be rejected
        let result = parser.walk_since("HEAD");
        assert!(
            result.is_err(),
            "should reject ref names, only accept hex hashes"
        );
    }

    // ── Test: Empty Repository ─────────────────────────────────────────

    #[test]
    fn empty_repo_walk_all_returns_empty_ok() {
        // An empty repo (no commits, no HEAD) must yield Ok(empty). The
        // old test accepted either Ok or Err — a future refactor that
        // swapped the semantics would have gone unnoticed. The contract
        // is pinned by `head_commit_hash` treating UnbornBranch as
        // `Ok(None)` (parser.rs:100-109) and by `IndexSync::full_scan`
        // returning an empty report on empty repos (sync.rs) — the
        // parser must match (lory-7mq4).
        let test_repo = TestRepo::new();
        // Do NOT add any commits.

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser
            .walk_all()
            .expect("empty repo must yield Ok(empty), not an error");
        assert!(atoms.is_empty(), "empty repo must yield no atoms");
    }

    #[test]
    fn empty_repo_walk_path_returns_empty_ok() {
        // Same contract as walk_all: empty-repo path walk is Ok(empty),
        // not an error (lory-7mq4).
        let test_repo = TestRepo::new();

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser
            .walk_path(Path::new("anything"))
            .expect("empty repo path walk must yield Ok(empty), not an error");
        assert!(atoms.is_empty());
    }

    // ── Test: Author and Timestamp Extraction ──────────────────────────

    #[test]
    fn atom_author_matches_commit_author() {
        let test_repo = TestRepo::new();
        test_repo.commit("Check author\n\nConstraint: test", &[("f.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        assert_eq!(atoms[0].author.name, "Test Author");
        assert_eq!(atoms[0].author.email, "test@example.com");
    }

    #[test]
    fn atom_timestamp_is_valid_utc() {
        let test_repo = TestRepo::new();
        test_repo.commit("Check timestamp\n\nConstraint: test", &[("f.txt", "data")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        // Timestamp should be recent (within the last minute)
        let now = crate::time::now();
        assert!(
            crate::time::seconds_between(atoms[0].timestamp, now) < 60,
            "timestamp should be recent, got {:?}",
            atoms[0].timestamp
        );
    }

    // ── Test: Multiple Commits with Mixed Trailers ─────────────────────

    #[test]
    fn walk_all_handles_mix_of_trailer_and_plain_commits() {
        let test_repo = TestRepo::new();

        // Commit 1: no trailers — will be skipped (no lory content)
        test_repo.commit("Init project", &[("README.md", "# Project")]);

        // Commit 2: with trailers — will be indexed
        test_repo.commit(
            "Add auth\n\nConstraint: Must use OAuth2\nConfidence: high",
            &[("src/auth.rs", "// auth")],
        );

        // Commit 3: no trailers — will be skipped (no lory content)
        test_repo.commit("Fix typo", &[("README.md", "# Project (fixed)")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_all().unwrap();

        // Only the commit with trailers is indexed; plain commits are skipped.
        assert_eq!(atoms.len(), 1);
        assert_eq!(atoms[0].constraints, vec!["Must use OAuth2"]);
        assert_eq!(atoms[0].confidence, Some(crate::atom::Confidence::High));
    }

    // ── validate_git_ref ────────────────────────────────────────────

    #[test]
    fn test_validate_git_ref_accepts_simple_branch() {
        assert!(GitParser::validate_git_ref("main"));
        assert!(GitParser::validate_git_ref("feature/my-branch"));
        assert!(GitParser::validate_git_ref("HEAD"));
        assert!(GitParser::validate_git_ref("HEAD~3"));
        assert!(GitParser::validate_git_ref("v1.0.0"));
    }

    #[test]
    fn test_validate_git_ref_accepts_full_hex_hash() {
        assert!(GitParser::validate_git_ref(
            "abc123def456789abc123def456789abc123def45"
        ));
    }

    #[test]
    fn test_validate_git_ref_rejects_reflog_traversal() {
        assert!(!GitParser::validate_git_ref("@{-1}"));
        assert!(!GitParser::validate_git_ref("HEAD@{upstream}"));
        assert!(!GitParser::validate_git_ref("main@{2}"));
    }

    #[test]
    fn test_validate_git_ref_rejects_commit_search() {
        assert!(!GitParser::validate_git_ref(":/fix bug"));
    }

    #[test]
    fn test_validate_git_ref_rejects_empty() {
        assert!(!GitParser::validate_git_ref(""));
    }

    #[test]
    fn test_validate_git_ref_rejects_special_chars() {
        assert!(!GitParser::validate_git_ref("ref with spaces"));
        assert!(!GitParser::validate_git_ref("ref;rm -rf /"));
    }

    #[test]
    fn test_validate_git_ref_rejects_shell_injection() {
        assert!(!GitParser::validate_git_ref("$(whoami)"));
        assert!(!GitParser::validate_git_ref("`id`"));
        assert!(!GitParser::validate_git_ref("main|cat /etc/passwd"));
        assert!(!GitParser::validate_git_ref("ref\ninjection"));
    }

    #[test]
    fn test_validate_git_ref_short_hex_accepted() {
        // Short hex hashes (not 40 chars) go through the character check
        assert!(GitParser::validate_git_ref("abc123"));
        assert!(GitParser::validate_git_ref("deadbeef"));
    }

    #[test]
    fn test_validate_git_ref_hex_hash_wrong_length() {
        // 39 chars: not a full hash, goes through character check (still valid chars)
        assert!(GitParser::validate_git_ref(
            "abc123def456789abc123def456789abc123def4"
        ));
        // 41 chars: also goes through character check
        assert!(GitParser::validate_git_ref(
            "abc123def456789abc123def456789abc123def456"
        ));
    }

    #[test]
    fn test_validate_git_ref_accepts_caret_and_tilde() {
        assert!(GitParser::validate_git_ref("HEAD^"));
        assert!(GitParser::validate_git_ref("HEAD^^"));
        assert!(GitParser::validate_git_ref("main~5"));
        assert!(GitParser::validate_git_ref("v1.0^2~3"));
    }

    #[test]
    fn test_validate_git_ref_rejects_colon_slash() {
        // ":/" is the commit search syntax
        assert!(!GitParser::validate_git_ref(":/fix"));
        assert!(!GitParser::validate_git_ref("main:/search"));
    }

    #[test]
    fn test_validate_git_ref_rejects_double_dot() {
        assert!(!GitParser::validate_git_ref("HEAD..main"));
        assert!(!GitParser::validate_git_ref("..main"));
        assert!(!GitParser::validate_git_ref("main.."));
        // Single dot should still be allowed (e.g., v1.0.0)
        assert!(GitParser::validate_git_ref("v1.0.0"));
    }

    // ── Test: walk_range ───────────────────────────────────────────────

    #[test]
    fn walk_range_returns_commits_in_range() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("a.txt", "aaa")]);
        test_repo.commit("Second\n\nConstraint: c2", &[("b.txt", "bbb")]);
        let hash3 = test_repo.commit("Third\n\nConstraint: c3", &[("c.txt", "ccc")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        // HEAD~2..HEAD should include the 2nd and 3rd commits (not the 1st)
        let atoms = parser.walk_range("HEAD~2..HEAD", None).unwrap();

        assert_eq!(atoms.len(), 2);
        // Newest first (topological + time sort)
        assert_eq!(atoms[0].commit_hash, hash3);
        assert_eq!(atoms[0].intent, "Third");
    }

    #[test]
    fn walk_range_rejects_invalid_format() {
        let test_repo = TestRepo::new();
        test_repo.commit("Init", &[("a.txt", "a")]);

        let parser = GitParser::open(test_repo.path()).unwrap();

        // Missing left side
        assert!(parser.walk_range("..HEAD", None).is_err());
        // Missing right side
        assert!(parser.walk_range("HEAD..", None).is_err());
        // Empty string
        assert!(parser.walk_range("", None).is_err());
    }

    #[test]
    fn walk_range_rejects_triple_dot() {
        let test_repo = TestRepo::new();
        test_repo.commit("Init", &[("a.txt", "a")]);
        test_repo.commit("Second", &[("b.txt", "b")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        // "HEAD~1...HEAD" splits on ".." into ["HEAD~1", ".HEAD"]
        // The ".HEAD" part fails validate_git_ref because ".." was split out,
        // but actually splitn(2, "..") on "HEAD~1...HEAD" gives ["HEAD~1", ".HEAD"].
        // ".HEAD" starts with ".", which is allowed by the char check, but let's
        // just verify it errors.
        let result = parser.walk_range("HEAD~1...HEAD", None);
        assert!(result.is_err(), "triple-dot should be rejected");
    }

    #[test]
    fn walk_range_with_max_atoms_limits_results() {
        let test_repo = TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("a.txt", "a")]);
        test_repo.commit("Second\n\nConstraint: c2", &[("b.txt", "b")]);
        test_repo.commit("Third\n\nConstraint: c3", &[("c.txt", "c")]);
        test_repo.commit("Fourth\n\nConstraint: c4", &[("d.txt", "d")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let atoms = parser.walk_range("HEAD~3..HEAD", Some(1)).unwrap();

        assert_eq!(atoms.len(), 1, "max_atoms should limit to 1 result");
    }

    // ── Test: diff_staged ──────────────────────────────────────────────

    #[test]
    fn diff_staged_returns_staged_changes() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "initial content")]);

        // Stage a new file without committing
        test_repo.stage_file("new_file.txt", "hello world\n");

        let parser = GitParser::open(test_repo.path()).unwrap();
        let diff = parser.diff_staged().unwrap();

        assert!(
            diff.file_diffs.contains_key("new_file.txt"),
            "staged file should appear in diff, got keys: {:?}",
            diff.file_diffs.keys().collect::<Vec<_>>()
        );
        let content = &diff.file_diffs["new_file.txt"];
        assert!(
            content.contains("hello world"),
            "diff should contain the staged file content"
        );
    }

    #[test]
    fn diff_staged_empty_when_nothing_staged() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "initial content")]);

        // Don't stage anything
        let parser = GitParser::open(test_repo.path()).unwrap();
        let diff = parser.diff_staged().unwrap();

        assert!(
            diff.file_diffs.is_empty(),
            "no staged changes should yield empty diff"
        );
    }

    #[test]
    fn diff_staged_detects_modification_to_existing_file() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("file.txt", "original\n")]);

        // Modify the file and stage it
        test_repo.stage_file("file.txt", "modified\n");

        let parser = GitParser::open(test_repo.path()).unwrap();
        let diff = parser.diff_staged().unwrap();

        assert!(
            diff.file_diffs.contains_key("file.txt"),
            "modified staged file should appear in diff"
        );
        let content = &diff.file_diffs["file.txt"];
        assert!(
            content.contains("modified"),
            "diff should contain the new content"
        );
    }

    // ── Test: DiffContent::commits (lory-r4m7) ─────────────────────────

    #[test]
    fn diff_between_lists_the_commits_the_diff_consists_of() {
        let test_repo = TestRepo::new();
        let base = test_repo.commit("Base", &[("a.txt", "a")]);
        let second = test_repo.commit("Second", &[("b.txt", "b")]);
        let third = test_repo.commit("Third", &[("c.txt", "c")]);
        let parser = GitParser::open(test_repo.path()).unwrap();

        let diff = parser.diff_between(&base, "HEAD").unwrap();
        let expected: HashSet<String> = [second, third].into_iter().collect();
        assert_eq!(diff.commits, expected);

        assert!(
            parser
                .diff_between("HEAD", "HEAD")
                .unwrap()
                .commits
                .is_empty()
        );
        test_repo.stage_file("d.txt", "d");
        assert!(parser.diff_staged().unwrap().commits.is_empty());
    }

    // ── Test: resolve_review_diff ──────────────────────────────────────

    #[test]
    fn resolve_review_diff_staged_mode() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "init")]);
        test_repo.stage_file("staged.txt", "staged content\n");

        let parser = GitParser::open(test_repo.path()).unwrap();
        let (diff, base_label, head_label) = parser.resolve_review_diff(None, true).unwrap();

        assert_eq!(base_label, "HEAD");
        assert_eq!(head_label, "staged");
        assert!(
            diff.file_diffs.contains_key("staged.txt"),
            "staged mode should include staged file"
        );
    }

    #[test]
    fn resolve_review_diff_with_base_ref() {
        let test_repo = TestRepo::new();
        test_repo.commit("Base commit", &[("base.txt", "base")]);

        // Determine the initial branch name from HEAD
        let head_ref = test_repo.repo.head().unwrap();
        let initial_branch = head_ref.shorthand().unwrap().to_string();

        // Create a feature branch and add commits
        test_repo.create_branch("feature");
        test_repo.checkout_branch("feature");
        test_repo.commit("Feature work", &[("feature.txt", "feature content")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let (diff, base_label, head_label) = parser
            .resolve_review_diff(Some(&initial_branch), false)
            .unwrap();

        assert_eq!(base_label, initial_branch);
        assert_eq!(head_label, "HEAD");
        assert!(
            diff.file_diffs.contains_key("feature.txt"),
            "diff between base branch and feature HEAD should include feature.txt"
        );
    }

    #[test]
    fn resolve_review_diff_rejects_invalid_base() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "init")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        let result = parser.resolve_review_diff(Some("HEAD@{upstream}"), false);
        assert!(result.is_err(), "invalid ref should be rejected");
    }

    // ── Test: auto_merge_base ──────────────────────────────────────────

    #[test]
    fn auto_merge_base_finds_default_branch() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "init")]);

        // Discover what the default branch is (master for libgit2)
        let head_ref = test_repo.repo.head().unwrap();
        let default_branch = head_ref.shorthand().unwrap().to_string();

        // Create and switch to a feature branch, then add a commit
        test_repo.create_branch("feature");
        test_repo.checkout_branch("feature");
        test_repo.commit("Feature commit", &[("feature.txt", "feature")]);

        let parser = GitParser::open(test_repo.path()).unwrap();
        // auto_merge_base should find the default branch (main or master)
        let base = parser.auto_merge_base();

        // The default branch must be one that auto_merge_base looks for
        if default_branch == "main" || default_branch == "master" {
            assert!(
                base.is_ok(),
                "auto_merge_base should find {} branch, got: {:?}",
                default_branch,
                base
            );
        } else {
            // If the default branch has an unexpected name, auto_merge_base won't find it
            assert!(
                base.is_err(),
                "auto_merge_base only knows main/master, so {} should fail",
                default_branch
            );
        }
    }

    #[test]
    fn auto_merge_base_fails_without_known_branches() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("init.txt", "init")]);

        // Determine the default branch name
        let head_ref = test_repo.repo.head().unwrap();
        let default_branch = head_ref.shorthand().unwrap().to_string();

        // If the default branch is "main" or "master", auto_merge_base will succeed
        // from that branch itself (merge_base of HEAD with HEAD = HEAD).
        // We need to be on a branch that isn't main/master AND ensure
        // neither main nor master exist.
        //
        // Create a branch with a non-standard name, switch to it,
        // and delete the default branch.
        test_repo.create_branch("develop");
        test_repo.checkout_branch("develop");

        // Delete the default branch (only if it's main or master)
        if default_branch == "main" || default_branch == "master" {
            let mut branch = test_repo
                .repo
                .find_branch(&default_branch, git2::BranchType::Local)
                .unwrap();
            branch.delete().unwrap();
        }

        let parser = GitParser::open(test_repo.path()).unwrap();
        let result = parser.auto_merge_base();
        assert!(
            result.is_err(),
            "should fail when no main/master branch exists"
        );
    }
}
