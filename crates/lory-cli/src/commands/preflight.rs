//! `lory preflight` — combined pre-PR check.
//!
//! Runs validate, stale, coverage, and review in one command and reports
//! a pass/fail summary. Delegates to `lory_core::preflight` for the
//! orchestration logic.

use lory_core::git::parser::GitParser;
use lory_core::preflight::{CheckStatus, run_preflight};

use super::{CommandOutcome, Format};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Exit with non-zero code on any finding (for CI integration)
    #[arg(long)]
    pub strict: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

pub fn run(args: &Args, no_index: bool) -> Result<CommandOutcome, lory_core::LoryError> {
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
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
        }
        _ => {
            println!("=== lory preflight ===\n");
            for c in &report.checks {
                let tag = match &c.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Warn => "WARN",
                    CheckStatus::Fail => "FAIL",
                    CheckStatus::Err => "ERR",
                    CheckStatus::Skip(_) => "SKIP",
                };
                println!("  [{tag}] {}: {}", c.name, c.detail);
            }
            println!("\n  Overall: {overall} ({} issue(s))", report.total_issues);
        }
    }

    // Fail-vs-warn gating: a Fail or Err check is a hard CI block even
    // without --strict, matching the convention of `lory review` and
    // `lory validate` (lory-708t). Warns alone only escalate to a
    // findings exit when the caller opts in with --strict — letting
    // advisory checks (e.g. stale, low coverage) surface without
    // blocking every merge.
    let has_hard_failure = report.checks.iter().any(|c| {
        matches!(c.status, CheckStatus::Fail | CheckStatus::Err)
    });

    if has_hard_failure || (args.strict && !report.passed()) {
        eprintln!("preflight failed: {} issue(s) found", report.total_issues);
        return Ok(CommandOutcome::Findings);
    }

    Ok(CommandOutcome::Success)
}
