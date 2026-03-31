//! `lory preflight` — combined pre-PR check.
//!
//! Runs validate, stale, coverage, and review in one command and reports
//! a pass/fail summary. Each check runs independently — a failure in one
//! does not prevent the others from executing.

use clap::Args as ClapArgs;
use lory_core::git::parser::GitParser;
use lory_core::output::sanitize;
use lory_core::review::ReviewSeverity;

use super::Format;

#[derive(Debug, ClapArgs)]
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

    let mut total_issues = 0u32;
    let mut sections = Vec::new();

    // 1. Validate recent commits (check if they have trailers)
    match parser.walk_limited(10) {
        Ok(recent) => {
            let with_trailers = recent
                .iter()
                .filter(|a| {
                    !a.constraints.is_empty()
                        || !a.rejected.is_empty()
                        || !a.directives.is_empty()
                })
                .count();
            let without = recent.len() - with_trailers;
            let status = if without == 0 { "PASS" } else { "WARN" };
            sections.push(format!(
                "[{status}] validate: {with_trailers}/{} recent commits have trailers",
                recent.len()
            ));
            total_issues += without as u32;
        }
        Err(e) => sections.push(format!("[ERR] validate: {}", sanitize(&e.to_string()))),
    }

    // 2. Stale detection
    match engine.context(".", &lory_core::query::engine::QueryOpts::default()) {
        Ok(result) => {
            let atoms: Vec<_> = result.atoms.iter().map(|sa| sa.atom.clone()).collect();
            match git2::Repository::discover(&repo_root) {
                Ok(repo) => {
                    let config = lory_core::config::StaleConfig::default();
                    let findings =
                        lory_core::stale::detector::detect_stale(&repo, &atoms, &config);
                    let count = findings.len() as u32;
                    let status = if count == 0 { "PASS" } else { "WARN" };
                    sections.push(format!("[{status}] stale: {count} stale atoms detected"));
                    total_issues += count;
                }
                Err(e) => sections.push(format!("[ERR] stale: {}", sanitize(&e.to_string()))),
            }
        }
        Err(e) => sections.push(format!("[ERR] stale: {}", sanitize(&e.to_string()))),
    }

    // 3. Coverage
    match engine.coverage(".") {
        Ok(report) => {
            let total = report.covered.len() + report.uncovered.len();
            let pct = if total > 0 {
                (report.covered.len() as f64 / total as f64) * 100.0
            } else {
                0.0
            };
            let status = if pct >= 50.0 { "PASS" } else { "WARN" };
            sections.push(format!(
                "[{status}] coverage: {pct:.0}% of files have decision context"
            ));
            if pct < 50.0 {
                total_issues += 1;
            }
        }
        Err(e) => sections.push(format!("[ERR] coverage: {}", sanitize(&e.to_string()))),
    }

    // 4. Review — check staged changes first, fall back to branch diff
    {
        let review_result = match parser.diff_staged() {
            Ok(staged) if !staged.file_diffs.is_empty() => {
                Some(lory_core::review::checker::run_review(
                    &engine, &staged, "HEAD", "staged",
                ))
            }
            Ok(_) => {
                // No staged changes — try branch diff
                parser
                    .auto_merge_base()
                    .ok()
                    .and_then(|base| parser.diff_between(&base, "HEAD").ok())
                    .filter(|d| !d.file_diffs.is_empty())
                    .map(|d| {
                        lory_core::review::checker::run_review(
                            &engine, &d, "merge-base", "HEAD",
                        )
                    })
            }
            Err(e) => {
                sections.push(format!("[ERR] review: {}", sanitize(&e.to_string())));
                None
            }
        };

        match review_result {
            Some(Ok(report)) => {
                let violations = report
                    .findings
                    .iter()
                    .filter(|f| f.severity == ReviewSeverity::Violation)
                    .count() as u32;
                let status = if violations == 0 { "PASS" } else { "FAIL" };
                sections.push(format!(
                    "[{status}] review: {} findings ({violations} violations)",
                    report.findings.len()
                ));
                total_issues += violations;
            }
            Some(Err(e)) => {
                sections.push(format!("[ERR] review: {}", sanitize(&e.to_string())));
            }
            None if !sections.last().is_some_and(|s| s.starts_with("[ERR] review")) => {
                sections.push("[SKIP] review: no staged or branch changes".to_string());
            }
            None => {} // error already pushed
        }
    }

    // Output
    let overall = if total_issues == 0 {
        "PASS"
    } else {
        "ISSUES FOUND"
    };

    match args.format {
        Format::Json => {
            let result = serde_json::json!({
                "overall": overall,
                "total_issues": total_issues,
                "checks": sections,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&result).unwrap_or_default()
            );
        }
        _ => {
            println!("=== lory preflight ===\n");
            for s in &sections {
                println!("  {s}");
            }
            println!("\n  Overall: {overall} ({total_issues} issue(s))");
        }
    }

    if args.strict && total_issues > 0 {
        return Err(lory_core::LoryError::Git(
            lory_core::git::GitError::Internal(format!(
                "preflight failed: {total_issues} issue(s) found"
            )),
        ));
    }

    Ok(())
}
