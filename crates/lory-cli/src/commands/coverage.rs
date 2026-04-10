//! `lory coverage` — report lory coverage statistics.
//!
//! Analyzes what percentage of commits have structured decision context,
//! broken down by path, author, and time period.
//! See spec Section 8: `lory coverage`.

use super::Format;
use crate::commands::format::{apply_token_budget, format_coverage};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Limit coverage report to specific paths
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;

    // Default to repo root if no paths given
    let query_paths = if args.paths.is_empty() {
        vec![".".to_string()]
    } else {
        super::normalize_query_paths(&args.paths, &repo_root)?
    };

    let path_refs: Vec<&str> = query_paths.iter().map(String::as_str).collect();
    let report = engine.coverage_multi(&path_refs)?;
    let output = format_coverage(&report, args.format);
    println!("{}", apply_token_budget(output, args.max_tokens));
    Ok(())
}
