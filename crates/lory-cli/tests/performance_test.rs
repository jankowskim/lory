// Performance tests — #[ignore] by design (they create a large fixture repo).
// Run with: cargo test -p lory-cli --test performance_test -- --ignored --test-threads=1
//
// Timing budgets below are intentionally set at ~3× the measured-on-dev
// value so they fail only when something genuinely regresses, not when a
// CI runner is under unrelated load. The LORY_PERF_SLACK env var applies
// an additional multiplier — e.g. `LORY_PERF_SLACK=2` on a slow runner
// doubles every budget (lory-2064).

mod common;

use assert_cmd::Command;
use common::{FixtureRepo, run_git};
use predicates::prelude::PredicateBooleanExt;
use std::time::{Duration, Instant};

/// Return a timing budget that respects the `LORY_PERF_SLACK` env var.
///
/// Defaults to the caller-provided value. Set the env var to a float
/// multiplier (e.g. `2` or `1.5`) on slow or loaded machines to relax
/// every assertion in this file without editing code.
fn budget(base: Duration) -> Duration {
    let slack: f64 = std::env::var("LORY_PERF_SLACK")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|v: &f64| *v > 0.0)
        .unwrap_or(1.0);
    base.mul_f64(slack)
}

#[test]
#[ignore]
fn query_1000_commits_under_1500ms() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["context", "."])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {elapsed:?}");
    let limit = budget(Duration::from_millis(1500));
    assert!(
        elapsed < limit,
        "query took {elapsed:?}, expected <{limit:?} ({} commits)",
        repo.commit_count()
    );
}

#[test]
#[ignore]
fn index_sync_1000_commits_under_30s() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["init"])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {elapsed:?}");
    let limit = budget(Duration::from_secs(30));
    assert!(
        elapsed < limit,
        "init took {elapsed:?}, expected <{limit:?} ({} commits)",
        repo.commit_count()
    );
}

#[test]
#[ignore]
fn incremental_sync_is_fast() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    // Initialize lory on the large repo first
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["init"])
        .assert()
        .success();

    // Add 10 more commits after init
    for i in 0..10 {
        let filename = format!("incremental_{i}.txt");
        let filepath = repo.path().join(&filename);
        std::fs::write(&filepath, format!("incremental content {i}"))
            .expect("failed to write file");

        // Use run_git instead of raw .status().expect() so a non-zero exit
        // (missing git identity, disk full, permission error, etc.) aborts
        // the test instead of being silently discarded — otherwise the
        // "incremental sync" measurement would run over fewer commits than
        // intended and could produce a false-fast result.
        run_git(repo.path(), &["add", &filename]);
        run_git(
            repo.path(),
            &["commit", "-m", &format!("incremental commit {i}")],
        );
    }

    // Measure incremental sync triggered by context query
    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["context", "."])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {elapsed:?}");
    let limit = budget(Duration::from_millis(1500));
    assert!(
        elapsed < limit,
        "incremental sync + query took {elapsed:?}, expected <{limit:?}"
    );
}

#[test]
#[ignore]
fn stale_detection_1000_commits_under_6s() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    // Large fixture seeds 10 backdated stale constraints by design, so
    // `lory stale` always reports findings and exits 1 as a CI-gating
    // signal (see commit 7ef1fae). Accept 0 or 1; only a crash/error is
    // a real perf-test failure.
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["stale"])
        .assert()
        .code(predicates::ord::eq(0).or(predicates::ord::eq(1)));
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {elapsed:?}");
    let limit = budget(Duration::from_secs(6));
    assert!(
        elapsed < limit,
        "stale detection took {elapsed:?}, expected <{limit:?} ({} commits)",
        repo.commit_count()
    );
}
