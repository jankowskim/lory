//! `lory preflight` — combined pre-PR check.
//!
//! Runs validate, stale, coverage, and review in one command and reports
//! a pass/fail summary. Delegates to `lory_core::preflight` for the
//! orchestration logic.

use lory_core::git::parser::GitParser;
use lory_core::preflight::{CheckStatus, run_preflight};

use super::Format;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Exit with non-zero code on any finding (for CI integration)
    #[arg(long)]
    pub strict: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let parser = GitParser::open(&repo_root)?;

    let report = run_preflight(&engine, &parser);

    let overall = if report.passed() {
        "PASS"
    } else {
        "ISSUES FOUND"
    };

    match args.format {
        Format::Json => {
            let sections: Vec<String> = report
                .checks
                .iter()
                .map(|c| {
                    let tag = match &c.status {
                        CheckStatus::Pass => "PASS",
                        CheckStatus::Warn => "WARN",
                        CheckStatus::Fail => "FAIL",
                        CheckStatus::Err(_) => "ERR",
                        CheckStatus::Skip(_) => "SKIP",
                    };
                    format!("[{tag}] {}: {}", c.name, c.detail)
                })
                .collect();
            let result = serde_json::json!({
                "overall": overall,
                "total_issues": report.total_issues,
                "checks": sections,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&result).unwrap_or_default()
            );
        }
        _ => {
            println!("=== lory preflight ===\n");
            for c in &report.checks {
                let tag = match &c.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Warn => "WARN",
                    CheckStatus::Fail => "FAIL",
                    CheckStatus::Err(_) => "ERR",
                    CheckStatus::Skip(_) => "SKIP",
                };
                println!("  [{tag}] {}: {}", c.name, c.detail);
            }
            println!(
                "\n  Overall: {overall} ({} issue(s))",
                report.total_issues
            );
        }
    }

    if args.strict && !report.passed() {
        return Err(lory_core::LoryError::ReviewViolation(format!(
            "preflight failed: {} issue(s) found",
            report.total_issues
        )));
    }

    Ok(())
}
