//! `lory constraints` — list active constraints affecting given paths.
//!
//! Extracts and displays `Constraint:` trailers relevant to the queried files.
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

    /// Only include records after this date (e.g. 2024-01-01, yesterday, '2 weeks ago')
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

    let path_refs: Vec<&str> = query_paths.iter().map(|s| s.as_str()).collect();
    let mut all_results = engine.constraints_batch(&path_refs, args.include_stale)?;

    if let Some(since) = since_dt {
        all_results.retain(|r| {
            chrono::DateTime::parse_from_rfc3339(&r.record.timestamp)
                .map(|t| t >= since)
                .unwrap_or(true)
        });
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
