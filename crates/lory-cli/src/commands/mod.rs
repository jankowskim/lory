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
pub mod export;
pub mod format;
pub mod init;
pub mod preflight;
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

/// Parse a date string that may be either ISO 8601 (YYYY-MM-DD) or a natural
/// language expression like "yesterday", "last week", "2 months ago", etc.
///
/// Month/year approximations use 30/365 days respectively (not calendar-precise).
///
/// Returns a `NaiveDate` on success, or an error message on failure.
pub fn parse_date(s: &str) -> Result<chrono::NaiveDate, String> {
    // Try ISO 8601 first
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(date);
    }

    let today = chrono::Utc::now().date_naive();
    let lower = s.trim().to_lowercase();

    // Simple natural language expressions
    match lower.as_str() {
        "today" => return Ok(today),
        "yesterday" => return Ok(today - chrono::Duration::days(1)),
        "last week" => return Ok(today - chrono::Duration::weeks(1)),
        "last month" => return Ok(today - chrono::Duration::days(30)),
        "last year" => return Ok(today - chrono::Duration::days(365)),
        _ => {}
    }

    // "<N> <unit> ago" pattern
    if let Some(rest) = lower.strip_suffix(" ago") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() == 2 {
            if let Ok(n) = parts[0].parse::<i64>() {
                if n <= 0 {
                    return Err(format!(
                        "invalid --since date {s:?}: number must be positive"
                    ));
                }
                let days = match parts[1].trim_end_matches('s') {
                    "day" => Some(n),
                    "week" => Some(n * 7),
                    "month" => Some(n * 30),
                    "year" => Some(n * 365),
                    _ => None,
                };
                if let Some(d) = days {
                    return Ok(today - chrono::Duration::days(d));
                }
            }
        }
    }

    Err(format!(
        "invalid --since date {s:?}: expected YYYY-MM-DD or natural language (e.g., 'yesterday', '2 weeks ago')"
    ))
}

/// Parse an optional `--since` string into a `DateTime<Utc>`, or `None` if absent.
///
/// Shared by `context`, `export`, and any future command with a `--since` flag.
pub fn parse_since(
    since: &Option<String>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, lory_core::LoryError> {
    let Some(s) = since else { return Ok(None) };
    let date = parse_date(s).map_err(|msg| {
        lory_core::git::GitError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))
    })?;
    Ok(Some(
        date.and_hms_opt(0, 0, 0)
            .expect("midnight is always valid")
            .and_utc(),
    ))
}

/// Sort and deduplicate a Vec by a key function.
///
/// Sorts by the key, then removes adjacent duplicates with the same key.
pub fn sort_dedup_by_key<T, K: Ord>(items: &mut Vec<T>, key_fn: impl Fn(&T) -> K) {
    items.sort_by_key(|item| key_fn(item));
    items.dedup_by(|a, b| key_fn(a) == key_fn(b));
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
            // Do NOT guess whether a path is a directory based on dots.
            // The dot heuristic mis-classified extensionless files like
            // "Makefile" as directories (lory-234).  Let the query layer
            // handle prefix vs exact matching instead.
            rel.to_string_lossy().to_string()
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

    // ── parse_date ──────────────────────────────────────────────────

    #[test]
    fn parse_date_iso8601() {
        assert_eq!(
            parse_date("2024-03-15").unwrap(),
            chrono::NaiveDate::from_ymd_opt(2024, 3, 15).unwrap()
        );
    }

    #[test]
    fn parse_date_yesterday() {
        let today = chrono::Utc::now().date_naive();
        assert_eq!(
            parse_date("yesterday").unwrap(),
            today - chrono::Duration::days(1)
        );
    }

    #[test]
    fn parse_date_last_week() {
        let today = chrono::Utc::now().date_naive();
        assert_eq!(
            parse_date("last week").unwrap(),
            today - chrono::Duration::weeks(1)
        );
    }

    #[test]
    fn parse_date_n_days_ago() {
        let today = chrono::Utc::now().date_naive();
        assert_eq!(
            parse_date("3 days ago").unwrap(),
            today - chrono::Duration::days(3)
        );
    }

    #[test]
    fn parse_date_n_weeks_ago() {
        let today = chrono::Utc::now().date_naive();
        assert_eq!(
            parse_date("2 weeks ago").unwrap(),
            today - chrono::Duration::weeks(2)
        );
    }

    #[test]
    fn parse_date_n_months_ago() {
        let today = chrono::Utc::now().date_naive();
        assert_eq!(
            parse_date("6 months ago").unwrap(),
            today - chrono::Duration::days(180)
        );
    }

    #[test]
    fn parse_date_invalid() {
        assert!(parse_date("not a date").is_err());
        assert!(parse_date("").is_err());
    }
}
