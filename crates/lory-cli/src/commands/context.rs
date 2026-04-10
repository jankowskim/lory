//! `lory context` — query decision context for given file paths.
//!
//! Primary command for AI agents. Returns relevant LoryAtom records scoped
//! to the specified paths, ranked by relevance and trimmed to token budget.
//! See spec Section 8: `lory context <paths...>`.

use super::Format;
use crate::commands::format::{format_atoms_scored, format_no_results};
use lory_core::query::engine::QueryOpts;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// File or directory paths to query context for
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

    /// Only include atoms after this date (e.g. 2024-01-01, yesterday, '2 weeks ago')
    #[arg(long)]
    pub since: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let since_dt = super::parse_since(&args.since)?;

    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root)?;

    let opts = QueryOpts {
        max_tokens: Some(args.max_tokens),
        since: since_dt,
    };

    // Filter out paths already covered by a broader parent path to avoid
    // redundant SQL round-trips (e.g. "src/auth/" is covered by "src/").
    let deduped = dedup_overlapping_paths(&query_paths);

    // Query each path and merge results.
    let mut all_atoms = Vec::new();
    for path in deduped {
        let result = engine.context(path, &opts)?;
        all_atoms.extend(result.atoms);
    }

    // Deduplicate by commit hash (multiple paths might match the same commit)
    all_atoms.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = std::collections::HashSet::new();
    all_atoms.retain(|a| seen.insert(a.atom.commit_hash.clone()));

    if all_atoms.is_empty() {
        let paths_display = args.paths.join(", ");
        println!("{}", format_no_results(&paths_display, args.format));
        return Ok(());
    }

    let scored_refs: Vec<_> = all_atoms.iter().collect();
    println!("{}", format_atoms_scored(&scored_refs, args.format));
    Ok(())
}

/// Remove paths that are subpaths of other paths in the set.
/// e.g., `["src/", "src/auth/", "lib/"]` becomes `["src/", "lib/"]`.
fn dedup_overlapping_paths(paths: &[String]) -> Vec<&str> {
    let mut sorted: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
    sorted.sort();
    let mut result = Vec::new();
    for path in &sorted {
        // Check if this path is already covered by the last accepted path
        let dominated = result.last().is_some_and(|&parent: &&str| {
            path.starts_with(parent)
                && (parent.ends_with('/') || path.as_bytes().get(parent.len()) == Some(&b'/'))
        });
        if !dominated {
            result.push(path);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_removes_subpaths() {
        let paths = vec!["src/".into(), "src/auth/".into(), "lib/".into()];
        let result = dedup_overlapping_paths(&paths);
        assert_eq!(result, vec!["lib/", "src/"]);
    }

    #[test]
    fn dedup_no_overlap() {
        let paths = vec!["src/".into(), "lib/".into(), "tests/".into()];
        let result = dedup_overlapping_paths(&paths);
        assert_eq!(result, vec!["lib/", "src/", "tests/"]);
    }

    #[test]
    fn dedup_exact_duplicate() {
        let paths = vec!["src/".into(), "src/".into()];
        let result = dedup_overlapping_paths(&paths);
        assert_eq!(result, vec!["src/"]);
    }

    #[test]
    fn dedup_partial_prefix_not_removed() {
        // "src/a" should NOT dominate "src/ab" (not a directory boundary)
        let paths = vec!["src/a".into(), "src/ab".into()];
        let result = dedup_overlapping_paths(&paths);
        assert_eq!(result, vec!["src/a", "src/ab"]);
    }
}
