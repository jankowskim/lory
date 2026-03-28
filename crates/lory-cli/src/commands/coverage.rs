//! `lory coverage` — report lory coverage statistics.
//!
//! Analyzes what percentage of commits have structured decision context,
//! broken down by path, author, and time period.
//! See spec Section 8: `lory coverage`.

use clap::Args as ClapArgs;

use super::Format;
use crate::commands::format::{apply_token_budget, format_coverage};

#[derive(Debug, ClapArgs)]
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
        super::normalize_query_paths(&args.paths, &repo_root)
    };

    // Merge coverage reports from all paths
    let mut all_covered = Vec::new();
    let mut all_uncovered = Vec::new();
    for path in &query_paths {
        let r = engine.coverage(path)?;
        all_covered.extend(r.covered);
        all_uncovered.extend(r.uncovered);
    }
    // Deduplicate covered files by path
    all_covered.sort_by(|a, b| a.path.cmp(&b.path));
    all_covered.dedup_by(|a, b| a.path == b.path);
    all_uncovered.sort();
    all_uncovered.dedup();

    let total_files = all_covered.len() + all_uncovered.len();
    let coverage_pct = if total_files == 0 {
        0.0
    } else {
        #[allow(clippy::cast_precision_loss)] // file counts never exceed 2^52
        {
            all_covered.len() as f64 / total_files as f64 * 100.0
        }
    };

    let report = lory_core::query::engine::CoverageReport {
        total_files,
        coverage_pct,
        covered: all_covered,
        uncovered: all_uncovered,
    };
    let output = format_coverage(&report, args.format);
    println!("{}", apply_token_budget(output, args.max_tokens));
    Ok(())
}
