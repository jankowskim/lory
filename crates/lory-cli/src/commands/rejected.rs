//! `lory rejected` — show rejected alternatives for given paths.
//!
//! Displays `Rejected:` trailers to help agents avoid re-proposing
//! previously considered and discarded approaches.
//! See spec Section 8: `lory rejected <paths...>`.

use super::Format;
use crate::commands::format::{apply_token_budget, format_no_results_named, format_rejections};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// File paths to query rejected alternatives for
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

    /// Filter by keyword (case-insensitive match in alternative or reason)
    #[arg(long)]
    pub keyword: Option<String>,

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
    let mut all_results = engine.rejected_batch(&path_refs, args.keyword.as_deref())?;

    if let Some(since) = since_dt {
        all_results.retain(|r| {
            chrono::DateTime::parse_from_rfc3339(&r.record.timestamp)
                .map(|t| t >= since)
                .unwrap_or(true)
        });
    }
    super::sort_dedup_by_key(&mut all_results, |r| {
        (r.record.commit_hash.clone(), r.record.alternative.clone())
    });

    if all_results.is_empty() {
        let paths_display = args.paths.join(", ");
        println!(
            "{}",
            format_no_results_named("rejected alternatives", &paths_display, args.format)
        );
        return Ok(());
    }

    let output = format_rejections(&all_results, &args.paths, args.format);
    println!("{}", apply_token_budget(output, args.max_tokens));
    Ok(())
}
