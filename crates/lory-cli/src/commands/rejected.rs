//! `lory rejected` — show rejected alternatives for given paths.
//!
//! Displays `Rejected:` trailers to help agents avoid re-proposing
//! previously considered and discarded approaches.
//! See spec Section 8: `lory rejected <paths...>`.

use super::Format;
use crate::commands::format::format_rejections;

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
    super::run_query_command(
        &args.paths,
        args.max_tokens,
        args.format,
        no_index,
        "rejected alternatives",
        |engine, path_refs| engine.rejected_batch(path_refs, args.keyword.as_deref(), since_dt),
        |r| (r.record.commit_hash.clone(), r.record.alternative.clone()),
        format_rejections,
    )
}
