//! `lory constraints` — list active constraints affecting given paths.
//!
//! Extracts and displays `Constraint:` trailers relevant to the queried files.
//! See spec Section 8: `lory constraints <paths...>`.

use super::Format;
use crate::commands::format::format_constraints;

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
    super::run_query_command(
        &args.paths,
        args.max_tokens,
        args.format,
        no_index,
        "constraints",
        |engine, path_refs| engine.constraints_batch(path_refs, args.include_stale, since_dt),
        |a, b| {
            a.record
                .commit_hash
                .cmp(&b.record.commit_hash)
                .then_with(|| a.record.content.cmp(&b.record.content))
        },
        |a, b| a.record.commit_hash == b.record.commit_hash && a.record.content == b.record.content,
        format_constraints,
    )
}
