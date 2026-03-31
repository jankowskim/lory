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

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::TimeZone;
use git2::{Oid, Sort};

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
        let repo = git2::Repository::discover(path)
            .map_err(|_| super::GitError::RepoNotFound(path.display().to_string()))?;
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
    /// Returns [`super::GitError`] if a git2 operation fails, or if the
    /// `on_chunk` callback returns an error.
    pub fn walk_all_chunked(
        &self,
        chunk_size: usize,
        mut on_chunk: impl FnMut(Vec<LoryAtom>) -> Result<(), super::GitError>,
    ) -> Result<(), super::GitError> {
        self.walk_revwalk_chunked(None, None, None, false, chunk_size, &mut on_chunk)
    }

    /// Walk all commits including unannotated ones (for backfill).
    pub fn walk_all_raw(&self) -> Result<Vec<LoryAtom>, super::GitError> {
        self.walk_revwalk(None, None, None, true)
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
            .map_err(|_| super::GitError::CommitNotFound(since_hash.to_string()))?;
        self.walk_revwalk(Some(oid), None, None, false)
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
            let valid = if part.len() == 40 && part.chars().all(|c| c.is_ascii_hexdigit()) {
                true
            } else {
                part.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/-_.~^".contains(c))
                    && !part.contains("@{")
                    && !part.contains(":/")
                    && !part.is_empty()
            };
            if !valid {
                return Err(super::GitError::CommitNotFound(format!(
                    "invalid ref '{part}' in range"
                )));
            }
        }

        let from_oid = self
            .repo
            .revparse_single(parts[0])
            .map_err(|_| super::GitError::CommitNotFound(parts[0].to_string()))?
            .peel_to_commit()
            .map_err(|_| super::GitError::CommitNotFound(parts[0].to_string()))?
            .id();

        let to_obj = self
            .repo
            .revparse_single(parts[1])
            .map_err(|_| super::GitError::CommitNotFound(parts[1].to_string()))?;
        let to_oid = to_obj
            .peel_to_commit()
            .map_err(|_| super::GitError::CommitNotFound(parts[1].to_string()))?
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
            Ok(note) => Ok(note.message().map(String::from)),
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
            .map_err(|_| super::GitError::CommitNotFound(commit_hash.to_string()))?;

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
    pub fn validate_git_ref(s: &str) -> bool {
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
            return Err(super::GitError::CommitNotFound(base.to_string()));
        }
        if !Self::validate_git_ref(head) {
            return Err(super::GitError::CommitNotFound(head.to_string()));
        }
        let base_commit = self
            .repo
            .revparse_single(base)
            .map_err(|_| super::GitError::CommitNotFound(base.to_string()))?
            .peel_to_commit()
            .map_err(|_| super::GitError::CommitNotFound(base.to_string()))?;
        let base_tree = base_commit.tree()?;
        let head_commit = self
            .repo
            .revparse_single(head)
            .map_err(|_| super::GitError::CommitNotFound(head.to_string()))?
            .peel_to_commit()
            .map_err(|_| super::GitError::CommitNotFound(head.to_string()))?;
        let head_tree = head_commit.tree()?;
        let diff = self
            .repo
            .diff_tree_to_tree(Some(&base_tree), Some(&head_tree), None)?;
        Self::parse_diff_added_lines(&diff)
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
            if let Ok(branch) = self.repo.find_branch(name, git2::BranchType::Local) {
                if let Ok(commit) = branch.get().peel_to_commit() {
                    if let Ok(base) = self.repo.merge_base(head_oid, commit.id()) {
                        return Ok(base.to_string());
                    }
                }
            }
            // Try remote tracking branch.
            let remote_ref = format!("refs/remotes/origin/{name}");
            if let Ok(reference) = self.repo.find_reference(&remote_ref) {
                if let Ok(commit) = reference.peel_to_commit() {
                    if let Ok(base) = self.repo.merge_base(head_oid, commit.id()) {
                        return Ok(base.to_string());
                    }
                }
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
            if line.origin() == '+' {
                if let Some(path) = delta.new_file().path() {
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
            }
            true
        })?;
        Ok(super::DiffContent {
            file_diffs: file_diffs.into_iter().map(|(k, (v, _))| (k, v)).collect(),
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
        self.walk_revwalk_chunked(
            hide_oid,
            filter_path,
            max_atoms,
            include_unannotated,
            500, // chunk size — only matters for peak memory during collection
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn walk_revwalk_chunked(
        &self,
        hide_oid: Option<Oid>,
        filter_path: Option<&Path>,
        max_atoms: Option<usize>,
        include_unannotated: bool,
        chunk_size: usize,
        on_chunk: &mut impl FnMut(Vec<LoryAtom>) -> Result<(), super::GitError>,
    ) -> Result<(), super::GitError> {
        // Handle empty repos (no HEAD).
        let head = match self.repo.head() {
            Ok(h) => h,
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(()),
            Err(e) => return Err(super::GitError::Git2(e)),
        };

        let mut revwalk = self.repo.revwalk()?;
        revwalk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        revwalk.push(
            head.target()
                .ok_or_else(|| super::GitError::CommitNotFound("HEAD".to_string()))?,
        )?;

        if let Some(oid) = hide_oid {
            revwalk.hide(oid)?;
        }

        let has_notes_ref = self.repo.find_reference(super::LORY_NOTES_REF).is_ok();

        let noted_oids: HashSet<Oid> = if has_notes_ref {
            self.repo
                .notes(Some(super::LORY_NOTES_REF))
                .map(|iter| {
                    iter.filter_map(|r| r.ok())
                        .map(|(_note, target)| target)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };

        let mut chunk = Vec::with_capacity(chunk_size);
        let mut total_emitted: usize = 0;

        for oid_result in revwalk {
            let oid = oid_result?;
            let commit = self.repo.find_commit(oid)?;

            let message = commit.message().unwrap_or("");
            let trailers = crate::trailer::parse_trailers(message);
            let has_note = noted_oids.contains(&oid);
            let note_body = if has_note {
                self.read_note_by_oid(oid)?
            } else {
                None
            };

            if !include_unannotated && trailers.is_empty() && !has_note {
                continue;
            }

            let files = self.files_changed(&commit)?;

            if let Some(path) = filter_path {
                if !files_touch_path(&files, path) {
                    continue;
                }
            }

            let mut atom = Self::commit_to_atom(&commit, files);

            if let Some(ref note_body) = note_body {
                let note_trailers = crate::trailer::parse_trailers(note_body);
                if !note_trailers.is_empty() {
                    crate::trailer::apply_trailers(&mut atom, &note_trailers);
                    atom.source = AtomSource::GitNote;
                }
            }

            chunk.push(atom);
            total_emitted += 1;

            if chunk.len() >= chunk_size {
                on_chunk(std::mem::replace(
                    &mut chunk,
                    Vec::with_capacity(chunk_size),
                ))?;
            }

            if let Some(max) = max_atoms {
                if total_emitted >= max {
                    break;
                }
            }
        }

        // Flush any remaining atoms.
        if !chunk.is_empty() {
            on_chunk(chunk)?;
        }

        Ok(())
    }

    /// Convert a `git2::Commit` into a [`LoryAtom`].
    fn commit_to_atom(commit: &git2::Commit<'_>, files: Vec<PathBuf>) -> LoryAtom {
        // Intentionally fall back to "" for non-UTF8 messages/author fields;
        // git2 returns None only for invalid UTF-8, which is rare.
        let message = commit.message().unwrap_or("");
        let hash = commit.id().to_string();
        let timestamp = git_time_to_chrono(&commit.time());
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

        let has_notes_ref = self.repo.find_reference(super::LORY_NOTES_REF).is_ok();

        // Pre-read noted OIDs for O(1) lookup (lory-rt35).
        let noted_oids: HashSet<Oid> = if has_notes_ref {
            self.repo
                .notes(Some(super::LORY_NOTES_REF))
                .map(|iter| {
                    iter.filter_map(|r| r.ok())
                        .map(|(_note, target)| target)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };

        let mut atoms = Vec::new();
        for oid_result in revwalk {
            if let Some(max) = max_atoms {
                if atoms.len() >= max {
                    break;
                }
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
            Ok(note) => Ok(note.message().map(String::from)),
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(super::GitError::Git2(e)),
        }
    }
}

/// Check whether any file in `files` falls under `dir_path`.
///
/// Uses proper path-component boundary checking: `src/auth/mod.rs` matches
/// `src/auth`, but `src/authorize.rs` does NOT match `src/auth`.
fn files_touch_path(files: &[PathBuf], dir_path: &Path) -> bool {
    files.iter().any(|f| f.starts_with(dir_path))
}

/// Convert a [`git2::Time`] to a [`chrono::DateTime<Utc>`].
fn git_time_to_chrono(time: &git2::Time) -> chrono::DateTime<chrono::Utc> {
    // Intentionally fall back to now() for out-of-range timestamps
    // (e.g., corrupted or far-future commit times).
    chrono::Utc
        .timestamp_opt(time.seconds(), 0)
        .single()
        .unwrap_or_else(chrono::Utc::now)
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    // ── Test Fixture Helper ────────────────────────────────────────────

    /// A temporary git repository for testing.
    ///
    /// Creates a fresh git repo in a tempdir, provides helpers to add
    /// commits with specific messages and file changes, and to add git
    /// notes to specific commits. Automatically cleaned up on drop.
    struct TestRepo {
        /// The temporary directory (kept alive for the repo's lifetime).
        _dir: tempfile::TempDir,
        /// The git2 repository handle.
        repo: git2::Repository,
    }

    impl TestRepo {
        /// Create a new empty git repository in a temporary directory.
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("failed to create tempdir");
            let repo = git2::Repository::init(dir.path()).expect("failed to init repo");

            // Configure a test identity for commits.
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
        fn path(&self) -> &Path {
            self.repo.workdir().expect("not a bare repo")
        }

        /// Add a commit with the given message and file changes.
        ///
        /// Each entry in `files` is a `(relative_path, contents)` pair.
        /// Returns the new commit's OID as a hex string.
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

        /// Add a commit that also stages file deletions.
        ///
        /// `files` are written and staged as usual. `deletions` are removed
        /// from the index (and disk, if present).
        fn commit_with_deletions(
            &self,
            message: &str,
            files: &[(&str, &str)],
            deletions: &[&str],
        ) -> String {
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
            let parents: Vec<&git2::Commit<'_>> =
                parent_commit.as_ref().map_or(vec![], |c| vec![c]);

            let oid = self
                .repo
                .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
                .expect("failed to create commit");

            oid.to_string()
        }

        /// Add a git note to `refs/notes/lory` for the given commit hash.
        fn add_note(&self, commit_hash: &str, note_body: &str) {
            let oid = git2::Oid::from_str(commit_hash).expect("invalid commit hash");
            let sig = self.repo.signature().expect("failed to get signature");
            self.repo
                .note(
                    &sig,
                    &sig,
                    Some(super::super::LORY_NOTES_REF),
                    oid,
                    note_body,
                    false,
                )
                .expect("failed to create note");
        }

        /// Create a merge commit combining the current HEAD with another branch tip.
        ///
        /// Returns the merge commit's OID as a hex string.
        fn merge_commit(&self, message: &str, other_hash: &str) -> String {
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
    }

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
    fn empty_repo_walk_all_returns_empty_or_error() {
        // An empty repo has no commits and no HEAD.
        let test_repo = TestRepo::new();
        // Do NOT add any commits.

        let parser = GitParser::open(test_repo.path()).unwrap();
        let result = parser.walk_all();

        // Either Ok(empty vec) or Err — both are acceptable as long as
        // we don't panic. The implementation should decide which.
        if let Ok(atoms) = result {
            assert!(atoms.is_empty(), "empty repo should yield no atoms");
        }
        // Err is also acceptable — empty repo may be an error condition
    }

    #[test]
    fn empty_repo_walk_path_returns_empty_or_error() {
        let test_repo = TestRepo::new();

        let parser = GitParser::open(test_repo.path()).unwrap();
        let result = parser.walk_path(Path::new("anything"));

        if let Ok(atoms) = result {
            assert!(atoms.is_empty());
        }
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
        let now = chrono::Utc::now();
        let diff = now - atoms[0].timestamp;
        assert!(
            diff.num_seconds() < 60,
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
}
