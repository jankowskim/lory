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

/// Errors that can occur during index operations.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("index sync error: {0}")]
    SyncError(String),

    #[error("git error during index sync: {0}")]
    Git(#[from] crate::git::GitError),

    #[error("index I/O error: {0}")]
    Io(String),
}
