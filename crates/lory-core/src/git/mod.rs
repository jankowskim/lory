//! Git repository access layer.
//!
//! Provides reading (commits, trailers, notes) and writing (commits, notes)
//! using the `git2` crate for direct libgit2 access.
//! See spec Section 2.1 for the dependency flow.
//!
//! # Edge cases
//!
//! - **Shallow clones**: `walk_commits` may return fewer commits than expected.
//!   Callers should not assume complete history.
//! - **Bare repos**: Supported for read operations. Write operations that need
//!   a working tree (e.g., `create_commit`) will return `NotAWorkTree`.
//! - **Worktrees**: `GitParser::open` uses `discover()` which follows worktree links.
//! - **Submodules**: Not traversed. Only the top-level repo is indexed.

pub mod parser;
pub mod writer;

/// The git notes ref used by Lory for backfill annotations.
pub const LORY_NOTES_REF: &str = "refs/notes/lory";

/// Errors that can occur during git operations.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git2 error: {0}")]
    Git2(#[from] git2::Error),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("repository not found at {0} (did you run `git init`?)")]
    RepoNotFound(String),

    #[error("commit not found: {0}")]
    CommitNotFound(String),

    #[error("operation requires a working tree, but repo is bare")]
    NotAWorkTree,

    #[error("nothing to commit (no staged changes)")]
    NothingToCommit,

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("invalid git ref: {0}")]
    InvalidRef(String),

    #[error("commit builder error: {0}")]
    Builder(#[from] crate::author::builder::CommitBuilderError),

    #[error("internal error: {0}")]
    Internal(String),
}

/// Parsed diff content mapping file paths to their added lines.
///
/// Produced by [`parser::GitParser::diff_between`] and [`parser::GitParser::diff_staged`].
/// Consumed by [`crate::review::checker::run_review`].
#[derive(Debug, Default)]
pub struct DiffContent {
    /// Map from repo-relative file path to concatenated added lines
    /// (the `+` lines from the patch, without the leading `+`).
    pub file_diffs: std::collections::HashMap<String, String>,
    /// Hashes of the commits the diff consists of: those `head` reaches and
    /// `base` does not. Decision records from these commits belong to the
    /// change under review, so review does not check the diff against them
    /// (lory-r4m7). Empty for staged changes, which are not committed yet.
    pub commits: std::collections::HashSet<String>,
}
