//! Pre-PR preflight checks — combined validate, stale, coverage, and review.
//!
//! Runs all checks and returns structured results so CLI and MCP can format
//! them independently.

use serde::Serialize;

use crate::git::parser::GitParser;
use crate::query::engine::{QueryEngine, QueryOpts};
use crate::review::ReviewSeverity;

/// Render a structured error plus its full `source()` chain as a single
/// multi-line string, so JSON consumers of `CheckResult::detail` see the
/// same "caused by" trail that `main.rs` prints to stderr.
///
/// Without this, every `Err` branch in `run_preflight` stringified only
/// the top-level `e` — the chained causes (e.g. an `IndexError::Git`
/// wrapping a `git2::Error`) were dropped at the boundary, making JSON
/// output less useful than the corresponding human output (lory-a96k).
fn render_error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        out.push_str("\n  caused by: ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

/// Status of a single preflight check.
///
/// `Err` is fieldless: the underlying error message belongs in the sibling
/// `CheckResult::detail` field. Carrying the stringified error in both
/// places doubled the JSON output and erased the structured error type
/// (`Error::source()` was already unavailable after `.to_string()`).
#[derive(Debug, Clone, Serialize)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Err,
    Skip(String),
}

/// Result of a single preflight check.
#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    pub issue_count: u32,
}

/// The full preflight report.
#[derive(Debug, Clone, Serialize)]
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
                .any(|c| matches!(c.status, CheckStatus::Err))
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
                .filter(|a| a.has_child_records())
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
                issue_count: u32::try_from(without).unwrap_or(u32::MAX),
            });
            total_issues += u32::try_from(without).unwrap_or(u32::MAX);
        }
        Err(e) => checks.push(CheckResult {
            name: "validate",
            status: CheckStatus::Err,
            detail: render_error_chain(&e),
            issue_count: 0,
        }),
    }

    // 2. Stale detection
    match engine.context(".", &QueryOpts::default()) {
        Ok(result) => {
            let atoms: Vec<_> = result.atoms.iter().map(|sa| sa.atom.clone()).collect();
            let findings =
                crate::stale::detector::detect_stale(parser, &atoms, &engine.config().stale);
            let count = u32::try_from(findings.len()).unwrap_or(u32::MAX);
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
            status: CheckStatus::Err,
            detail: render_error_chain(&e),
            issue_count: 0,
        }),
    }

    // 3. Coverage — check whether any files have decision context.
    // Note: coverage_multi cannot compute a real percentage because the
    // engine only sees indexed files (uncovered is always empty).  Instead
    // of a misleading percentage threshold we check for the presence of
    // any covered files at all.
    match engine.coverage_multi(&["."]) {
        Ok(report) => {
            let covered_count = report.covered.len();
            let status = if covered_count > 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            };
            let issue_count = if covered_count == 0 { 1 } else { 0 };
            checks.push(CheckResult {
                name: "coverage",
                status,
                detail: format!("{covered_count} file(s) have decision context"),
                issue_count,
            });
            total_issues += issue_count;
        }
        Err(e) => checks.push(CheckResult {
            name: "coverage",
            status: CheckStatus::Err,
            detail: render_error_chain(&e),
            issue_count: 0,
        }),
    }

    // 4. Review — check staged changes first, fall back to branch diff.
    //
    // `skip_reason` distinguishes the two cases that previously both
    // surfaced as "no staged or branch changes": (a) there genuinely
    // are no changes, vs (b) a git operation (auto_merge_base or
    // diff_between) failed, e.g. on a shallow clone with no merge
    // base. The latter could mask constraint violations in the branch
    // diff, so the user now sees an explicit reason for the skip.
    let mut skip_reason: Option<String> = Some("no staged or branch changes".to_string());
    let review_result = match parser.diff_staged() {
        Ok(staged) if !staged.file_diffs.is_empty() => {
            skip_reason = None;
            Some(crate::review::checker::run_review(
                engine, &staged, "HEAD", "staged",
            ))
        }
        Ok(_) => match parser
            .auto_merge_base()
            .and_then(|base| parser.diff_between(&base, "HEAD"))
        {
            Ok(d) if !d.file_diffs.is_empty() => {
                skip_reason = None;
                Some(crate::review::checker::run_review(
                    engine,
                    &d,
                    "merge-base",
                    "HEAD",
                ))
            }
            Ok(_) => None, // genuinely no changes — keep default skip_reason
            Err(e) => {
                tracing::debug!("branch diff unavailable, skipping review: {e}");
                skip_reason = Some(format!("could not compute branch diff: {e}"));
                None
            }
        },
        Err(e) => {
            checks.push(CheckResult {
                name: "review",
                status: CheckStatus::Err,
                detail: render_error_chain(&e),
                issue_count: 0,
            });
            skip_reason = None;
            None
        }
    };

    match review_result {
        Some(Ok(report)) => {
            let violations = report
                .findings
                .iter()
                .filter(|f| f.severity == ReviewSeverity::Violation)
                .count();
            let violations = u32::try_from(violations).unwrap_or(u32::MAX);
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
            status: CheckStatus::Err,
            detail: render_error_chain(&e),
            issue_count: 0,
        }),
        None => {
            if let Some(reason) = skip_reason {
                // Skip carries the reason; detail stays empty so JSON
                // consumers don't see the same string twice under two
                // different keys (lory-tbcx).
                checks.push(CheckResult {
                    name: "review",
                    status: CheckStatus::Skip(reason),
                    detail: String::new(),
                    issue_count: 0,
                });
            }
            // else: error already pushed above
        }
    }

    PreflightReport {
        checks,
        total_issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LoryConfig;
    use crate::git::parser::GitParser;
    use crate::index::store::IndexStore;
    use crate::index::sync::IndexSync;
    use crate::test_fixtures::TestRepo;

    /// Helper: create a `QueryEngine` and `GitParser` from a `TestRepo` by
    /// performing a full index sync into an in-memory store.
    fn engine_and_parser(repo: &TestRepo) -> (QueryEngine, GitParser) {
        let parser = GitParser::open(repo.path()).expect("open parser");
        let store = IndexStore::open_in_memory().expect("in-memory store");
        let mut sync = IndexSync::new(parser, store);
        sync.full_scan().expect("full scan");
        let engine = QueryEngine::new(sync.into_store(), LoryConfig::default());
        let parser = GitParser::open(repo.path()).expect("reopen parser");
        (engine, parser)
    }

    #[test]
    fn preflight_all_pass() {
        let repo = TestRepo::new();
        // Create commits with lory trailers so validate sees trailers present
        repo.commit(
            "Add authentication module\n\n\
             Constraint: Must use bcrypt for password hashing\n\
             Rejected: plaintext storage | insecure\n\
             Confidence: high\n\
             Scope-risk: narrow\n\
             Reversibility: clean",
            &[("src/auth.rs", "fn auth() {}")],
        );
        repo.commit(
            "Add database layer\n\n\
             Constraint: All queries must be parameterized\n\
             Directive: Never use string interpolation in SQL\n\
             Confidence: high\n\
             Scope-risk: narrow\n\
             Reversibility: clean",
            &[("src/db.rs", "fn db() {}")],
        );

        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);

        // All commits have trailers, no stale atoms expected on a fresh repo,
        // and coverage should be 100% (all files touched by lory commits).
        assert!(
            report.passed(),
            "expected preflight to pass, got checks: {:#?}",
            report.checks
        );
        assert_eq!(report.total_issues, 0);

        // Verify all four check names are present
        let names: Vec<&str> = report.checks.iter().map(|c| c.name).collect();
        assert!(names.contains(&"validate"), "missing validate check");
        assert!(names.contains(&"stale"), "missing stale check");
        assert!(names.contains(&"coverage"), "missing coverage check");
        assert!(names.contains(&"review"), "missing review check");
    }

    #[test]
    fn preflight_passed_false_when_errors() {
        let repo = TestRepo::new();
        // Make one commit without trailers so validate reports warnings
        repo.commit("no trailers here", &[("README.md", "hello")]);

        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);

        // The commit has no trailers, so validate should flag it
        let validate = report
            .checks
            .iter()
            .find(|c| c.name == "validate")
            .expect("validate check missing");
        assert!(
            validate.issue_count > 0,
            "expected validate issues for trailer-less commit"
        );

        // total_issues should be > 0, so passed() returns false
        assert!(
            !report.passed(),
            "expected preflight to fail when commits lack trailers"
        );
    }

    #[test]
    fn preflight_report_contains_all_checks() {
        let repo = TestRepo::new();
        repo.commit(
            "Initial commit\n\nConstraint: test only",
            &[("src/main.rs", "fn main() {}")],
        );

        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);

        // Should always have exactly 4 checks: validate, stale, coverage, review
        assert_eq!(
            report.checks.len(),
            4,
            "expected 4 checks, got: {:?}",
            report.checks.iter().map(|c| c.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn preflight_report_passed_false_on_err_status() {
        // Verify the passed() method directly: even with total_issues == 0,
        // an Err status should cause passed() to return false.
        let report = PreflightReport {
            checks: vec![CheckResult {
                name: "validate",
                status: CheckStatus::Err,
                detail: "git error".to_string(),
                issue_count: 0,
            }],
            total_issues: 0,
        };
        assert!(
            !report.passed(),
            "passed() should return false when any check has Err status"
        );
    }

    // ── Edge case tests (lory-w1b2) ───────────────────────────────────

    #[test]
    fn preflight_on_empty_repo_does_not_panic() {
        // A freshly-initialized repo with no commits should not panic —
        // each check either passes vacuously or produces an Err(git error).
        let repo = TestRepo::new();
        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);
        // Four checks always — structure invariant holds even with zero commits.
        assert_eq!(report.checks.len(), 4);
    }

    #[test]
    fn preflight_with_detached_head_still_produces_report() {
        // Detached HEAD must not break preflight. The validate walk uses
        // walk_limited, which operates on HEAD regardless of whether HEAD
        // is a branch ref or a bare OID.
        let repo = TestRepo::new();
        let h1 = repo.commit("c1\n\nConstraint: c1 must hold", &[("a.txt", "a")]);
        repo.commit("c2\n\nConstraint: c2 must hold", &[("b.txt", "b")]);
        repo.detach_head(&h1);

        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);
        assert_eq!(report.checks.len(), 4);
        // Validate should still succeed — we can walk from detached HEAD.
        let validate = report.checks.iter().find(|c| c.name == "validate").unwrap();
        assert!(
            !matches!(validate.status, CheckStatus::Err),
            "validate should not Err on detached HEAD, got {:?}",
            validate.status
        );
    }

    #[test]
    fn preflight_with_untracked_files_reports_review_skip_or_pass() {
        // Untracked (unstaged) files must not appear in the staged diff,
        // so review should either Skip (no changes) or Pass (no violations).
        // Explicitly regression-guards a path where untracked files used to
        // leak into the staged diff via a path-prefix error.
        let repo = TestRepo::new();
        repo.commit(
            "base\n\nConstraint: initial setup",
            &[("src/mod.rs", "fn main() {}")],
        );
        repo.add_untracked_file("scratch.txt", "wip local notes");

        let (engine, parser) = engine_and_parser(&repo);
        let report = run_preflight(&engine, &parser);
        let review = report.checks.iter().find(|c| c.name == "review").unwrap();
        // Either Skip ("no staged or branch changes") or Pass (0 findings).
        match &review.status {
            CheckStatus::Skip(_) | CheckStatus::Pass => {}
            other => panic!("expected review Skip/Pass, got {other:?}"),
        }
    }

    #[test]
    fn preflight_with_conflicted_index_reports_review_check_cleanly() {
        // Conflicted merge state leaves the index in a half-merged state.
        // diff_staged may include both conflict sides, so review must run
        // without panicking; an Err status is acceptable as long as it's
        // a string, not a crash.
        let repo = TestRepo::new();
        repo.commit(
            "base\n\nConstraint: base constraint",
            &[("src/main.rs", "fn main() {}")],
        );
        repo.with_conflict("src/main.rs");

        let (engine, parser) = engine_and_parser(&repo);
        // The function must not panic even if git returns an error for
        // diff operations during merge.
        let _report = run_preflight(&engine, &parser);
    }

    #[test]
    fn preflight_report_passed_true_when_clean() {
        let report = PreflightReport {
            checks: vec![
                CheckResult {
                    name: "validate",
                    status: CheckStatus::Pass,
                    detail: "all good".to_string(),
                    issue_count: 0,
                },
                CheckResult {
                    name: "review",
                    status: CheckStatus::Skip("no changes".to_string()),
                    detail: "no changes".to_string(),
                    issue_count: 0,
                },
            ],
            total_issues: 0,
        };
        assert!(
            report.passed(),
            "passed() should return true with zero issues and no Err statuses"
        );
    }
}
