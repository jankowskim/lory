//! `lory directives` — show forward-looking directives for given paths.
//!
//! Displays `Directive:` trailers containing instructions left by
//! previous developers for future work on these files.
//! See spec Section 8: `lory directives <paths...>`.

use super::Format;
use crate::commands::format::format_directives;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// File paths to query directives for
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Maximum token budget for output
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,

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
        "directives",
        |engine, path_refs| engine.directives_batch(path_refs, since_dt),
        |a, b| {
            a.record
                .commit_hash
                .cmp(&b.record.commit_hash)
                .then_with(|| a.record.content.cmp(&b.record.content))
        },
        |a, b| a.record.commit_hash == b.record.commit_hash && a.record.content == b.record.content,
        format_directives,
    )
}
