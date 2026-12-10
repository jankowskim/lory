//! Local SQLite index — Layer B of the Lory protocol.
//!
//! Maintains a `.lory/index.db` SQLite database for fast, path-scoped queries
//! over LoryAtom records extracted from git history.
//! See spec Section 5 (Layer B: Local Index).
//!
//! # Architecture
//!
//! ```text
//! ┌──────────────┐    ┌──────────────┐    ┌──────────────┐
//! │  IndexSync    │───▶│  IndexStore   │───▶│  SQLite DB   │
//! │  (sync.rs)    │    │  (store.rs)   │    │  index.db    │
//! └──────┬───────┘    └──────────────┘    └──────────────┘
//!        │
//!        ▼
//! ┌──────────────┐
//! │  GitParser    │
//! │  (git/)       │
//! └──────────────┘
//! ```
//!
//! - [`IndexStore`](store::IndexStore) owns the SQLite connection and provides
//!   all CRUD operations. Schema uses idempotent `CREATE TABLE IF NOT EXISTS`.
//! - [`IndexSync`](sync::IndexSync) orchestrates full scans and incremental
//!   syncs by reading from [`GitParser`](crate::git::parser::GitParser) and
//!   writing through `IndexStore`.
//!
//! # Concurrency
//!
//! SQLite is used with WAL mode for concurrent readers. Write operations
//! (insert, sync) use transactions to prevent TOCTOU races. Multi-process
//! safety relies on SQLite's built-in file locking.
//!
//! # Security
//!
//! **All SQL queries use parameterized queries (rusqlite `?` placeholders).**
//! Never use string formatting/interpolation to build SQL — user-supplied
//! paths and commit hashes flow directly from CLI arguments and MCP inputs.

pub mod store;
pub mod sync;

use std::path::PathBuf;

/// Errors that can occur during index operations.
///
/// Structured variants — each carries enough context for programmatic
/// handling and precise diagnostics (lory-wy2q). The `operation` field is
/// a static identifier for the failing step; `details` / `source` carry
/// the specific cause.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("index sync error ({operation}): {details}")]
    SyncError {
        operation: &'static str,
        details: String,
    },

    #[error("git error during index sync: {0}")]
    Git(#[from] crate::git::GitError),

    #[error("index I/O error during {operation} on {path}: {source}", path = path.display())]
    Io {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },

    /// `[index] auto_init = false` and there is no complete index: `lory
    /// init` has not run, or its scan was interrupted (lory-0bs3).
    #[error(
        "the index has not been built and [index] auto_init = false in .lory/config.toml: run `lory init` first"
    )]
    NotBuilt,
}

impl IndexError {
    /// Shorthand for building an [`IndexError::Io`] with a path, operation label,
    /// and underlying [`std::io::Error`].
    pub fn io(path: impl Into<PathBuf>, operation: &'static str, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            operation,
            source,
        }
    }

    /// Shorthand for building an [`IndexError::SyncError`].
    pub fn sync(operation: &'static str, details: impl Into<String>) -> Self {
        Self::SyncError {
            operation,
            details: details.into(),
        }
    }
}
