//! SQLite-backed index store for LoryAtom records.
//!
//! [`IndexStore`] owns a `rusqlite::Connection` and provides the full CRUD
//! surface for the local Lory index (spec Section 5.1). It manages:
//!
//! - **atoms** — core commit-level decision records
//! - **`atom_files`** — per-atom changed file paths (enables path-scoped queries)
//! - **constraints / rejections / directives** — structured trailer data
//! - **`test_records` / `related_commits` / extensions** — supplementary records
//! - **`sync_state`** — singleton row tracking the last indexed commit
//!
//! # Security
//!
//! **All SQL queries MUST use parameterized queries (rusqlite `?` placeholders).**
//! Never use string formatting/interpolation to build SQL. User-supplied paths
//! and commit hashes are passed directly from CLI arguments and MCP inputs.
//!
//! # Usage
//!
//! ```no_run
//! use std::path::Path;
//! use lory_core::index::store::IndexStore;
//!
//! let mut store = IndexStore::open_or_create(Path::new(".lory")).unwrap();
//! let count = store.atom_count().unwrap();
//! println!("Index contains {count} atoms");
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::OptionalExtension;

use crate::atom::{AtomSource, Author, Confidence, LoryAtom, Rejection, Reversibility, ScopeRisk};

/// Query result for constraint records joined with their parent atom metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintRecord {
    pub content: String,
    pub commit_hash: String,
    pub timestamp: String,
    pub confidence: Option<String>,
    /// Content hash for deduplication across atoms.
    pub content_hash: Option<String>,
}

/// Query result for rejection records joined with their parent atom metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectionRecord {
    pub alternative: String,
    pub reason: String,
    pub commit_hash: String,
    pub timestamp: String,
    /// Content hash for deduplication across atoms.
    pub content_hash: Option<String>,
}

/// Query result for directive records joined with their parent atom metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveRecord {
    pub content: String,
    pub commit_hash: String,
    pub timestamp: String,
    /// Content hash for deduplication across atoms.
    pub content_hash: Option<String>,
}

/// Query result for file coverage analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCoverageRow {
    pub file_path: String,
    pub atom_count: usize,
    pub latest_timestamp: String,
}

/// Sync state persisted as a singleton row in the `sync_state` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub last_commit: String,
    pub last_sync: String,
    pub total_atoms: usize,
    /// The commit `refs/notes/lory` pointed to when the index was synced,
    /// `""` if the ref did not exist. `None` means unknown: the row was
    /// written by a lory that did not record notes (before lory-zoz6), so a
    /// sync cannot tell which notes changed and rebuilds instead.
    pub notes_commit: Option<String>,
}

/// What [`IndexStore::apply_sync`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedSync {
    /// Atoms deleted for the `removed` commits.
    pub removed: usize,
    /// Added atoms that replaced an atom of the same commit.
    pub replaced: usize,
    /// Atoms in the index afterwards.
    pub total_atoms: usize,
}

// ── Schema SQL ───────────────────────────────────────────────────────────

/// SQL statements to create the full Lory index schema (migration v1).
///
/// See spec Section 5.1 for the complete schema definition.
const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS atoms (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    commit_hash     TEXT NOT NULL UNIQUE,
    timestamp       TEXT NOT NULL,
    author_name     TEXT NOT NULL,
    author_email    TEXT NOT NULL,
    intent          TEXT NOT NULL,
    body            TEXT,
    confidence      TEXT,
    scope_risk      TEXT,
    reversibility   TEXT,
    source          TEXT NOT NULL DEFAULT 'trailer',
    compacted_summary TEXT,  -- reserved for persistent compaction cache (currently computed at query time)
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS atom_files (
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    file_path   TEXT NOT NULL,
    PRIMARY KEY (atom_id, file_path)
);
CREATE INDEX IF NOT EXISTS idx_atom_files_path ON atom_files(file_path, atom_id);

CREATE TABLE IF NOT EXISTS constraints (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id       INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content       TEXT NOT NULL,
    content_hash  TEXT
);

CREATE TABLE IF NOT EXISTS rejections (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id       INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    alternative   TEXT NOT NULL,
    reason        TEXT NOT NULL DEFAULT '',
    content_hash  TEXT
);

CREATE TABLE IF NOT EXISTS directives (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id       INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content       TEXT NOT NULL,
    content_hash  TEXT
);

CREATE TABLE IF NOT EXISTS test_records (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content     TEXT NOT NULL,
    is_tested   BOOLEAN NOT NULL
);

CREATE TABLE IF NOT EXISTS related_commits (
    atom_id         INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    related_hash    TEXT NOT NULL,
    kind            TEXT NOT NULL DEFAULT 'relates-to',
    PRIMARY KEY (atom_id, related_hash)
);

CREATE TABLE IF NOT EXISTS extensions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    key         TEXT NOT NULL,
    value       TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_state (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    last_commit     TEXT NOT NULL,
    last_sync       TEXT NOT NULL,
    total_atoms     INTEGER NOT NULL DEFAULT 0,
    notes_commit    TEXT
);

-- Indices on atom_id for child table JOINs and load queries.
-- (atom_files and related_commits already have atom_id in their PKs.)
CREATE INDEX IF NOT EXISTS idx_constraints_atom_id ON constraints(atom_id);
CREATE INDEX IF NOT EXISTS idx_rejections_atom_id ON rejections(atom_id);
CREATE INDEX IF NOT EXISTS idx_directives_atom_id ON directives(atom_id);
CREATE INDEX IF NOT EXISTS idx_test_records_atom_id ON test_records(atom_id);
CREATE INDEX IF NOT EXISTS idx_extensions_atom_id ON extensions(atom_id);
CREATE INDEX IF NOT EXISTS idx_atoms_timestamp ON atoms(timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_constraints_content_hash ON constraints(content_hash);
CREATE INDEX IF NOT EXISTS idx_rejections_content_hash ON rejections(content_hash);
CREATE INDEX IF NOT EXISTS idx_directives_content_hash ON directives(content_hash);
";

/// All table names for DROP operations.
const ALL_TABLES: &[&str] = &[
    "extensions",
    "related_commits",
    "test_records",
    "directives",
    "rejections",
    "constraints",
    "atom_files",
    "sync_state",
    "atoms",
];

/// Assert that a string is a safe SQL identifier (ASCII alphanumeric + `_`,
/// non-empty, max 64 chars) before it is interpolated into a `format!()`
/// SQL template.
///
/// Used by migration and drop-and-rebuild paths that splice table / column
/// names into SQL — every other query uses `?` placeholders and `params!`
/// binding, but `ALTER TABLE`, `DROP TABLE`, and `PRAGMA table_info` take
/// identifiers as syntax rather than data, so they must be template-
/// interpolated. The code has always used compile-time string literals at
/// those call sites, but a future contributor plumbing a runtime value
/// in would silently enable SQL injection. This helper panics loudly if
/// anything non-identifier slips in (lory-xbhe).
///
/// Panics rather than returns Result because the only legitimate trigger
/// is a programmer bug; recovery would mean continuing with corrupt SQL.
fn assert_safe_sql_identifier(s: &str) {
    assert!(!s.is_empty(), "SQL identifier must not be empty");
    assert!(
        s.len() <= 64,
        "SQL identifier too long: {} bytes (limit 64)",
        s.len()
    );
    assert!(
        s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "SQL identifier {s:?} contains non-[A-Za-z0-9_] characters — potential injection"
    );
}

// ── IndexStore ───────────────────────────────────────────────────────────

/// SQLite-backed store for the local Lory index.
///
/// Owns a `rusqlite::Connection` opened in WAL mode with foreign keys
/// enabled. Created via [`IndexStore::open_or_create`] which runs
/// schema creation automatically.
pub struct IndexStore {
    conn: rusqlite::Connection,
}

/// Generate single-path, batch, and batch-grouped query methods for a record type.
///
/// Each record type (constraint, rejection, directive) needs three query
/// variants that differ only in columns, table name, and field mapping.
/// This macro eliminates the repetition.
macro_rules! record_query_methods {
    (
        $Record:ident,
        kind = $kind:expr,
        single = $single:ident,
        batch = $batch:ident,
        grouped = $grouped:ident,
        columns = $columns:expr,
        from_table = $from_table:expr,
        fields = { $($idx:expr => $field:ident),+ $(,)? }
    ) => {
        #[doc = concat!("Query ", $kind, "s that apply to files matching a path.")]
        pub fn $single(&self, path: &str) -> Result<Vec<$Record>, super::IndexError> {
            self.query_child_table(path, $columns, $from_table, |row| {
                Ok($Record { $($field: row.get($idx)?),+ })
            })
        }

        #[doc = concat!(
            "Query ", $kind,
            "s matching any of the given paths in a single SQL query."
        )]
        pub fn $batch(&self, paths: &[&str]) -> Result<Vec<$Record>, super::IndexError> {
            self.query_child_table_batch(paths, $columns, $from_table, |row| {
                Ok($Record { $($field: row.get($idx)?),+ })
            })
        }

        #[doc = concat!(
            "Like [`Self::", stringify!($batch),
            "`] but returns `(file_path, record)` pairs."
        )]
        pub fn $grouped(
            &self,
            paths: &[&str],
        ) -> Result<Vec<(String, $Record)>, super::IndexError> {
            self.query_child_table_batch_grouped(paths, $columns, $from_table, |row, offset| {
                Ok($Record { $($field: row.get(offset + $idx)?),+ })
            })
        }
    };
}

/// Guard the path where index.db lives against symlink attacks without
/// racing concurrent creators. Three outcomes:
///
/// 1. The file already exists and is a regular file → return Ok, caller
///    opens it with rusqlite.
/// 2. The file exists and is a symlink → return Err (refused).
/// 3. The file does not exist → atomically create it with `create_new +
///    O_NOFOLLOW` (on unix) so a racing symlink swap can't redirect the
///    file we're about to hand to SQLite.
///
/// The `create_new` path can lose a race against another process also
/// trying to create the same file — cargo test parallelism routinely
/// triggers this when multiple test threads spawn lory-mcp against the
/// same repository. If `create_new` returns `AlreadyExists`, re-run
/// `symlink_metadata` and fall through to the regular-file branch
/// instead of propagating the error. This keeps the symlink refusal
/// semantics intact (the race winner's file is still subject to the
/// regular-file check) while letting legitimate concurrent opens
/// succeed.
fn check_or_create_index_db(db_path: &Path) -> Result<(), super::IndexError> {
    loop {
        match std::fs::symlink_metadata(db_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(super::IndexError::sync(
                        "open_or_create",
                        format!(
                            "refusing to open index.db through a symlink at {}",
                            db_path.display()
                        ),
                    ));
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // First-time creation — atomically create with
                // O_CREAT|O_EXCL|O_NOFOLLOW on unix so a racing symlink
                // cannot redirect the newly-created file.
                #[cfg(unix)]
                let create_result = {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(db_path)
                };
                #[cfg(not(unix))]
                let create_result = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(db_path);

                match create_result {
                    Ok(_) => {
                        // On unix the `O_NOFOLLOW` flag in the create call
                        // makes this branch reachable only when the new
                        // file is a regular file. On non-unix there is no
                        // equivalent create-time flag, so re-stat the
                        // path we just created and reject if it turned
                        // out to be a symlink / reparse point — that
                        // would mean we raced a concurrent actor who
                        // managed to slip one in between our first stat
                        // and `create_new`, and SQLite would otherwise
                        // write through it to the attacker's target.
                        #[cfg(not(unix))]
                        {
                            match std::fs::symlink_metadata(db_path) {
                                Ok(m) if m.file_type().is_symlink() => {
                                    // Best-effort cleanup; if removal
                                    // fails we still refuse to open it.
                                    let _ = std::fs::remove_file(db_path);
                                    return Err(super::IndexError::sync(
                                        "create_index_db_exclusive",
                                        format!(
                                            "racing symlink detected at {} after create; refusing to open",
                                            db_path.display()
                                        ),
                                    ));
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    return Err(super::IndexError::io(
                                        db_path,
                                        "verify_index_db",
                                        e,
                                    ));
                                }
                            }
                        }
                        return Ok(());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Another process won the race. Loop back and
                        // re-stat — the next iteration hits the Ok(meta)
                        // branch and verifies the winner's file is a
                        // regular file.
                        continue;
                    }
                    Err(e) => {
                        return Err(super::IndexError::io(
                            db_path,
                            "create_index_db_exclusive",
                            e,
                        ));
                    }
                }
            }
            Err(e) => return Err(super::IndexError::io(db_path, "stat_index_db", e)),
        }
    }
}

impl IndexStore {
    /// Path of the index database that [`open_or_create`](Self::open_or_create)
    /// opens in `lory_dir`.
    pub(crate) fn db_path(lory_dir: &Path) -> PathBuf {
        lory_dir.join("index.db")
    }

    /// Open (or create) the SQLite index database at `lory_dir/index.db`.
    ///
    /// Creates the `.lory/` directory if it doesn't exist. Runs schema
    /// creation with `CREATE TABLE IF NOT EXISTS` on every open (idempotent).
    ///
    /// # TOCTOU (lory-kctp)
    ///
    /// There is a minor time-of-check / time-of-use window between the
    /// `create_dir_all` call and the subsequent `Connection::open`. A
    /// concurrent actor could, between those two syscalls:
    ///
    /// - Remove `.lory/` and replace it with a symlink pointing elsewhere,
    ///   causing `index.db` to be created at an attacker-chosen location.
    /// - Pre-create `index.db` as a symlink to `/etc/passwd` or similar,
    ///   causing SQLite to write into a privileged file (only exploitable
    ///   if the lory process runs with higher privileges than the attacker).
    ///
    /// This is **acceptable for single-user CLI/MCP use** where the
    /// process runs as the same user that owns the repository working
    /// tree. If lory is ever deployed in a multi-user or privilege-
    /// separated context (e.g. a shared CI runner, a privileged daemon),
    /// the mitigation path is:
    ///
    /// 1. Use `open_file` with `O_CREAT | O_EXCL | O_NOFOLLOW` flags to
    ///    atomically create `index.db` and refuse to follow symlinks
    ///    (`std::os::unix::fs::OpenOptionsExt::custom_flags`).
    /// 2. Verify the parent directory's ownership and permissions
    ///    (`std::fs::metadata(lory_dir).permissions()`) match the current
    ///    user before touching its contents.
    /// 3. Lock the parent directory with an advisory `flock` during
    ///    open to serialize concurrent opens from the same process group.
    ///
    /// None of those mitigations are implemented today — if you need
    /// them, file a bead and cite this comment.
    ///
    /// The connection is configured with:
    /// - `PRAGMA journal_mode = WAL` (concurrent readers)
    /// - `PRAGMA foreign_keys = ON` (enforce FK constraints)
    /// - `PRAGMA synchronous = NORMAL` (faster writes, safe with WAL)
    /// - `PRAGMA busy_timeout = 5000` (5s retry on lock contention)
    pub fn open_or_create(lory_dir: &Path) -> Result<Self, super::IndexError> {
        std::fs::create_dir_all(lory_dir)
            .map_err(|e| super::IndexError::io(lory_dir, "create_dir_all", e))?;

        // Refuse to follow symlinks on either `.lory/` itself or the
        // index.db file inside it: between `create_dir_all` and SQLite's
        // `Connection::open`, a concurrent actor could swap either target
        // for a symlink pointing at a privileged file. For an attacker
        // running as the same user as lory this is a non-issue, but
        // shared CI runners, privilege-separated daemons, and any
        // "lory runs as elevated user" deployment need the hard check.
        let lory_meta = std::fs::symlink_metadata(lory_dir)
            .map_err(|e| super::IndexError::io(lory_dir, "stat_lory_dir", e))?;
        if lory_meta.file_type().is_symlink() {
            return Err(super::IndexError::sync(
                "open_or_create",
                format!(
                    "refusing to follow symlink at {}: the .lory directory must be a real directory",
                    lory_dir.display()
                ),
            ));
        }

        let db_path = Self::db_path(lory_dir);
        check_or_create_index_db(&db_path)?;

        let conn = rusqlite::Connection::open(&db_path)?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;

        conn.execute_batch(SCHEMA_SQL)?;
        Self::run_migrations(&conn)?;

        Ok(Self { conn })
    }

    /// Open an in-memory index (no file on disk).
    ///
    /// Useful for `--no-index` mode where we scan git into a transient store
    /// that is discarded when the process exits.
    pub fn open_in_memory() -> Result<Self, super::IndexError> {
        let conn = rusqlite::Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Self::run_migrations(&conn)?;
        Ok(Self { conn })
    }

    /// Run the full chain of schema migrations in order.
    ///
    /// Called from both [`open_or_create`](Self::open_or_create) and
    /// [`open_in_memory`](Self::open_in_memory) so that adding a new
    /// migration is a single-call-site change. Previously both constructors
    /// invoked the migration methods inline, and adding a migration while
    /// forgetting one site silently produced a schema mismatch between the
    /// persistent and in-memory indexes that only surfaced at query time.
    fn run_migrations(conn: &rusqlite::Connection) -> Result<(), super::IndexError> {
        Self::migrate_related_commits_kind(conn)?;
        Self::migrate_content_hash(conn)?;
        Self::migrate_compacted_summary(conn)?;
        Self::migrate_sync_state_notes_commit(conn)?;
        Ok(())
    }

    /// Add `kind` column to `related_commits` if it doesn't exist (migration).
    fn migrate_related_commits_kind(conn: &rusqlite::Connection) -> Result<(), super::IndexError> {
        let has_kind = conn
            .prepare("PRAGMA table_info(related_commits)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .any(|col| col.as_deref() == Ok("kind"));
        if !has_kind {
            conn.execute_batch(
                "ALTER TABLE related_commits ADD COLUMN kind TEXT NOT NULL DEFAULT 'relates-to';",
            )?;
        }
        Ok(())
    }

    /// Add `content_hash` column to constraints, rejections, and directives
    /// tables if they don't already exist (migration for dedup support).
    fn migrate_content_hash(conn: &rusqlite::Connection) -> Result<(), super::IndexError> {
        // SAFETY: The `table` and `col` values interpolated below are
        // compile-time string literals defined in this function. No user
        // input touches these `format!()` calls — the strings are part of
        // the schema migration, not runtime data. Do NOT imitate this
        // pattern with any value sourced from the CLI, MCP, or SQL rows;
        // use `?` placeholders and bind via `params![]` instead.
        //
        // Defense-in-depth: `assert_safe_sql_identifier` panics if any
        // value drifts to contain non-identifier characters (e.g. if a
        // future contributor plumbs a runtime value into the tuple).
        // Runtime panic over silent SQL injection (lory-xbhe).
        for (table, col) in [
            ("constraints", "content_hash"),
            ("rejections", "content_hash"),
            ("directives", "content_hash"),
        ] {
            assert_safe_sql_identifier(table);
            assert_safe_sql_identifier(col);
            let has_col = conn
                .prepare(&format!("PRAGMA table_info({table})"))?
                .query_map([], |row| row.get::<_, String>(1))?
                .any(|c| c.as_deref() == Ok(col));
            if !has_col {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} TEXT;"))?;
            }
            // Create index (idempotent) after ensuring column exists
            conn.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS idx_{table}_{col} ON {table}({col});"
            ))?;
        }
        Ok(())
    }

    /// Add `compacted_summary` column to the `atoms` table if it doesn't
    /// already exist (migration for stale atom compaction, lory-e18j).
    fn migrate_compacted_summary(conn: &rusqlite::Connection) -> Result<(), super::IndexError> {
        let has_col = conn
            .prepare("PRAGMA table_info(atoms)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .any(|c| c.as_deref() == Ok("compacted_summary"));
        if !has_col {
            conn.execute_batch("ALTER TABLE atoms ADD COLUMN compacted_summary TEXT;")?;
        }
        Ok(())
    }

    /// Add `notes_commit` to `sync_state` if it doesn't exist (lory-zoz6).
    ///
    /// Existing rows get NULL, which [`SyncState::notes_commit`] reads as
    /// unknown, so the next sync rebuilds the index once.
    fn migrate_sync_state_notes_commit(
        conn: &rusqlite::Connection,
    ) -> Result<(), super::IndexError> {
        let has_col = conn
            .prepare("PRAGMA table_info(sync_state)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .any(|c| c.as_deref() == Ok("notes_commit"));
        if !has_col {
            conn.execute_batch("ALTER TABLE sync_state ADD COLUMN notes_commit TEXT;")?;
        }
        Ok(())
    }

    /// Insert a single [`LoryAtom`] into the index.
    ///
    /// If a row with the same `commit_hash` already exists, this is a
    /// no-op (INSERT OR IGNORE).
    pub fn insert_atom(&mut self, atom: &LoryAtom) -> Result<(), super::IndexError> {
        let tx = self.conn.transaction()?;
        Self::insert_atom_in_tx(&tx, atom)?;
        tx.commit()?;
        Ok(())
    }

    /// Bulk-insert multiple [`LoryAtom`] records in a single transaction.
    ///
    /// Atoms whose `commit_hash` already exists are silently skipped.
    pub fn insert_atoms(&mut self, atoms: &[LoryAtom]) -> Result<(), super::IndexError> {
        let tx = self.conn.transaction()?;
        for atom in atoms {
            Self::insert_atom_in_tx(&tx, atom)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Move the index to a new sync state in a single transaction: delete
    /// the atoms of the `removed` commits, insert `added`, and record
    /// `state` with `total_atoms` set to the resulting atom count.
    ///
    /// An added atom replaces the atom already indexed for its commit, so a
    /// commit whose note changed can be read again (lory-zoz6). `removed`
    /// and the commits of `added` are expected to be disjoint. Deleting an
    /// atom cascades to its files, constraints, rejections and other child
    /// rows (lory-mzs6).
    pub fn apply_sync(
        &mut self,
        removed: &[String],
        added: &[LoryAtom],
        state: &SyncState,
    ) -> Result<AppliedSync, super::IndexError> {
        let tx = self.conn.transaction()?;
        let mut deleted = 0;
        for chunk in removed.chunks(Self::BATCH_CHUNK_SIZE) {
            // Only `?` placeholders are interpolated; the hashes are bound.
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            deleted += tx.execute(
                &format!("DELETE FROM atoms WHERE commit_hash IN ({placeholders})"),
                rusqlite::params_from_iter(chunk),
            )?;
        }
        let mut replaced = 0;
        {
            let mut delete_one = tx.prepare_cached("DELETE FROM atoms WHERE commit_hash = ?1")?;
            for atom in added {
                replaced += delete_one.execute([&atom.commit_hash])?;
                Self::insert_atom_in_tx(&tx, atom)?;
            }
        }
        let total: i64 = tx.query_row("SELECT COUNT(*) FROM atoms", [], |row| row.get(0))?;
        Self::write_sync_state(
            &tx,
            &SyncState {
                total_atoms: usize_from_i64(total),
                ..state.clone()
            },
        )?;
        tx.commit()?;
        Ok(AppliedSync {
            removed: deleted,
            replaced,
            total_atoms: usize_from_i64(total),
        })
    }

    /// Delete every atom, keeping the schema and the sync state.
    ///
    /// Used by a full scan, which indexes HEAD's history exactly and so must
    /// not keep atoms an earlier sync left behind (lory-mzs6).
    pub fn clear_atoms(&mut self) -> Result<(), super::IndexError> {
        self.conn.execute("DELETE FROM atoms", [])?;
        Ok(())
    }

    /// Version of the sync semantics this index was built with, stored in
    /// SQLite's `PRAGMA user_version`. Indexes written before lory-mzs6
    /// report 0.
    pub fn sync_version(&self) -> Result<u32, super::IndexError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// Record the sync semantics this index was built with. See
    /// [`sync_version`](Self::sync_version).
    pub fn set_sync_version(&mut self, version: u32) -> Result<(), super::IndexError> {
        // PRAGMA takes no bound parameters; `version` is an integer.
        self.conn
            .execute_batch(&format!("PRAGMA user_version = {version};"))?;
        Ok(())
    }

    /// Read the current sync state from the `sync_state` singleton row.
    ///
    /// Returns `Ok(None)` if no sync has ever been performed.
    pub fn get_sync_state(&self) -> Result<Option<SyncState>, super::IndexError> {
        let result = self
            .conn
            .query_row(
                "SELECT last_commit, last_sync, total_atoms, notes_commit
                 FROM sync_state WHERE id = 1",
                [],
                |row| {
                    Ok(SyncState {
                        last_commit: row.get(0)?,
                        last_sync: row.get(1)?,
                        total_atoms: usize_from_i64(row.get::<_, i64>(2)?),
                        notes_commit: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(result)
    }

    /// Update (upsert) the sync state after a successful index operation.
    pub fn update_sync_state(&mut self, state: &SyncState) -> Result<(), super::IndexError> {
        Self::write_sync_state(&self.conn, state)
    }

    /// Upsert the `sync_state` row on `conn`, which may be a transaction.
    fn write_sync_state(
        conn: &rusqlite::Connection,
        state: &SyncState,
    ) -> Result<(), super::IndexError> {
        conn.execute(
            "INSERT OR REPLACE INTO sync_state (id, last_commit, last_sync, total_atoms, notes_commit)
             VALUES (1, ?1, ?2, ?3, ?4)",
            (
                &state.last_commit,
                &state.last_sync,
                i64_from_usize(state.total_atoms),
                &state.notes_commit,
            ),
        )?;
        Ok(())
    }

    /// Query all atoms whose changed files match a path.
    ///
    /// Path matching uses component-boundary semantics:
    /// - `"src/auth/"` — files under the `src/auth/` directory
    /// - `"src/auth"` — same (trailing `/` is implicit for directories)
    /// - `"src/auth/mod.rs"` — exact file match
    ///
    /// This ensures `"src/auth"` never matches `"src/authorize.rs"`.
    /// Results are ordered by `timestamp DESC` (newest first).
    ///
    /// `limit` is optional — when `Some(n)`, a SQL `LIMIT n` is applied
    /// at the DB boundary so callers with an upper bound (e.g. stale
    /// detection's `DEFAULT_MAX_STALE_ATOMS`) don't materialise the full
    /// result set in memory before truncating (lory-un3 DoS mitigation).
    /// `None` means "no SQL-level cap"; the caller is responsible for
    /// its own bounds.
    pub fn query_by_path(
        &self,
        path: &str,
        limit: Option<usize>,
    ) -> Result<Vec<LoryAtom>, super::IndexError> {
        let atom_rows = self.query_atom_rows_by_path(path, limit)?;
        self.load_full_atoms_batch(&atom_rows)
    }

    /// Build a WHERE clause and bind it for a path query.
    fn query_atom_rows_by_path(
        &self,
        path: &str,
        limit: Option<usize>,
    ) -> Result<Vec<AtomRow>, super::IndexError> {
        let (where_clause, params) = path_where_clause(path);
        // LIMIT is rendered as a literal rather than a bound parameter
        // because SQLite will happily accept it that way and
        // `prepare_cached` keys on the SQL text — binding the limit
        // would otherwise defeat caching for every distinct cap value.
        // Safety: `limit` is a `usize` from trusted Rust code, never
        // user-controlled input.
        let limit_sql = match limit {
            Some(n) => format!(" LIMIT {n}"),
            None => String::new(),
        };
        let sql = format!(
            "SELECT DISTINCT a.id, a.commit_hash, a.timestamp, a.author_name,
                    a.author_email, a.intent, a.body, a.confidence, a.scope_risk,
                    a.reversibility, a.source
             FROM atoms a
             JOIN atom_files af ON a.id = af.atom_id
             WHERE {where_clause}
             ORDER BY a.timestamp DESC{limit_sql}"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            params.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(param_refs.as_slice(), Self::map_atom_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn map_atom_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AtomRow> {
        Ok(AtomRow {
            id: row.get(0)?,
            commit_hash: row.get(1)?,
            timestamp: row.get(2)?,
            author_name: row.get(3)?,
            author_email: row.get(4)?,
            intent: row.get(5)?,
            body: row.get(6)?,
            confidence: row.get(7)?,
            scope_risk: row.get(8)?,
            reversibility: row.get(9)?,
            source: row.get(10)?,
        })
    }

    /// Retrieve all atoms in the index, ordered by `timestamp DESC`.
    ///
    /// Used by stale detection when no path filter is specified.
    /// When `limit` is `Some(n)`, at most `n` rows are returned.
    pub fn all_atoms(&self, limit: Option<usize>) -> Result<Vec<LoryAtom>, super::IndexError> {
        let sql = if limit.is_some() {
            "SELECT id, commit_hash, timestamp, author_name,
                          author_email, intent, body, confidence, scope_risk,
                          reversibility, source
                   FROM atoms
                   ORDER BY timestamp DESC
                   LIMIT ?"
        } else {
            "SELECT id, commit_hash, timestamp, author_name,
                          author_email, intent, body, confidence, scope_risk,
                          reversibility, source
                   FROM atoms
                   ORDER BY timestamp DESC"
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = if let Some(n) = limit {
            stmt.query_map([i64_from_usize(n)], Self::map_atom_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], Self::map_atom_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        self.load_full_atoms_batch(&rows)
    }

    /// Run a path-scoped query against a child table (constraints, rejections, directives).
    ///
    /// The `from_table` string includes the alias (e.g. `"constraints c"`).
    /// The table/column names are compile-time constants from our own schema,
    /// so string formatting is safe here.
    fn query_child_table<T, F>(
        &self,
        path: &str,
        select_columns: &str,
        from_table: &str,
        map_row: F,
    ) -> Result<Vec<T>, super::IndexError>
    where
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        let alias = from_table.split_whitespace().last().unwrap_or(from_table);
        let (where_clause, params) = path_where_clause(path);
        let sql = format!(
            "SELECT DISTINCT {select_columns}
             FROM {from_table}
             JOIN atoms a ON {alias}.atom_id = a.id
             JOIN atom_files af ON a.id = af.atom_id
             WHERE {where_clause}
             ORDER BY a.timestamp DESC"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            params.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let records = stmt
            .query_map(param_refs.as_slice(), map_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }

    /// Batch variant of [`Self::query_child_table`] for multiple paths.
    ///
    /// Includes the empty-check and `MAX_BATCH_PATHS` validation.
    fn query_child_table_batch<T, F>(
        &self,
        paths: &[&str],
        select_columns: &str,
        from_table: &str,
        map_row: F,
    ) -> Result<Vec<T>, super::IndexError>
    where
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.len() > MAX_BATCH_PATHS {
            return Err(super::IndexError::sync(
                "batch_query",
                format!(
                    "batch query limited to {} paths, got {}",
                    MAX_BATCH_PATHS,
                    paths.len()
                ),
            ));
        }
        let alias = from_table.split_whitespace().last().unwrap_or(from_table);
        let (where_clause, params) = path_where_clause_batch(paths);
        let sql = format!(
            "SELECT DISTINCT {select_columns}
             FROM {from_table}
             JOIN atoms a ON {alias}.atom_id = a.id
             JOIN atom_files af ON a.id = af.atom_id
             WHERE {where_clause}
             ORDER BY a.timestamp DESC"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> = params
            .iter()
            .map(|p| p as &dyn rusqlite::types::ToSql)
            .collect();
        let records = stmt
            .query_map(param_refs.as_slice(), map_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }

    /// Like [`query_child_table_batch`] but includes `af.file_path` in each
    /// result, returning `(file_path, T)` pairs.  This allows the caller to
    /// group results by the file they matched against.
    fn query_child_table_batch_grouped<T, F>(
        &self,
        paths: &[&str],
        select_columns: &str,
        from_table: &str,
        mut map_row: F,
    ) -> Result<Vec<(String, T)>, super::IndexError>
    where
        F: FnMut(&rusqlite::Row<'_>, usize) -> rusqlite::Result<T>,
    {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.len() > MAX_BATCH_PATHS {
            return Err(super::IndexError::sync(
                "batch_query_grouped",
                format!(
                    "batch query limited to {} paths, got {}",
                    MAX_BATCH_PATHS,
                    paths.len()
                ),
            ));
        }
        let alias = from_table.split_whitespace().last().unwrap_or(from_table);
        let (where_clause, params) = path_where_clause_batch(paths);
        let sql = format!(
            "SELECT DISTINCT af.file_path, {select_columns}
             FROM {from_table}
             JOIN atoms a ON {alias}.atom_id = a.id
             JOIN atom_files af ON a.id = af.atom_id
             WHERE {where_clause}
             ORDER BY a.timestamp DESC"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> = params
            .iter()
            .map(|p| p as &dyn rusqlite::types::ToSql)
            .collect();
        let records = stmt
            .query_map(param_refs.as_slice(), |row| {
                let file_path: String = row.get(0)?;
                let record = map_row(row, 1)?;
                Ok((file_path, record))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }

    // ── Record query methods ──────────────────────────────────────────
    //
    // Generated by `record_query_methods!` to eliminate repetition across
    // record types × query variants (single / batch / batch_grouped).

    record_query_methods! {
        ConstraintRecord,
        kind = "constraint",
        single = query_constraints,
        batch = query_constraints_batch,
        grouped = query_constraints_batch_grouped,
        columns = "c.content, a.commit_hash, a.timestamp, a.confidence, c.content_hash",
        from_table = "constraints c",
        fields = { 0 => content, 1 => commit_hash, 2 => timestamp, 3 => confidence, 4 => content_hash }
    }

    record_query_methods! {
        RejectionRecord,
        kind = "rejection",
        single = query_rejections,
        batch = query_rejections_batch,
        grouped = query_rejections_batch_grouped,
        columns = "r.alternative, r.reason, a.commit_hash, a.timestamp, r.content_hash",
        from_table = "rejections r",
        fields = { 0 => alternative, 1 => reason, 2 => commit_hash, 3 => timestamp, 4 => content_hash }
    }

    record_query_methods! {
        DirectiveRecord,
        kind = "directive",
        single = query_directives,
        batch = query_directives_batch,
        grouped = query_directives_batch_grouped,
        columns = "d.content, a.commit_hash, a.timestamp, d.content_hash",
        from_table = "directives d",
        fields = { 0 => content, 1 => commit_hash, 2 => timestamp, 3 => content_hash }
    }

    /// Return the total number of atoms in the index.
    pub fn atom_count(&self) -> Result<usize, super::IndexError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM atoms", [], |row| row.get(0))?;
        Ok(usize_from_i64(count))
    }

    /// Query file coverage: for each file under `path`, return the number
    /// of atoms and the most recent atom timestamp.
    ///
    /// Uses the same component-boundary matching as [`IndexStore::query_by_path`].
    pub fn query_file_coverage(
        &self,
        path: &str,
    ) -> Result<Vec<FileCoverageRow>, super::IndexError> {
        let (where_clause, params) = path_where_clause(path);
        let sql = format!(
            "SELECT af.file_path, COUNT(DISTINCT a.id) as atom_count,
                    MAX(a.timestamp) as latest
             FROM atom_files af
             JOIN atoms a ON af.atom_id = a.id
             WHERE {where_clause}
             GROUP BY af.file_path
             ORDER BY af.file_path"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            params.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| {
                Ok(FileCoverageRow {
                    file_path: row.get(0)?,
                    atom_count: usize_from_i64(row.get::<_, i64>(1)?),
                    latest_timestamp: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Drop all tables and rebuild from scratch.
    pub fn drop_and_rebuild(&mut self) -> Result<(), super::IndexError> {
        // Drop indices first, then tables in FK-safe order.
        self.conn.execute_batch(
            "DROP INDEX IF EXISTS idx_atom_files_path;
             DROP INDEX IF EXISTS idx_constraints_atom_id;
             DROP INDEX IF EXISTS idx_rejections_atom_id;
             DROP INDEX IF EXISTS idx_directives_atom_id;
             DROP INDEX IF EXISTS idx_test_records_atom_id;
             DROP INDEX IF EXISTS idx_extensions_atom_id;",
        )?;
        // SAFETY: `table` is drawn from ALL_TABLES, a compile-time `&[&str]`
        // of hand-written table names. No user input ever reaches this
        // `format!()`. Never pass a runtime-derived value (CLI argument,
        // MCP payload, SQL row) through this code path — use `?` bindings
        // and `params![]` for any value that is not a compile-time literal.
        for table in ALL_TABLES {
            assert_safe_sql_identifier(table);
            self.conn
                .execute_batch(&format!("DROP TABLE IF EXISTS {table};"))?;
        }
        self.conn.execute_batch(SCHEMA_SQL)?;
        Ok(())
    }

    // ── Internal helpers ─────────────────────────────────────────────

    /// Insert a single atom within an existing transaction.
    fn insert_atom_in_tx(
        tx: &rusqlite::Transaction<'_>,
        atom: &LoryAtom,
    ) -> Result<(), super::IndexError> {
        let timestamp = crate::time::to_rfc3339(atom.timestamp);
        let confidence = atom.confidence.map(|c| c.to_string());
        let scope_risk = atom.scope_risk.map(|s| s.to_string());
        let reversibility = atom.reversibility.map(|r| r.to_string());
        let source = atom.source.as_sql_str();

        // INSERT OR IGNORE: skip duplicates silently.
        let changed = tx.execute(
            "INSERT OR IGNORE INTO atoms
                (commit_hash, timestamp, author_name, author_email, intent,
                 body, confidence, scope_risk, reversibility, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            (
                &atom.commit_hash,
                &timestamp,
                &atom.author.name,
                &atom.author.email,
                &atom.intent,
                &atom.body,
                &confidence,
                &scope_risk,
                &reversibility,
                source,
            ),
        )?;

        // If the row already existed, skip all child inserts.
        if changed == 0 {
            return Ok(());
        }

        let atom_id = tx.last_insert_rowid();

        // atom_files
        for file in &atom.files_changed {
            tx.execute(
                "INSERT INTO atom_files (atom_id, file_path) VALUES (?1, ?2)",
                (atom_id, file.to_string_lossy().as_ref()),
            )?;
        }

        // constraints
        for content in &atom.constraints {
            let hash = compute_content_hash("constraint", content);
            tx.execute(
                "INSERT INTO constraints (atom_id, content, content_hash) VALUES (?1, ?2, ?3)",
                (atom_id, content, &hash),
            )?;
        }

        // rejections
        for rej in &atom.rejected {
            let hash =
                compute_content_hash("rejection", &format!("{}\0{}", rej.alternative, rej.reason));
            tx.execute(
                "INSERT INTO rejections (atom_id, alternative, reason, content_hash) VALUES (?1, ?2, ?3, ?4)",
                (atom_id, &rej.alternative, &rej.reason, &hash),
            )?;
        }

        // directives
        for content in &atom.directives {
            let hash = compute_content_hash("directive", content);
            tx.execute(
                "INSERT INTO directives (atom_id, content, content_hash) VALUES (?1, ?2, ?3)",
                (atom_id, content, &hash),
            )?;
        }

        // test_records (tested)
        for content in &atom.tested {
            tx.execute(
                "INSERT INTO test_records (atom_id, content, is_tested) VALUES (?1, ?2, 1)",
                (atom_id, content),
            )?;
        }

        // test_records (not_tested)
        for content in &atom.not_tested {
            tx.execute(
                "INSERT INTO test_records (atom_id, content, is_tested) VALUES (?1, ?2, 0)",
                (atom_id, content),
            )?;
        }

        // related_commits
        for rel in &atom.related {
            tx.execute(
                "INSERT OR IGNORE INTO related_commits (atom_id, related_hash, kind) VALUES (?1, ?2, ?3)",
                (atom_id, &rel.commit_hash, rel.kind.to_string()),
            )?;
        }

        // extensions
        for (key, value) in &atom.extensions {
            tx.execute(
                "INSERT INTO extensions (atom_id, key, value) VALUES (?1, ?2, ?3)",
                (atom_id, key, value),
            )?;
        }

        Ok(())
    }

    /// Assemble a `LoryAtom` from an `AtomRow` and its pre-loaded child data.
    ///
    /// Returns `None` when the stored `row.timestamp` is not valid RFC 3339.
    /// Callers must use `filter_map` and drop corrupted rows rather than
    /// surfacing them with a sentinel time — the previous implementation
    /// substituted `UNIX_EPOCH`, which silently corrupted recency scoring
    /// (a 1970 atom has the maximum staleness signal in every heuristic),
    /// stale detection, and result ordering, with no user-visible signal
    /// beyond a tracing::warn. Logging at error level so operators see the
    /// corruption even under default log filters.
    fn atom_row_to_atom(row: &AtomRow, children: AtomRowChildren) -> Option<LoryAtom> {
        let AtomRowChildren {
            files,
            constraints,
            rejections,
            directives,
            tested,
            not_tested,
            related,
            extensions,
        } = children;

        let timestamp = match crate::time::parse_rfc3339(&row.timestamp) {
            Ok(ts) => ts,
            Err(e) => {
                tracing::error!(
                    timestamp = %row.timestamp,
                    commit = %row.commit_hash,
                    error = %e,
                    "index contains invalid RFC 3339 timestamp; dropping atom from query results",
                );
                return None;
            }
        };

        let confidence = row.confidence.as_deref().and_then(|s| {
            Confidence::from_str(s)
                .map_err(|e| {
                    tracing::warn!(value = s, "ignoring invalid confidence in index: {e}");
                })
                .ok()
        });
        let scope_risk = row.scope_risk.as_deref().and_then(|s| {
            ScopeRisk::from_str(s)
                .map_err(|e| {
                    tracing::warn!(value = s, "ignoring invalid scope_risk in index: {e}");
                })
                .ok()
        });
        let reversibility = row.reversibility.as_deref().and_then(|s| {
            Reversibility::from_str(s)
                .map_err(|e| {
                    tracing::warn!(value = s, "ignoring invalid reversibility in index: {e}");
                })
                .ok()
        });
        let source = AtomSource::from_sql_str(&row.source).unwrap_or_else(|| {
            tracing::warn!(value = %row.source, "unknown atom source in index, defaulting to Trailer");
            AtomSource::Trailer
        });

        Some(LoryAtom {
            commit_hash: row.commit_hash.clone(),
            timestamp,
            author: Author {
                name: row.author_name.clone(),
                email: row.author_email.clone(),
            },
            files_changed: files,
            intent: row.intent.clone(),
            body: row.body.clone(),
            constraints,
            rejected: rejections,
            confidence,
            scope_risk,
            reversibility,
            directives,
            tested,
            not_tested,
            related,
            extensions,
            source,
        })
    }

    /// Load full `LoryAtom`s for a batch of `AtomRow`s using only 8 queries total.
    ///
    /// This avoids the N+1 query pattern where `load_full_atom` issues 8 queries
    /// per atom. Instead, each child table is queried once with
    /// `WHERE atom_id IN (...)`. Results are returned in the same order as the
    /// input rows. When the batch contains more than 500 IDs, queries are chunked
    /// to stay within SQLite's parameter limit.
    fn load_full_atoms_batch(&self, rows: &[AtomRow]) -> Result<Vec<LoryAtom>, super::IndexError> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let atom_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();

        let mut files_map = self.load_files_batch(&atom_ids)?;
        let mut constraints_map = self.load_strings_batch(&atom_ids, "constraints", "content")?;
        let mut rejections_map = self.load_rejections_batch(&atom_ids)?;
        let mut directives_map = self.load_strings_batch(&atom_ids, "directives", "content")?;
        let mut tested_map = self.load_test_records_batch(&atom_ids, true)?;
        let mut not_tested_map = self.load_test_records_batch(&atom_ids, false)?;
        let mut related_map = self.load_related_batch(&atom_ids)?;
        let mut extensions_map = self.load_extensions_batch(&atom_ids)?;

        let atoms = rows
            .iter()
            .filter_map(|row| {
                Self::atom_row_to_atom(
                    row,
                    AtomRowChildren {
                        files: files_map.remove(&row.id).unwrap_or_default(),
                        constraints: constraints_map.remove(&row.id).unwrap_or_default(),
                        rejections: rejections_map.remove(&row.id).unwrap_or_default(),
                        directives: directives_map.remove(&row.id).unwrap_or_default(),
                        tested: tested_map.remove(&row.id).unwrap_or_default(),
                        not_tested: not_tested_map.remove(&row.id).unwrap_or_default(),
                        related: related_map.remove(&row.id).unwrap_or_default(),
                        extensions: extensions_map.remove(&row.id).unwrap_or_default(),
                    },
                )
            })
            .collect();

        Ok(atoms)
    }

    // ── Batch helpers (used by load_full_atoms_batch) ──────────────────────

    /// Maximum number of IDs per `IN (...)` clause to stay within
    /// SQLite's bound-parameter limit.
    ///
    /// Derived from `SQLITE_MAX_VARIABLE_NUMBER` divided by a safety
    /// factor that accounts for the surrounding query's other bound
    /// parameters (see [`MAX_BATCH_PATHS`] for the same accounting at
    /// the path-query layer). 500 IDs × 1 param each = 500, well under
    /// the 32766 default cap (lory-nqr8).
    const BATCH_CHUNK_SIZE: usize = SQLITE_MAX_VARIABLES / 64;

    fn load_files_batch(
        &self,
        atom_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<PathBuf>>, super::IndexError> {
        let mut map: HashMap<i64, Vec<PathBuf>> = HashMap::new();
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT atom_id, file_path FROM atom_files WHERE atom_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    let id: i64 = row.get(0)?;
                    let p: String = row.get(1)?;
                    Ok((id, PathBuf::from(p)))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, path) in rows {
                map.entry(id).or_default().push(path);
            }
        }
        Ok(map)
    }

    fn load_strings_batch(
        &self,
        atom_ids: &[i64],
        table: &str,
        column: &str,
    ) -> Result<HashMap<i64, Vec<String>>, super::IndexError> {
        // table and column are compile-time constants, not user input.
        let mut map: HashMap<i64, Vec<String>> = HashMap::new();
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql =
                format!("SELECT atom_id, {column} FROM {table} WHERE atom_id IN ({placeholders})");
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    let id: i64 = row.get(0)?;
                    let val: String = row.get(1)?;
                    Ok((id, val))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, val) in rows {
                map.entry(id).or_default().push(val);
            }
        }
        Ok(map)
    }

    fn load_rejections_batch(
        &self,
        atom_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<Rejection>>, super::IndexError> {
        let mut map: HashMap<i64, Vec<Rejection>> = HashMap::new();
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT atom_id, alternative, reason FROM rejections \
                 WHERE atom_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    let id: i64 = row.get(0)?;
                    Ok((
                        id,
                        Rejection {
                            alternative: row.get(1)?,
                            reason: row.get(2)?,
                        },
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, rej) in rows {
                map.entry(id).or_default().push(rej);
            }
        }
        Ok(map)
    }

    fn load_test_records_batch(
        &self,
        atom_ids: &[i64],
        is_tested: bool,
    ) -> Result<HashMap<i64, Vec<String>>, super::IndexError> {
        let mut map: HashMap<i64, Vec<String>> = HashMap::new();
        let tested_val = i64::from(is_tested);
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT atom_id, content FROM test_records \
                 WHERE atom_id IN ({placeholders}) AND is_tested = ?",
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let params: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|&id| rusqlite::types::Value::Integer(id))
                .chain(std::iter::once(rusqlite::types::Value::Integer(tested_val)))
                .collect();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(&params), |row| {
                    let id: i64 = row.get(0)?;
                    let content: String = row.get(1)?;
                    Ok((id, content))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, content) in rows {
                map.entry(id).or_default().push(content);
            }
        }
        Ok(map)
    }

    fn load_related_batch(
        &self,
        atom_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<crate::atom::Relationship>>, super::IndexError> {
        use crate::atom::{Relationship, RelationshipKind};
        let mut map: HashMap<i64, Vec<Relationship>> = HashMap::new();
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT atom_id, related_hash, kind FROM related_commits \
                 WHERE atom_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    let id: i64 = row.get(0)?;
                    let hash: String = row.get(1)?;
                    let kind_str: String = row.get(2)?;
                    let kind = kind_str
                        .parse::<RelationshipKind>()
                        .unwrap_or_else(|_| {
                            tracing::warn!(kind = %kind_str, "unknown RelationshipKind, defaulting to RelatesTo");
                            RelationshipKind::RelatesTo
                        });
                    Ok((id, Relationship { commit_hash: hash, kind }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, rel) in rows {
                map.entry(id).or_default().push(rel);
            }
        }
        Ok(map)
    }

    fn load_extensions_batch(
        &self,
        atom_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<(String, String)>>, super::IndexError> {
        let mut map: HashMap<i64, Vec<(String, String)>> = HashMap::new();
        for chunk in atom_ids.chunks(Self::BATCH_CHUNK_SIZE) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT atom_id, key, value FROM extensions \
                 WHERE atom_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    let id: i64 = row.get(0)?;
                    Ok((id, (row.get(1)?, row.get(2)?)))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, ext) in rows {
                map.entry(id).or_default().push(ext);
            }
        }
        Ok(map)
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────

/// Intermediate row from the `atoms` table.
struct AtomRow {
    id: i64,
    commit_hash: String,
    timestamp: String,
    author_name: String,
    author_email: String,
    intent: String,
    body: Option<String>,
    confidence: Option<String>,
    scope_risk: Option<String>,
    reversibility: Option<String>,
    source: String,
}

/// Pre-loaded child-table data for a single atom.
///
/// Grouping these eight collections behind a struct keeps
/// [`IndexStore::atom_row_to_atom`] from sprawling across eight positional
/// parameters (lory-g80w).
struct AtomRowChildren {
    files: Vec<PathBuf>,
    constraints: Vec<String>,
    rejections: Vec<Rejection>,
    directives: Vec<String>,
    tested: Vec<String>,
    not_tested: Vec<String>,
    related: Vec<crate::atom::Relationship>,
    extensions: Vec<(String, String)>,
}

/// Compute a stable content hash for deduplication of constraints, rejections, and directives.
///
/// Uses FNV-1a (64-bit) which has a fixed public specification, ensuring
/// hash stability across Rust versions. This is important because hashes
/// are persisted in the SQLite `content_hash` column.
///
/// Collision resistance is acceptable for dedup purposes since false
/// positives only suppress a duplicate display, not data loss.
pub(crate) fn compute_content_hash(trailer_type: &str, text: &str) -> String {
    let normalized = text.trim().to_lowercase();
    let hash = fnv1a_64(trailer_type.as_bytes(), normalized.as_bytes());
    format!("{hash:016x}")
}

/// FNV-1a 64-bit hash over two byte slices.
///
/// Implements the well-specified FNV-1a algorithm (see <http://www.isthe.com/chongo/tech/comp/fnv/>).
/// The output is deterministic and stable across all platforms and compiler versions.
fn fnv1a_64(a: &[u8], b: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;

    let mut hash = FNV_OFFSET_BASIS;
    for &byte in a.iter().chain(b.iter()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Escape LIKE wildcards (`%`, `_`, `\`) in user input.
///
/// Uses `\` as the escape character (paired with `ESCAPE '\'` in SQL).
fn escape_like_raw(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len() + 8);
    for ch in path.chars() {
        match ch {
            '%' => escaped.push_str("\\%"),
            '_' => escaped.push_str("\\_"),
            '\\' => escaped.push_str("\\\\"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Build a LIKE pattern for path-prefix matching.
///
/// Ensures component-boundary correctness:
/// - `"src/auth/"` → `"src/auth/%"` (directory children only)
/// - `"src/auth"`  → `"src/auth/%"` (directory children plus exact match)
/// - `"Makefile"`  → `"Makefile%"` (matches the file itself; prefix is harmless)
///
/// Paths without a trailing slash use a prefix match that covers both the
/// exact file and any children underneath it.  This avoids the previous
/// dot-based heuristic that mis-classified extensionless files like
/// `Makefile` as directories (lory-234).
fn escape_like_path(path: &str) -> LikePattern {
    // Special case: "." or empty string means "all paths"
    if path.is_empty() || path == "." {
        return LikePattern::Prefix("%".to_string());
    }
    let escaped = escape_like_raw(path);
    // If it ends with `/`, it's explicitly a directory prefix.
    if escaped.ends_with('/') {
        return LikePattern::Prefix(format!("{escaped}%"));
    }
    // Could be a file or a directory — match both the exact path AND
    // directory children.  This fixes lory-234: extensionless files like
    // "Makefile" are matched exactly, while directory-like paths like
    // "src/auth" match children (src/auth/mod.rs) without false positives
    // like "src/authorize.rs".
    //
    // The `=` comparison wants the raw path; the `LIKE` comparison wants
    // the LIKE-escaped path. Using `escaped` for both silently drops
    // results for underscore-containing paths (common in Rust snake_case)
    // because `src/test\_helpers.rs` never equals `src/test_helpers.rs`
    // in a `=` comparison.
    LikePattern::ExactOrChildren {
        raw: path.to_string(),
        escaped,
    }
}

/// The LIKE pattern produced by [`escape_like_path`].
enum LikePattern {
    /// Match files whose path starts with this prefix.
    Prefix(String),
    /// Match either the exact path OR children under `path/`.
    /// Used for ambiguous paths that could be a file or directory (lory-234).
    ///
    /// `raw` is the original (unescaped) path used in the `=` comparison;
    /// `escaped` is the LIKE-escaped path used in the `LIKE ... ESCAPE '\\'`
    /// child-prefix comparison. They must be kept separate because SQL
    /// `=` does not interpret `\_` as `_`.
    ExactOrChildren { raw: String, escaped: String },
}

/// Safe `usize` → `i64` conversion (saturates to `i64::MAX` on overflow).
fn i64_from_usize(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Safe `i64` → `usize` conversion (clamps negatives to 0).
fn usize_from_i64(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// Build a SQL WHERE clause fragment and its parameters for path matching.
///
/// Returns `(where_clause, params)` where `where_clause` is a constant SQL
/// fragment (not user input) and `params` is the ordered list of values.
/// For exact-or-children matches we emit two parameters: `?1` is the raw
/// path used in the `=` comparison and `?2` is the LIKE-escaped path used
/// in the child-prefix comparison.
fn path_where_clause(path: &str) -> (&'static str, Vec<String>) {
    match escape_like_path(path) {
        LikePattern::Prefix(pattern) => ("af.file_path LIKE ?1 ESCAPE '\\'", vec![pattern]),
        LikePattern::ExactOrChildren { raw, escaped } => (
            "(af.file_path = ?1 OR af.file_path LIKE ?2 || '/%' ESCAPE '\\')",
            vec![raw, escaped],
        ),
    }
}

/// Build a SQL WHERE clause fragment for multiple paths, ORed together.
///
/// Maximum number of paths allowed in batch queries to stay within
/// SQLite's default `SQLITE_MAX_VARIABLE_NUMBER` limit. The embedded
/// library we compile against uses 32766; clamped conservatively to
/// cover builds that may have been compiled with the lower default of
/// 999. Both [`IndexStore::BATCH_CHUNK_SIZE`] and [`MAX_BATCH_PATHS`]
/// derive from this constant rather than hard-coding their own
/// numbers, so tuning for a different SQLite build only requires
/// touching one line (lory-nqr8).
const SQLITE_MAX_VARIABLES: usize = 32_000;

/// Maximum number of paths accepted by batch query methods.
///
/// Each path may generate 2+ SQL parameters; cap derived from
/// [`SQLITE_MAX_VARIABLES`] with ~32x safety factor so large
/// WHERE (path LIKE ? OR path LIKE ? OR ...) clauses still fit
/// under the limit with room for other bound params in the same
/// statement.
const MAX_BATCH_PATHS: usize = SQLITE_MAX_VARIABLES / 32;

/// Returns `(where_clause, params)` where `where_clause` uses numbered
/// placeholders (`?1`, `?2`, ...) and `params` is the ordered list of values.
///
/// If `paths` is empty, returns a clause that matches nothing.
fn path_where_clause_batch(paths: &[&str]) -> (String, Vec<String>) {
    if paths.is_empty() {
        return ("0".to_string(), Vec::new());
    }
    let mut clauses = Vec::with_capacity(paths.len());
    let mut params = Vec::with_capacity(paths.len());
    for path in paths {
        match escape_like_path(path) {
            LikePattern::Prefix(pattern) => {
                let idx = params.len() + 1; // 1-based SQL parameter index
                clauses.push(format!("af.file_path LIKE ?{idx} ESCAPE '\\'"));
                params.push(pattern);
            }
            LikePattern::ExactOrChildren { raw, escaped } => {
                let eq_idx = params.len() + 1;
                let like_idx = params.len() + 2;
                clauses.push(format!(
                    "(af.file_path = ?{eq_idx} OR af.file_path LIKE ?{like_idx} || '/%' ESCAPE '\\')"
                ));
                params.push(raw);
                params.push(escaped);
            }
        }
    }
    // `.len() == 1` guarantees `.next()` is Some; use `.expect(...)`
    // rather than `.unwrap_or_default()` so a future refactor that breaks
    // the length invariant panics loudly instead of silently returning
    // an empty WHERE fragment (which would cause the SQL to match all
    // rows) (lory-84ti).
    let combined = match clauses.len() {
        0 => String::new(),
        1 => clauses
            .into_iter()
            .next()
            .expect("len == 1 guarantees first element present"),
        _ => format!("({})", clauses.join(" OR ")),
    };
    (combined, params)
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::TestAtomBuilder;

    #[test]
    fn apply_sync_deletes_across_chunks_and_cascades() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let count = IndexStore::BATCH_CHUNK_SIZE * 2 + 50;
        let atoms: Vec<LoryAtom> = (0..count)
            .map(|i| {
                TestAtomBuilder::new()
                    .commit_hash(&format!("{i:040x}"))
                    .files(&[&format!("src/f{i}.rs")])
                    .constraints(&["Keep it"])
                    .build()
            })
            .collect();
        store.insert_atoms(&atoms).unwrap();

        // Remove all but the last 10, plus a hash the index never held.
        let mut removed: Vec<String> = atoms[..count - 10]
            .iter()
            .map(|a| a.commit_hash.clone())
            .collect();
        removed.push("f".repeat(40));
        let added = TestAtomBuilder::new().commit_hash(&"e".repeat(40)).build();

        let applied = store
            .apply_sync(&removed, &[added], &sync_state_at("head"))
            .unwrap();

        assert_eq!(
            (applied.removed, applied.replaced, applied.total_atoms),
            (count - 10, 0, 11)
        );
        assert_eq!(store.atom_count().unwrap(), 11);
        assert!(store.query_constraints("src/f0.rs").unwrap().is_empty());
        for table in ["atom_files", "constraints"] {
            let orphans: i64 = store
                .conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {table} WHERE atom_id NOT IN (SELECT id FROM atoms)"
                    ),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(orphans, 0, "{table} rows of deleted atoms must cascade");
        }
        let state = store.get_sync_state().unwrap().unwrap();
        assert_eq!(
            (state.last_commit.as_str(), state.total_atoms),
            ("head", 11)
        );
    }

    /// A sync state at `last_commit` with notes at `"notes"`. apply_sync
    /// replaces `total_atoms`.
    fn sync_state_at(last_commit: &str) -> SyncState {
        SyncState {
            last_commit: last_commit.to_string(),
            last_sync: "2026-12-10T00:00:00+00:00".to_string(),
            total_atoms: 0,
            notes_commit: Some("notes".to_string()),
        }
    }

    #[test]
    fn apply_sync_replaces_the_atom_of_a_commit_already_indexed() {
        // A commit whose note changed is read again and its new atom takes
        // the old one's place (lory-zoz6).
        let mut store = IndexStore::open_in_memory().unwrap();
        let hash = "a".repeat(40);
        let before = TestAtomBuilder::new()
            .commit_hash(&hash)
            .files(&["src/a.rs"])
            .constraints(&["From the old note"])
            .build();
        let other = TestAtomBuilder::new()
            .commit_hash(&"b".repeat(40))
            .files(&["src/b.rs"])
            .build();
        store.insert_atoms(&[before, other]).unwrap();

        let after = TestAtomBuilder::new()
            .commit_hash(&hash)
            .files(&["src/a.rs"])
            .constraints(&["From the new note"])
            .build();
        let applied = store
            .apply_sync(&[], &[after], &sync_state_at("head"))
            .unwrap();

        assert_eq!(
            (applied.removed, applied.replaced, applied.total_atoms),
            (0, 1, 2)
        );
        let constraints: Vec<String> = store
            .query_constraints("src/a.rs")
            .unwrap()
            .into_iter()
            .map(|c| c.content)
            .collect();
        assert_eq!(constraints, ["From the new note"]);
        let state = store.get_sync_state().unwrap().unwrap();
        assert_eq!(state.notes_commit.as_deref(), Some("notes"));
        assert_eq!(state.total_atoms, 2);
    }

    #[test]
    fn sync_state_without_notes_commit_reads_as_unknown() {
        // A lory from before lory-zoz6 rewrites the row without the column,
        // which must read as unknown so the next sync rebuilds.
        let mut store = IndexStore::open_in_memory().unwrap();
        store.update_sync_state(&sync_state_at("head")).unwrap();
        store
            .conn
            .execute(
                "INSERT OR REPLACE INTO sync_state (id, last_commit, last_sync, total_atoms)
                 VALUES (1, 'newer', '2026-12-11T00:00:00+00:00', 3)",
                [],
            )
            .unwrap();

        let state = store.get_sync_state().unwrap().unwrap();
        assert_eq!(state.last_commit, "newer");
        assert_eq!(state.notes_commit, None);
    }

    #[test]
    fn open_adds_notes_commit_to_an_existing_sync_state() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE sync_state (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     last_commit TEXT NOT NULL,
                     last_sync TEXT NOT NULL,
                     total_atoms INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO sync_state VALUES (1, 'abc', '2026-01-01T00:00:00+00:00', 7);",
            )
            .unwrap();
        }

        let mut store = IndexStore::open_or_create(dir.path()).unwrap();
        let state = store.get_sync_state().unwrap().unwrap();
        assert_eq!(
            (
                state.last_commit.as_str(),
                state.total_atoms,
                state.notes_commit
            ),
            ("abc", 7, None)
        );

        store.update_sync_state(&sync_state_at("def")).unwrap();
        let state = store.get_sync_state().unwrap().unwrap();
        assert_eq!(state.notes_commit.as_deref(), Some("notes"));
    }

    #[test]
    fn sync_version_defaults_to_zero_and_round_trips() {
        let mut store = IndexStore::open_in_memory().unwrap();
        assert_eq!(store.sync_version().unwrap(), 0);
        store.set_sync_version(7).unwrap();
        assert_eq!(store.sync_version().unwrap(), 7);
    }

    // ── Helper: build a test atom ────────────────────────────────────

    fn test_atom(commit_hash: &str, files: &[&str]) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash(commit_hash)
            .files(files)
            .intent(&format!("Test commit {commit_hash}"))
            .build()
    }

    fn full_test_atom() -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash("a1b2c3d4e5f6")
            .author("Alice", "alice@example.com")
            .files(&["src/auth/interceptor.rs", "src/auth/refresh.rs"])
            .intent("Prevent silent session drops")
            .body("The auth service returns inconsistent status codes.")
            .constraints(&[
                "Auth service does not support token introspection",
                "Must not add latency to non-expired-token paths",
            ])
            .rejected(&[("Extend token TTL to 24h", "security policy violation")])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(Reversibility::Clean)
            .directives(&[
                "Error handling intentionally broad \u{2014} verify upstream before narrowing",
            ])
            .tested(&["Single expired token refresh (unit)"])
            .not_tested(&["Auth service cold-start > 500ms behavior"])
            .related("b2c3d4e", crate::atom::RelationshipKind::RelatesTo)
            .extensions(&[("Custom-Key", "custom value")])
            .build()
    }

    // ── Test: open_or_create ─────────────────────────────────────────

    #[test]
    fn open_or_create_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join(".lory");

        let store = IndexStore::open_or_create(&lory_dir);
        assert!(store.is_ok(), "should create index in temp dir");
        assert!(lory_dir.join("index.db").exists());
    }

    #[test]
    fn open_existing_index_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join(".lory");

        let _store1 = IndexStore::open_or_create(&lory_dir).unwrap();
        drop(_store1);
        let _store2 = IndexStore::open_or_create(&lory_dir).unwrap();
    }

    // ── Test: insert_atom + atom_count ───────────────────────────────

    #[test]
    fn insert_atom_increments_count() {
        let mut store = IndexStore::open_in_memory().unwrap();

        assert_eq!(store.atom_count().unwrap(), 0);
        store
            .insert_atom(&test_atom("abc123def456", &["src/main.rs"]))
            .unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);
    }

    #[test]
    fn insert_full_atom_populates_all_tables() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let atom = full_test_atom();
        store.insert_atom(&atom).unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);

        let constraints = store.query_constraints("src/auth/").unwrap();
        assert_eq!(constraints.len(), 2);

        let rejections = store.query_rejections("src/auth/").unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].alternative, "Extend token TTL to 24h");

        let directives = store.query_directives("src/auth/").unwrap();
        assert_eq!(directives.len(), 1);
    }

    #[test]
    fn insert_full_atom_roundtrip() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let atom = full_test_atom();
        store.insert_atom(&atom).unwrap();

        let results = store.query_by_path("src/auth/", None).unwrap();
        assert_eq!(results.len(), 1);

        let loaded = &results[0];
        assert_eq!(loaded.commit_hash, atom.commit_hash);
        assert_eq!(loaded.intent, atom.intent);
        assert_eq!(loaded.body, atom.body);
        assert_eq!(loaded.constraints, atom.constraints);
        assert_eq!(loaded.rejected, atom.rejected);
        assert_eq!(loaded.confidence, atom.confidence);
        assert_eq!(loaded.scope_risk, atom.scope_risk);
        assert_eq!(loaded.reversibility, atom.reversibility);
        assert_eq!(loaded.directives, atom.directives);
        assert_eq!(loaded.tested, atom.tested);
        assert_eq!(loaded.not_tested, atom.not_tested);
        assert_eq!(loaded.related, atom.related);
        assert_eq!(loaded.extensions, atom.extensions);
        assert_eq!(loaded.source, atom.source);
    }

    #[test]
    fn insert_duplicate_commit_hash_is_noop() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let atom = test_atom("abc123def456", &["src/main.rs"]);
        store.insert_atom(&atom).unwrap();
        store.insert_atom(&atom).unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);
    }

    // ── Test: insert_atoms (bulk) ────────────────────────────────────

    #[test]
    fn insert_atoms_bulk() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let atoms = vec![
            test_atom("aaa1111aaa1111", &["src/a.rs"]),
            test_atom("bbb2222bbb2222", &["src/b.rs"]),
            test_atom("ccc3333ccc3333", &["src/c.rs"]),
        ];
        store.insert_atoms(&atoms).unwrap();
        assert_eq!(store.atom_count().unwrap(), 3);
    }

    #[test]
    fn insert_atoms_skips_duplicates() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/a.rs"]))
            .unwrap();

        let atoms = vec![
            test_atom("aaa1111aaa1111", &["src/a.rs"]),
            test_atom("bbb2222bbb2222", &["src/b.rs"]),
        ];
        store.insert_atoms(&atoms).unwrap();
        assert_eq!(store.atom_count().unwrap(), 2);
    }

    // ── Test: query_by_path ──────────────────────────────────────────

    #[test]
    fn query_by_path_prefix() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/auth/login.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("ccc3333ccc3333", &["src/db/pool.rs"]))
            .unwrap();

        let results = store.query_by_path("src/auth/", None).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|a| a.commit_hash != "ccc3333ccc3333"));
    }

    #[test]
    fn query_by_path_no_partial_directory_match() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/authorize.rs"]))
            .unwrap();

        let results = store.query_by_path("src/auth/", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].commit_hash, "aaa1111aaa1111");
    }

    #[test]
    fn query_by_path_returns_timestamp_order() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom_old = test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]);
        atom_old.timestamp = crate::time::parse_rfc3339("2024-01-01T00:00:00Z").unwrap();

        let mut atom_new = test_atom("bbb2222bbb2222", &["src/auth/login.rs"]);
        atom_new.timestamp = crate::time::parse_rfc3339("2024-06-01T00:00:00Z").unwrap();

        store.insert_atom(&atom_old).unwrap();
        store.insert_atom(&atom_new).unwrap();

        let results = store.query_by_path("src/auth/", None).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].commit_hash, "bbb2222bbb2222");
        assert_eq!(results[1].commit_hash, "aaa1111aaa1111");
    }

    #[test]
    fn query_by_path_no_match_returns_empty() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/main.rs"]))
            .unwrap();

        let results = store.query_by_path("nonexistent/", None).unwrap();
        assert!(results.is_empty());
    }

    // ── Test: query_constraints / rejections / directives ────────────

    #[test]
    fn query_constraints_returns_metadata() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store.insert_atom(&full_test_atom()).unwrap();

        let constraints = store.query_constraints("src/auth/").unwrap();
        assert_eq!(constraints.len(), 2);
        assert_eq!(constraints[0].commit_hash, "a1b2c3d4e5f6");
        assert_eq!(constraints[0].confidence.as_deref(), Some("high"));
    }

    #[test]
    fn query_constraints_excludes_non_matching_paths() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom = full_test_atom();
        atom.files_changed = vec![PathBuf::from("src/db/pool.rs")];
        store.insert_atom(&atom).unwrap();

        let constraints = store.query_constraints("src/auth/").unwrap();
        assert!(constraints.is_empty());
    }

    // ── Test: sync_state ─────────────────────────────────────────────

    #[test]
    fn fresh_index_has_no_sync_state() {
        let store = IndexStore::open_in_memory().unwrap();
        assert_eq!(store.get_sync_state().unwrap(), None);
    }

    #[test]
    fn sync_state_roundtrip() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let state = SyncState {
            last_commit: "abc123def456".to_string(),
            last_sync: "2024-03-15T10:30:00Z".to_string(),
            total_atoms: 42,
            notes_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
        };
        store.update_sync_state(&state).unwrap();

        let retrieved = store.get_sync_state().unwrap().unwrap();
        assert_eq!(retrieved, state);
    }

    #[test]
    fn sync_state_upsert_overwrites() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let state1 = SyncState {
            last_commit: "aaa111".to_string(),
            last_sync: "2024-01-01T00:00:00Z".to_string(),
            total_atoms: 10,
            notes_commit: Some("notes1".to_string()),
        };
        store.update_sync_state(&state1).unwrap();

        let state2 = SyncState {
            last_commit: "bbb222".to_string(),
            last_sync: "2024-06-01T00:00:00Z".to_string(),
            total_atoms: 20,
            notes_commit: Some(String::new()),
        };
        store.update_sync_state(&state2).unwrap();

        let retrieved = store.get_sync_state().unwrap().unwrap();
        assert_eq!(retrieved, state2);
    }

    // ── Test: drop_and_rebuild ───────────────────────────────────────

    #[test]
    fn drop_and_rebuild_clears_everything() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("abc123def456", &["src/main.rs"]))
            .unwrap();
        store
            .update_sync_state(&SyncState {
                last_commit: "abc123def456".to_string(),
                last_sync: "2024-03-15T10:30:00Z".to_string(),
                total_atoms: 1,
                notes_commit: None,
            })
            .unwrap();

        store.drop_and_rebuild().unwrap();

        assert_eq!(store.atom_count().unwrap(), 0);
        assert_eq!(store.get_sync_state().unwrap(), None);
    }

    #[test]
    fn drop_and_rebuild_schema_is_usable() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("abc123def456", &["src/main.rs"]))
            .unwrap();
        store.drop_and_rebuild().unwrap();

        store
            .insert_atom(&test_atom("def456abc123", &["src/lib.rs"]))
            .unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);
    }

    // ── Test: SQL injection safety ───────────────────────────────────

    #[test]
    fn query_by_path_sql_injection_safe() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("abc123def456", &["src/main.rs"]))
            .unwrap();

        let payloads = [
            "'; DROP TABLE atoms; --",
            "src/' OR '1'='1",
            "src/%' UNION SELECT * FROM sync_state --",
        ];

        for payload in &payloads {
            let results = store.query_by_path(payload, None).unwrap();
            assert!(
                results.is_empty(),
                "SQL injection payload should return empty results: {payload}"
            );
        }
    }

    #[test]
    fn query_by_path_escapes_like_wildcards() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/100%/file.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/other/file.rs"]))
            .unwrap();

        let results = store.query_by_path("src/100%/", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].commit_hash, "aaa1111aaa1111");
    }

    // ── Test: escape_like_path helper ───────────────────────────────

    #[test]
    fn escape_like_path_dot_matches_all() {
        assert!(matches!(
            escape_like_path("."),
            LikePattern::Prefix(p) if p == "%"
        ));
    }

    #[test]
    fn escape_like_path_empty_matches_all() {
        assert!(matches!(
            escape_like_path(""),
            LikePattern::Prefix(p) if p == "%"
        ));
    }

    #[test]
    fn escape_like_path_directory_with_trailing_slash() {
        assert!(matches!(
            escape_like_path("src/auth/"),
            LikePattern::Prefix(p) if p == "src/auth/%"
        ));
    }

    #[test]
    fn escape_like_path_directory_without_trailing_slash() {
        // No trailing slash → ExactOrChildren (matches exact path + children)
        assert!(matches!(
            escape_like_path("src/auth"),
            LikePattern::ExactOrChildren { ref raw, ref escaped }
                if raw == "src/auth" && escaped == "src/auth"
        ));
    }

    #[test]
    fn escape_like_path_exact_file() {
        // Files without trailing slash use ExactOrChildren (lory-234)
        assert!(matches!(
            escape_like_path("src/auth/mod.rs"),
            LikePattern::ExactOrChildren { ref raw, ref escaped }
                if raw == "src/auth/mod.rs" && escaped == "src/auth/mod.rs"
        ));
    }

    #[test]
    fn escape_like_path_extensionless_file() {
        // Extensionless files like Makefile must be queryable (lory-234)
        assert!(matches!(
            escape_like_path("Makefile"),
            LikePattern::ExactOrChildren { ref raw, ref escaped }
                if raw == "Makefile" && escaped == "Makefile"
        ));
    }

    #[test]
    fn escape_like_path_underscore_file_keeps_raw_for_eq() {
        // Regression for AUD-BUGS-RXNjYXBl: escape_like_path used to hand
        // the LIKE-escaped path to both the `=` and `LIKE` comparisons, so
        // `src/test_helpers.rs` was bound as `src/test\_helpers.rs` and
        // the `=` comparison silently never matched any underscore-bearing
        // file. The raw path must now survive for the `=` side.
        assert!(matches!(
            escape_like_path("src/test_helpers.rs"),
            LikePattern::ExactOrChildren { ref raw, ref escaped }
                if raw == "src/test_helpers.rs" && escaped == "src/test\\_helpers.rs"
        ));
    }

    #[test]
    fn escape_like_path_escapes_wildcards() {
        assert!(matches!(
            escape_like_path("src/100%/"),
            LikePattern::Prefix(p) if p == "src/100\\%/%"
        ));
        assert!(matches!(
            escape_like_path("src/_temp/"),
            LikePattern::Prefix(p) if p == "src/\\_temp/%"
        ));
    }

    // ── Test: path-boundary correctness ──────────────────────────────

    /// `query_by_path("src/auth")` (no trailing slash) must NOT match
    /// `src/authorize.rs`. This was a real bug — naive LIKE 'src/auth%'
    /// matches across component boundaries.
    #[test]
    fn query_by_path_without_slash_respects_component_boundary() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/authorize.rs"]))
            .unwrap();

        // Without trailing slash — should still only match src/auth/ children
        let results = store.query_by_path("src/auth", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].commit_hash, "aaa1111aaa1111");
    }

    /// Exact file path query matches only that file.
    #[test]
    fn query_by_path_exact_file() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/auth/login.rs"]))
            .unwrap();

        let results = store.query_by_path("src/auth/mod.rs", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].commit_hash, "aaa1111aaa1111");
    }

    /// Regression for AUD-BUGS-RXNjYXBl: exact-match queries on snake_case
    /// file paths must return results. The original bug escaped underscores
    /// before binding, so `src/test_helpers.rs` never matched itself under
    /// the `=` comparison and the LIKE-children fallback was always empty
    /// for files.
    #[test]
    fn query_by_path_exact_file_with_underscores() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/test_helpers.rs"]))
            .unwrap();
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/fixtures.rs"]))
            .unwrap();

        let results = store.query_by_path("src/test_helpers.rs", None).unwrap();
        assert_eq!(
            results.len(),
            1,
            "underscore-containing exact path should match itself"
        );
        assert_eq!(results[0].commit_hash, "aaa1111aaa1111");
    }

    /// Atom with empty files_changed inserts without error but isn't
    /// reachable via path queries.
    #[test]
    fn insert_atom_with_empty_files() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let atom = test_atom("aaa1111aaa1111", &[]);
        store.insert_atom(&atom).unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);

        // Not reachable via any path query (no atom_files rows).
        let results = store.query_by_path("", None).unwrap();
        assert!(results.is_empty());
    }

    // ── Test: file-based open_or_create ──────────────────────────────

    #[test]
    fn open_or_create_creates_directory() {
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join("deep").join("nested").join(".lory");

        let store = IndexStore::open_or_create(&lory_dir);
        assert!(store.is_ok());
        assert!(lory_dir.join("index.db").exists());
    }

    // ── Test: content_hash ──────────────────────────────────────────────

    #[test]
    fn compute_content_hash_deterministic() {
        let h1 = compute_content_hash("constraint", "Must not break API");
        let h2 = compute_content_hash("constraint", "Must not break API");
        assert_eq!(h1, h2, "same input should produce same hash");
    }

    #[test]
    fn compute_content_hash_case_insensitive() {
        let h1 = compute_content_hash("constraint", "Must Not Break API");
        let h2 = compute_content_hash("constraint", "must not break api");
        assert_eq!(h1, h2, "hash should be case-insensitive");
    }

    #[test]
    fn compute_content_hash_trims_whitespace() {
        let h1 = compute_content_hash("constraint", "Must not break API");
        let h2 = compute_content_hash("constraint", "  Must not break API  ");
        assert_eq!(h1, h2, "hash should trim whitespace");
    }

    #[test]
    fn compute_content_hash_differs_by_type() {
        let h1 = compute_content_hash("constraint", "some text");
        let h2 = compute_content_hash("directive", "some text");
        assert_ne!(
            h1, h2,
            "different trailer types should produce different hashes"
        );
    }

    #[test]
    fn content_hash_stored_on_insert() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let atom = full_test_atom();
        store.insert_atom(&atom).unwrap();

        let constraints = store.query_constraints("src/auth/").unwrap();
        assert!(!constraints.is_empty());
        for c in &constraints {
            assert!(
                c.content_hash.is_some(),
                "content_hash should be populated on insert"
            );
        }

        let rejections = store.query_rejections("src/auth/").unwrap();
        for r in &rejections {
            assert!(
                r.content_hash.is_some(),
                "content_hash should be populated on insert"
            );
        }

        let directives = store.query_directives("src/auth/").unwrap();
        for d in &directives {
            assert!(
                d.content_hash.is_some(),
                "content_hash should be populated on insert"
            );
        }
    }

    // ── Test: query_constraints_batch ────────────────────────────────

    #[test]
    fn query_constraints_batch_returns_results_for_multiple_paths() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom_auth = test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]);
        atom_auth.constraints = vec!["Auth constraint one".to_string()];
        store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = test_atom("bbb2222bbb2222", &["src/db/pool.rs"]);
        atom_db.constraints = vec!["DB constraint one".to_string()];
        store.insert_atom(&atom_db).unwrap();

        let results = store
            .query_constraints_batch(&["src/auth/", "src/db/"])
            .unwrap();
        assert_eq!(results.len(), 2);

        let contents: Vec<&str> = results.iter().map(|r| r.content.as_str()).collect();
        assert!(contents.contains(&"Auth constraint one"));
        assert!(contents.contains(&"DB constraint one"));
    }

    #[test]
    fn query_constraints_batch_empty_paths_returns_empty() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom = test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]);
        atom.constraints = vec!["Should not appear".to_string()];
        store.insert_atom(&atom).unwrap();

        let results = store.query_constraints_batch(&[]).unwrap();
        assert!(results.is_empty());
    }

    // ── Test: query_rejections_batch ────────────────────────────────

    #[test]
    fn query_rejections_batch_returns_results_for_multiple_paths() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom_auth = test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]);
        atom_auth.rejected = vec![Rejection {
            alternative: "Token extension".to_string(),
            reason: "security risk".to_string(),
        }];
        store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = test_atom("bbb2222bbb2222", &["src/db/pool.rs"]);
        atom_db.rejected = vec![Rejection {
            alternative: "Connection pooling".to_string(),
            reason: "performance overhead".to_string(),
        }];
        store.insert_atom(&atom_db).unwrap();

        let results = store
            .query_rejections_batch(&["src/auth/", "src/db/"])
            .unwrap();
        assert_eq!(results.len(), 2);

        let alternatives: Vec<&str> = results.iter().map(|r| r.alternative.as_str()).collect();
        assert!(alternatives.contains(&"Token extension"));
        assert!(alternatives.contains(&"Connection pooling"));
    }

    // ── Test: query_directives_batch ────────────────────────────────

    #[test]
    fn query_directives_batch_returns_results_for_multiple_paths() {
        let mut store = IndexStore::open_in_memory().unwrap();

        let mut atom_auth = test_atom("aaa1111aaa1111", &["src/auth/mod.rs"]);
        atom_auth.directives = vec!["Auth directive".to_string()];
        store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = test_atom("bbb2222bbb2222", &["src/db/pool.rs"]);
        atom_db.directives = vec!["DB directive".to_string()];
        store.insert_atom(&atom_db).unwrap();

        let results = store
            .query_directives_batch(&["src/auth/", "src/db/"])
            .unwrap();
        assert_eq!(results.len(), 2);

        let contents: Vec<&str> = results.iter().map(|r| r.content.as_str()).collect();
        assert!(contents.contains(&"Auth directive"));
        assert!(contents.contains(&"DB directive"));
    }

    // ── Test: all_atoms pagination ──────────────────────────────────

    #[test]
    fn all_atoms_with_limit_returns_at_most_n() {
        let mut store = IndexStore::open_in_memory().unwrap();

        for i in 0..5 {
            let hash = format!("hash{i:08}hash");
            store.insert_atom(&test_atom(&hash, &["src/a.rs"])).unwrap();
        }

        let results = store.all_atoms(Some(3)).unwrap();
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn all_atoms_none_limit_returns_all() {
        let mut store = IndexStore::open_in_memory().unwrap();

        for i in 0..5 {
            let hash = format!("hash{i:08}hash");
            store.insert_atom(&test_atom(&hash, &["src/a.rs"])).unwrap();
        }

        let results = store.all_atoms(None).unwrap();
        assert_eq!(results.len(), 5);
    }

    // ── Test: MAX_BATCH_PATHS limit ────────────────────────────────

    #[test]
    fn query_constraints_batch_rejects_too_many_paths() {
        let store = IndexStore::open_in_memory().unwrap();
        let paths: Vec<&str> = (0..1001).map(|_| "src/").collect();
        let result = store.query_constraints_batch(&paths);
        assert!(result.is_err());
    }

    #[test]
    fn query_by_path_escapes_underscore_in_like() {
        let mut store = IndexStore::open_in_memory().unwrap();

        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/my_module/lib.rs"]))
            .unwrap();

        // Query for the directory containing the underscore — should match.
        let results = store.query_by_path("src/my_module", None).unwrap();
        assert_eq!(
            results.len(),
            1,
            "query for 'src/my_module' should match 'src/my_module/lib.rs'"
        );

        // If the underscore were not escaped, '_' would act as a single-char
        // wildcard in SQL LIKE, matching 'src/myXmodule/lib.rs' for any X.
        // Verify that it does NOT match.
        let results = store.query_by_path("src/myXmodule", None).unwrap();
        assert!(
            results.is_empty(),
            "query for 'src/myXmodule' should NOT match when underscore is properly escaped"
        );
    }

    // ── New tests: deeply nested paths & optional NULL handling ────────

    #[test]
    fn query_by_path_matches_deeply_nested_path() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let atom = TestAtomBuilder::new()
            .commit_hash("deep1111deep1111")
            .files(&["a/b/c/d/e/f/g/h/leaf.rs"])
            .intent("deep")
            .build();
        store.insert_atom(&atom).unwrap();

        // Each prefix at every depth should match the same atom.
        for prefix in [
            "a/",
            "a/b",
            "a/b/c/d",
            "a/b/c/d/e/f/g/h/",
            "a/b/c/d/e/f/g/h/leaf.rs",
        ] {
            let results = store.query_by_path(prefix, None).unwrap();
            assert_eq!(results.len(), 1, "expected 1 match for prefix {prefix:?}");
        }
    }

    #[test]
    fn insert_atom_with_all_optional_fields_none() {
        // confidence, scope_risk, reversibility, body all absent →
        // round-tripping through the index must not drop the atom.
        let mut store = IndexStore::open_in_memory().unwrap();
        let atom = TestAtomBuilder::new()
            .commit_hash("null1111null1111")
            .files(&["src/minimal.rs"])
            .intent("minimal atom with no optional trailers")
            .build();
        // confirm the builder produced all None optional fields
        assert!(atom.confidence.is_none());
        assert!(atom.scope_risk.is_none());
        assert!(atom.reversibility.is_none());
        assert!(atom.body.is_none());

        store.insert_atom(&atom).unwrap();
        let round_tripped = store.query_by_path("src/minimal.rs", None).unwrap();
        assert_eq!(round_tripped.len(), 1);
        let got = &round_tripped[0];
        assert_eq!(got.confidence, None);
        assert_eq!(got.scope_risk, None);
        assert_eq!(got.reversibility, None);
        assert_eq!(got.body, None);
        assert!(got.constraints.is_empty());
        assert!(got.rejected.is_empty());
        assert!(got.directives.is_empty());
    }

    // ── New tests: DB-level error paths ────────────────────────────────

    #[test]
    fn open_or_create_returns_io_error_when_parent_not_writable() {
        // Create a tempdir and make it read-only. On the resulting path,
        // create_dir_all for a subdir should fail with a PermissionDenied
        // io::Error wrapped in IndexError::Io.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
            perms.set_mode(0o555); // r-xr-xr-x — no write
            std::fs::set_permissions(dir.path(), perms).unwrap();

            let target = dir.path().join("nope/.lory");
            let result = IndexStore::open_or_create(&target);
            let err = match result {
                Ok(_) => panic!("expected open_or_create to fail on read-only parent"),
                Err(e) => e,
            };
            match err {
                super::super::IndexError::Io {
                    path,
                    operation,
                    source,
                } => {
                    assert_eq!(operation, "create_dir_all");
                    assert!(path.ends_with(".lory"));
                    // PermissionDenied is the usual kind, but some filesystems
                    // report it differently — just assert the error is non-empty.
                    let _ = source.kind();
                }
                other => panic!("expected IndexError::Io, got {other:?}"),
            }

            // Restore write perms so the tempdir can be cleaned up.
            let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(dir.path(), perms).unwrap();
        }
    }

    #[test]
    fn batch_query_rejects_oversized_path_list() {
        // query_constraints_batch with > MAX_BATCH_PATHS paths should return
        // IndexError::SyncError tagged with batch_query.
        let store = IndexStore::open_in_memory().unwrap();
        let paths: Vec<String> = (0..=MAX_BATCH_PATHS)
            .map(|i| format!("file{i}.rs"))
            .collect();
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let result = store.query_constraints_batch(&path_refs);
        match result {
            Err(super::super::IndexError::SyncError { operation, details }) => {
                assert_eq!(operation, "batch_query");
                assert!(details.contains("batch query limited"));
            }
            Err(other) => panic!("expected SyncError, got {other:?}"),
            Ok(_) => panic!("expected batch_query limit to reject the oversized list"),
        }
    }

    // ── New tests: child table deduplication & rebuild ────────────────

    #[test]
    fn drop_and_rebuild_clears_all_data() {
        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .insert_atom(&test_atom("aaa1111aaa1111", &["src/main.rs"]))
            .unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);

        store.drop_and_rebuild().unwrap();
        assert_eq!(
            store.atom_count().unwrap(),
            0,
            "drop_and_rebuild should leave a clean schema"
        );

        // Schema still works after rebuild.
        store
            .insert_atom(&test_atom("bbb2222bbb2222", &["src/other.rs"]))
            .unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);
    }

    #[test]
    fn insert_atoms_empty_slice_is_noop() {
        let mut store = IndexStore::open_in_memory().unwrap();
        store.insert_atoms(&[]).unwrap();
        assert_eq!(store.atom_count().unwrap(), 0);
    }

    #[test]
    fn query_file_coverage_returns_empty_for_unknown_path() {
        let store = IndexStore::open_in_memory().unwrap();
        let rows = store.query_file_coverage("nothing/here/").unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn insert_atom_with_same_commit_hash_twice_is_idempotent() {
        // Re-inserting the same atom must not duplicate child records — the
        // store treats commit_hash as unique.
        let mut store = IndexStore::open_in_memory().unwrap();
        let atom = full_test_atom();
        store.insert_atom(&atom).unwrap();
        store.insert_atom(&atom).unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);

        let constraints = store.query_constraints("src/auth/").unwrap();
        assert_eq!(
            constraints.len(),
            2,
            "expected the 2 unique constraints, not 4 (the child rows should dedup by commit)"
        );
    }

    // ── New tests: more I/O error simulation (lory-6443) ──────────────

    #[test]
    fn open_or_create_fails_when_target_is_a_file() {
        // If `.lory` already exists as a regular file, create_dir_all must
        // fail with an Io error carrying the relevant path and operation.
        let dir = tempfile::tempdir().unwrap();
        let lory_path = dir.path().join(".lory");
        std::fs::write(&lory_path, b"").expect("failed to write fake .lory file");

        let result = IndexStore::open_or_create(&lory_path);
        match result {
            Err(super::super::IndexError::Io {
                operation, path, ..
            }) => {
                assert_eq!(operation, "create_dir_all");
                assert_eq!(path, lory_path);
            }
            Err(other) => panic!("expected Io error, got {other:?}"),
            Ok(_) => panic!("expected open_or_create to fail when target is a regular file"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn open_or_create_fails_when_cannot_open_db_file() {
        // Parent dir is read-only, .lory pre-exists as a directory (so
        // create_dir_all succeeds), but index.db cannot be created inside
        // it — SQLite returns an error that surfaces as IndexError::Sqlite.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let lory_path = dir.path().join(".lory");
        std::fs::create_dir(&lory_path).unwrap();
        let mut perms = std::fs::metadata(&lory_path).unwrap().permissions();
        perms.set_mode(0o555); // r-xr-xr-x
        std::fs::set_permissions(&lory_path, perms).unwrap();

        let result = IndexStore::open_or_create(&lory_path);
        assert!(
            result.is_err(),
            "expected IndexStore::open_or_create to fail when the .lory directory is read-only",
        );

        // Restore perms so the tempdir can be cleaned up.
        let mut perms = std::fs::metadata(&lory_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&lory_path, perms).unwrap();
    }

    #[test]
    fn insert_atom_propagates_sqlite_error_on_corrupt_schema() {
        // After drop_and_rebuild, the store is usable again. Negative test:
        // manually close and reopen in a path that has a corrupted .lory file.
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join(".lory");
        std::fs::create_dir(&lory_dir).unwrap();
        // Write garbage instead of a valid SQLite header.
        std::fs::write(lory_dir.join("index.db"), b"not a real sqlite file").unwrap();

        let result = IndexStore::open_or_create(&lory_dir);
        // SQLite will refuse to open the file, returning an Sqlite error.
        match result {
            Err(super::super::IndexError::Sqlite(_)) => {}
            Err(super::super::IndexError::Io { .. }) => {
                // Some platforms may report this as IO instead — acceptable.
            }
            Err(other) => panic!("expected Sqlite or Io error, got {other:?}"),
            Ok(_) => panic!("expected open to fail on corrupted index.db"),
        }
    }

    #[test]
    fn open_or_create_and_reopen_preserves_atoms() {
        // Persistent open_or_create round-trip: insert, drop, reopen, verify.
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join(".lory");
        {
            let mut store = IndexStore::open_or_create(&lory_dir).unwrap();
            store
                .insert_atom(&test_atom("persist1persist1", &["src/a.rs"]))
                .unwrap();
        }
        // Reopen in a fresh process-equivalent scope.
        let store = IndexStore::open_or_create(&lory_dir).unwrap();
        assert_eq!(store.atom_count().unwrap(), 1);
        let results = store.query_by_path("src/a.rs", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].commit_hash, "persist1persist1");
    }
}
