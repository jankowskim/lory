//! CLI command modules — one per subcommand.
//!
//! Each module defines an `Args` struct (clap derive) and a `run()` function.
//! See spec Section 8 (CLI Interface) for the full command reference.

pub mod backfill;
pub mod commit;
pub mod completions;
pub mod constraints;
pub mod context;
pub mod coverage;
pub mod directives;
pub mod doctor;
pub mod format;
pub mod init;
pub mod rejected;
pub mod review;
pub mod stale;
pub mod validate;

use std::path::{Component, Path, PathBuf};

use lory_core::config::load_config;
use lory_core::git::parser::GitParser;
use lory_core::index::store::IndexStore;
use lory_core::index::sync::IndexSync;
use lory_core::query::engine::QueryEngine;

/// Output format for CLI commands.
///
/// Maps to [`lory_core::query::OutputFormat`] but is a separate type
/// for clap derive compatibility.
#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub enum Format {
    /// Human-readable text (default)
    #[default]
    Human,
    /// Structured JSON
    Json,
    /// Minimal, high-density text optimized for agent context windows
    Compact,
}

/// Auto-init the lory index and return a configured `QueryEngine`.
///
/// When `no_index` is true, scans git into an in-memory SQLite index (nothing
/// written to disk). This is slower but avoids creating any persistent state.
///
/// Otherwise creates/opens `.lory/index.db`, runs incremental sync, and returns
/// an engine backed by the persistent index.
pub fn ensure_lory_ready(no_index: bool) -> Result<(QueryEngine, PathBuf), lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let parser = GitParser::open(&cwd)?;
    let repo_root = parser.workdir()?;

    if no_index {
        // In-memory index: scan entire git history, discard on exit.
        let store = IndexStore::open_in_memory()?;
        let mut sync = IndexSync::new(parser, store);
        sync.full_scan()?;
        let config = lory_core::config::LoryConfig::default();
        return Ok((QueryEngine::new(sync.into_store(), config), repo_root));
    }

    let lory_dir = repo_root.join(".lory");
    let store = IndexStore::open_or_create(&lory_dir)?;
    let mut sync = IndexSync::new(parser, store);
    sync.ensure_current()?;

    let config = load_config(&lory_dir)?;
    Ok((QueryEngine::new(sync.into_store(), config), repo_root))
}

/// Normalize user-supplied paths to be relative to the repo root.
///
/// Resolves `.` and `..` without filesystem access, then strips the repo root prefix.
pub fn normalize_query_paths(paths: &[String], repo_root: &Path) -> Vec<String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    paths
        .iter()
        .map(|p| {
            let abs = if Path::new(p).is_absolute() {
                normalize_path(Path::new(p))
            } else {
                normalize_path(&cwd.join(p))
            };
            let rel = abs.strip_prefix(repo_root).unwrap_or(Path::new(p));
            let s = rel.to_string_lossy().to_string();
            // Do NOT guess whether a path is a directory based on dots.
            // The dot heuristic mis-classified extensionless files like
            // "Makefile" as directories (lory-234).  Let the query layer
            // handle prefix vs exact matching instead.
            s
        })
        .collect()
}

/// Normalize a path by resolving `.` and `..` components without touching the filesystem.
fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if matches!(components.last(), Some(Component::Normal(_))) {
                    components.pop();
                }
            }
            Component::CurDir => {}
            other => components.push(other),
        }
    }
    components.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_resolves_dotdot() {
        assert_eq!(normalize_path(Path::new("a/b/../c")), PathBuf::from("a/c"));
    }

    #[test]
    fn normalize_resolves_dot() {
        assert_eq!(
            normalize_path(Path::new("a/./b/./c")),
            PathBuf::from("a/b/c")
        );
    }

    #[test]
    fn normalize_handles_multiple_dotdot() {
        assert_eq!(
            normalize_path(Path::new("a/b/c/../../d")),
            PathBuf::from("a/d")
        );
    }

    #[test]
    fn normalize_preserves_absolute() {
        assert_eq!(
            normalize_path(Path::new("/a/b/../c")),
            PathBuf::from("/a/c")
        );
    }
}
