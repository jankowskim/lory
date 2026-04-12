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
        |a, b| {
            a.record
                .commit_hash
                .cmp(&b.record.commit_hash)
                .then_with(|| a.record.alternative.cmp(&b.record.alternative))
        },
        |a, b| {
            a.record.commit_hash == b.record.commit_hash
                && a.record.alternative == b.record.alternative
        },
        format_rejections,
    )
}
