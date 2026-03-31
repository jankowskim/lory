//! `lory constraints` — list active constraints affecting given paths.
//!
//! Extracts and displays `Lory-Constraint` trailers relevant to the queried files.
//! See spec Section 8: `lory constraints <paths...>`.

use super::Format;
use crate::commands::format::{apply_token_budget, format_constraints, format_no_results_named};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// File paths to query constraints for
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

    /// Include stale constraints (older than staleness threshold)
    #[arg(long)]
    pub include_stale: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root);

    let mut all_results = Vec::new();
    for path in &query_paths {
        let results = engine.constraints(path, args.include_stale)?;
        all_results.extend(results);
    }
    super::sort_dedup_by_key(&mut all_results, |r| {
        (r.record.commit_hash.clone(), r.record.content.clone())
    });

    if all_results.is_empty() {
        let paths_display = args.paths.join(", ");
        println!(
            "{}",
            format_no_results_named("constraints", &paths_display, args.format)
        );
        return Ok(());
    }

    let output = format_constraints(&all_results, &args.paths, args.format);
    println!("{}", apply_token_budget(output, args.max_tokens));
    Ok(())
}
