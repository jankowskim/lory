//! `lory review` — check changes against decision context and report violations.
//!
//! Compares a diff against the indexed constraints, rejections, and directives
//! and reports findings. Designed for CI enforcement: exits with code 1 when
//! violations are found.

use lory_core::git::parser::GitParser;
use lory_core::review::ReviewReport;

use super::Format;
use crate::commands::format::{apply_token_budget, format_review_report};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Base ref to compare against (default: auto-detect merge base with main/master)
    #[arg(long, conflicts_with = "staged")]
    pub base: Option<String>,

    /// Review only staged changes (index vs HEAD)
    #[arg(long, conflicts_with = "base")]
    pub staged: bool,

    /// Exit with code 1 on warnings too, not just violations
    #[arg(long)]
    pub strict: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,

    /// Maximum output token budget
    #[arg(long, default_value = "4000")]
    pub max_tokens: u32,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let parser = GitParser::open(&repo_root)?;

    // Compute diff and labels.
    let (diff, base_ref, head_ref) = if args.staged {
        let dc = parser.diff_staged()?;
        (dc, "HEAD".to_string(), "staged".to_string())
    } else {
        let base = match &args.base {
            Some(b) => {
                if !GitParser::validate_git_ref(b) {
                    return Err(lory_core::LoryError::Git(
                        lory_core::git::GitError::InvalidRef(b.clone()),
                    ));
                }
                b.clone()
            }
            None => parser.auto_merge_base()?,
        };
        let dc = parser.diff_between(&base, "HEAD")?;
        (dc, base, "HEAD".to_string())
    };

    // Handle empty diff.
    if diff.file_diffs.is_empty() {
        match args.format {
            Format::Json => {
                let empty = ReviewReport {
                    base_ref,
                    head_ref,
                    changed_files: vec![],
                    findings: vec![],
                    violation_count: 0,
                    warning_count: 0,
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&empty).unwrap_or_default()
                );
            }
            _ => println!("No changes to review."),
        }
        return Ok(());
    }

    // Run the review.
    let report = lory_core::review::checker::run_review(&engine, &diff, &base_ref, &head_ref)?;

    // Format and print.
    let output = format_review_report(&report, args.format);
    let budgeted = apply_token_budget(output, args.max_tokens);
    println!("{budgeted}");

    // Return error for violations (or warnings in strict mode) so main()
    // prints the error and exits with code 1.
    if report.violation_count > 0 {
        return Err(lory_core::LoryError::Git(
            lory_core::git::GitError::Internal(format!(
                "review found {} violation(s)",
                report.violation_count
            )),
        ));
    }
    if args.strict && report.warning_count > 0 {
        return Err(lory_core::LoryError::Git(
            lory_core::git::GitError::Internal(format!(
                "review found {} warning(s) (strict mode)",
                report.warning_count
            )),
        ));
    }

    Ok(())
}
