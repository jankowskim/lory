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

use lory_core::query::engine::QueryEngine;

/// The outcome of a CLI subcommand that ran successfully from the
/// library's point of view. Commands that merely *compute and print*
/// always return `Success`; commands that *gate CI on findings*
/// (review, preflight, validate) return `Findings` when they produced
/// a non-empty issue list but did not otherwise fail.
///
/// Previously these commands abused `LoryError::ReviewViolation` as a
/// back-channel signal for "non-zero exit without an error prefix",
/// which forced `main()` to pattern-match on a success outcome inside
/// an `Err` arm. With this enum, `main()`'s top-level match reads
/// directly: `Ok(Success)` → 0, `Ok(Findings)` → 1, `Err(_)` → 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Command ran and everything checked out. Process should exit 0.
    Success,
    /// Command ran successfully but found issues the user cares about
    /// (review violations, failed commit validations, preflight
    /// failures). Any user-facing message has already been printed to
    /// stdout/stderr by the command itself; `main()` just needs to
    /// exit with status 1.
    Findings,
}

/// Output format for CLI commands.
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
pub(crate) fn ensure_lory_ready(
    no_index: bool,
) -> Result<(QueryEngine, PathBuf), lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    QueryEngine::from_repo(&cwd, no_index)
}

/// Parse an optional `--since` string into a `DateTime<Utc>`, or `None` if absent.
///
/// Delegates to `lory_core::date::parse_since` for unified date parsing
/// (supports ISO 8601 and natural language like "yesterday", "2 weeks ago").
pub(crate) fn parse_since(
    since: &Option<String>,
) -> Result<Option<lory_core::time::Timestamp>, lory_core::LoryError> {
    Ok(lory_core::date::parse_since(since.as_deref())?)
}

/// Serialize `value` as pretty JSON, falling back to a valid JSON error
/// object if serialization fails.
///
/// Five `--format json` call sites previously split between three broken
/// patterns: `.unwrap_or_default()` (emits an empty string — invalid
/// JSON), `format!("{{\"error\": \"{e}\"}}")` (not escape-safe for error
/// messages containing `"` or `\`), and a couple of inline variants.
/// This helper collapses them onto one implementation whose fallback is
/// built with `serde_json::json!`, so any escaping stays correct for
/// JSON-consuming callers even in the serialization-failure edge
/// (lory-o17d).
///
/// Serialization failure is extraordinarily unlikely for the types that
/// flow through here (plain structs with string-keyed maps), but a
/// future contributor adding e.g. a float-keyed map would otherwise
/// silently break every `lory X --format json | jq` pipeline.
pub(crate) fn json_pretty_or_error<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() }).to_string())
}

/// Sort and deduplicate a Vec by a key function.
///
/// Sorts by the key, then removes adjacent duplicates with the same key.
///
/// The CLI query commands (`constraints`, `rejected`, `directives`) went
/// through [`run_query_command`] — not this helper — specifically so they
/// could compare by borrowed `&str` keys without cloning (lory-czb0). This
/// helper remains for commands whose key type is cheap-to-clone (e.g.
/// [`stale`](self::stale), which keys by a single commit hash).
pub(crate) fn sort_dedup_by_key<T, K: Ord>(items: &mut Vec<T>, key_fn: impl Fn(&T) -> K) {
    items.sort_by_key(|item| key_fn(item));
    items.dedup_by(|a, b| key_fn(a) == key_fn(b));
}

/// Normalize user-supplied paths to be relative to the repo root.
///
/// Resolves `.` and `..` without filesystem access, then strips the repo root prefix.
pub(crate) fn normalize_query_paths(
    paths: &[String],
    repo_root: &Path,
) -> Result<Vec<String>, lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    Ok(paths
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
        .collect())
}

/// Shared run-loop for batch query CLI commands (`constraints`, `rejected`,
/// `directives`).
///
/// Each of those commands followed the same 20-line recipe: normalize paths,
/// run a batch query, sort/dedup, print the "no results" message or format and
/// budget-trim the output. This helper captures the recipe behind closures
/// so each command file only specifies what actually differs.
///
/// The sort/dedup pair takes two closures (`cmp`, `eq`) rather than a single
/// `key_fn: Fn(&T) -> K`. That lets callers compare by borrowed `&str` fields
/// without per-comparison `String` clones (lory-czb0). A `Fn(&T) -> K` closure
/// cannot return data borrowed from its argument because the return type `K`
/// is a single, unconstrained lifetime — expressing the HRTB cleanly is not
/// worth the ergonomics cost.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_query_command<T, Q, C, E, F>(
    paths: &[String],
    max_tokens: u32,
    format: Format,
    no_index: bool,
    label: &str,
    query: Q,
    cmp: C,
    eq: E,
    format_results: F,
) -> Result<(), lory_core::LoryError>
where
    Q: FnOnce(&QueryEngine, &[&str]) -> Result<Vec<T>, lory_core::index::IndexError>,
    C: Fn(&T, &T) -> std::cmp::Ordering,
    E: Fn(&T, &T) -> bool,
    F: FnOnce(&[T], &[String], Format, u32) -> String,
{
    let (engine, repo_root) = ensure_lory_ready(no_index)?;
    let query_paths = normalize_query_paths(paths, &repo_root)?;
    let path_refs: Vec<&str> = query_paths.iter().map(String::as_str).collect();

    let mut results = query(&engine, &path_refs)?;
    results.sort_by(&cmp);
    results.dedup_by(|a, b| eq(a, b));

    // JSON goes through the formatter even when nothing matched, so it keeps
    // its object shape with an empty list: a consumer reading `.constraints`
    // would otherwise break exactly when the list is empty (lory-lu9z).
    if results.is_empty() && !matches!(format, Format::Json) {
        let paths_display = paths.join(", ");
        println!(
            "{}",
            format::format_no_results_named(label, &paths_display, format)
        );
        return Ok(());
    }

    // The formatter applies the budget itself: text formats are cut at a
    // line boundary, JSON drops trailing results so it still parses
    // (lory-3gto).
    println!("{}", format_results(&results, paths, format, max_tokens));
    Ok(())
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

    // ── parse_since (delegates to lory_core::date) ───────────────────

    #[test]
    fn parse_since_iso8601() {
        let result = parse_since(&Some("2024-03-15".to_string()))
            .unwrap()
            .unwrap();
        assert_eq!(
            lory_core::time::utc_date(result),
            jiff::civil::date(2024, 3, 15)
        );
    }

    #[test]
    fn parse_since_yesterday() {
        let result = parse_since(&Some("yesterday".to_string()))
            .unwrap()
            .unwrap();
        let today = lory_core::time::today_utc();
        assert_eq!(
            lory_core::time::utc_date(result),
            today.yesterday().unwrap()
        );
    }

    #[test]
    fn parse_since_none() {
        assert!(parse_since(&None).unwrap().is_none());
    }

    #[test]
    fn parse_since_invalid() {
        assert!(parse_since(&Some("not a date".to_string())).is_err());
    }
}
