//! `lory context` — query decision context for given file paths.
//!
//! Primary command for AI agents. Returns relevant LoryAtom records scoped
//! to the specified paths, ranked by relevance and trimmed to token budget.
//! See spec Section 8: `lory context <paths...>`.

use clap::Args as ClapArgs;

use super::Format;
use crate::commands::format::{format_atoms_scored, format_no_results};
use lory_core::query::engine::QueryOpts;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// File or directory paths to query context for
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

    /// Only include atoms after this date (ISO 8601, e.g. 2024-01-01)
    #[arg(long)]
    pub since: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    // Parse --since upfront so we fail fast on invalid dates
    let since_dt = if let Some(ref since) = args.since {
        let date = chrono::NaiveDate::parse_from_str(since, "%Y-%m-%d").map_err(|_| {
            lory_core::git::GitError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid --since date {since:?}: expected YYYY-MM-DD"),
            ))
        })?;
        Some(
            date.and_hms_opt(0, 0, 0)
                .expect("midnight is always valid")
                .and_utc(),
        )
    } else {
        None
    };

    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root);

    let opts = QueryOpts {
        max_tokens: Some(args.max_tokens),
        since: since_dt,
        ..Default::default()
    };

    // Query each path and merge results.
    // TODO(lory-dfrb): When multiple paths overlap (e.g. "src/" and "src/auth/"),
    // the same atom can be returned by both queries. The post-loop dedup below
    // handles this by commit_hash, but ideally the QueryEngine would accept
    // multiple paths in a single call and deduplicate at the query level,
    // avoiding redundant SQL round-trips and intermediate allocations.
    let mut all_atoms = Vec::new();
    for path in &query_paths {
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

    let atoms: Vec<_> = all_atoms.iter().map(|sa| &sa.atom).collect();
    println!("{}", format_atoms_scored(&atoms, args.format));
    Ok(())
}
