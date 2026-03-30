//! `lory directives` — show forward-looking directives for given paths.
//!
//! Displays `Lory-Directive` trailers containing instructions left by
//! previous developers for future work on these files.
//! See spec Section 8: `lory directives <paths...>`.

use clap::Args as ClapArgs;

use super::Format;
use crate::commands::format::{apply_token_budget, format_directives, format_no_results_named};

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// File paths to query directives for
    #[arg(required = true)]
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
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root);

    let mut all_results = Vec::new();
    for path in &query_paths {
        let results = engine.directives(path)?;
        all_results.extend(results);
    }
    all_results.sort_by(|a, b| a.record.commit_hash.cmp(&b.record.commit_hash).then(a.record.content.cmp(&b.record.content)));
    all_results.dedup_by(|a, b| a.record.commit_hash == b.record.commit_hash && a.record.content == b.record.content);

    if all_results.is_empty() {
        let paths_display = args.paths.join(", ");
        println!(
            "{}",
            format_no_results_named("directives", &paths_display, args.format)
        );
        return Ok(());
    }

    let output = format_directives(&all_results, &args.paths, args.format);
    println!("{}", apply_token_budget(output, args.max_tokens));
    Ok(())
}
