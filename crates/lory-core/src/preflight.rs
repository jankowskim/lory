//! Pre-PR preflight checks — combined validate, stale, coverage, and review.
//!
//! Runs all checks and returns structured results so CLI and MCP can format
//! them independently.

use crate::git::parser::GitParser;
use crate::query::engine::{QueryEngine, QueryOpts};
use crate::review::ReviewSeverity;

/// Status of a single preflight check.
#[derive(Debug, Clone)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Err(String),
    Skip(String),
}

/// Result of a single preflight check.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    pub issue_count: u32,
}

/// The full preflight report.
#[derive(Debug)]
pub struct PreflightReport {
    pub checks: Vec<CheckResult>,
    pub total_issues: u32,
}

impl PreflightReport {
    pub fn passed(&self) -> bool {
        self.total_issues == 0
            && !self
                .checks
                .iter()
                .any(|c| matches!(c.status, CheckStatus::Err(_)))
    }
}

/// Run all preflight checks and return structured results.
pub fn run_preflight(engine: &QueryEngine, parser: &GitParser) -> PreflightReport {
    let mut checks = Vec::new();
    let mut total_issues = 0u32;

    // 1. Validate recent commits (check if they have trailers)
    match parser.walk_limited(10) {
        Ok(recent) => {
            let with_trailers = recent
                .iter()
                .filter(|a| {
                    !a.constraints.is_empty() || !a.rejected.is_empty() || !a.directives.is_empty()
                })
                .count();
            let without = recent.len() - with_trailers;
            let status = if without == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            };
            checks.push(CheckResult {
                name: "validate",
                status,
                detail: format!(
                    "{with_trailers}/{} recent commits have trailers",
                    recent.len()
                ),
                issue_count: without as u32,
            });
            total_issues += without as u32;
        }
        Err(e) => checks.push(CheckResult {
            name: "validate",
            status: CheckStatus::Err(e.to_string()),
            detail: e.to_string(),
            issue_count: 0,
        }),
    }

    // 2. Stale detection
    match engine.context(".", &QueryOpts::default()) {
        Ok(result) => {
            let atoms: Vec<_> = result.atoms.iter().map(|sa| sa.atom.clone()).collect();
            let findings =
                crate::stale::detector::detect_stale(parser, &atoms, &engine.config().stale);
            let count = findings.len() as u32;
            let status = if count == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            };
            checks.push(CheckResult {
                name: "stale",
                status,
                detail: format!("{count} stale atoms detected"),
                issue_count: count,
            });
            total_issues += count;
        }
        Err(e) => checks.push(CheckResult {
            name: "stale",
            status: CheckStatus::Err(e.to_string()),
            detail: e.to_string(),
            issue_count: 0,
        }),
    }

    // 3. Coverage
    match engine.coverage_multi(&["."]) {
        Ok(report) => {
            let pct = report.coverage_pct;
            let status = if pct >= 50.0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            };
            let issue_count = if pct < 50.0 { 1 } else { 0 };
            checks.push(CheckResult {
                name: "coverage",
                status,
                detail: format!("{pct:.0}% of files have decision context"),
                issue_count,
            });
            total_issues += issue_count;
        }
        Err(e) => checks.push(CheckResult {
            name: "coverage",
            status: CheckStatus::Err(e.to_string()),
            detail: e.to_string(),
            issue_count: 0,
        }),
    }

    // 4. Review — check staged changes first, fall back to branch diff
    let review_result = match parser.diff_staged() {
        Ok(staged) if !staged.file_diffs.is_empty() => Some(crate::review::checker::run_review(
            engine, &staged, "HEAD", "staged",
        )),
        Ok(_) => parser
            .auto_merge_base()
            .map_err(|e| {
                tracing::debug!("auto_merge_base failed, skipping review: {e}");
                e
            })
            .ok()
            .and_then(|base| {
                parser
                    .diff_between(&base, "HEAD")
                    .map_err(|e| {
                        tracing::debug!("diff_between failed, skipping review: {e}");
                        e
                    })
                    .ok()
            })
            .filter(|d| !d.file_diffs.is_empty())
            .map(|d| crate::review::checker::run_review(engine, &d, "merge-base", "HEAD")),
        Err(e) => {
            checks.push(CheckResult {
                name: "review",
                status: CheckStatus::Err(e.to_string()),
                detail: e.to_string(),
                issue_count: 0,
            });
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
            let status = if violations == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            };
            checks.push(CheckResult {
                name: "review",
                status,
                detail: format!(
                    "{} findings ({violations} violations)",
                    report.findings.len()
                ),
                issue_count: violations,
            });
            total_issues += violations;
        }
        Some(Err(e)) => checks.push(CheckResult {
            name: "review",
            status: CheckStatus::Err(e.to_string()),
            detail: e.to_string(),
            issue_count: 0,
        }),
        None if !checks.iter().any(|c| c.name == "review") => {
            checks.push(CheckResult {
                name: "review",
                status: CheckStatus::Skip("no staged or branch changes".to_string()),
                detail: "no staged or branch changes".to_string(),
                issue_count: 0,
            });
        }
        None => {} // error already pushed
    }

    PreflightReport {
        checks,
        total_issues,
    }
}
