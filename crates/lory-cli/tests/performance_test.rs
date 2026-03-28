// Performance tests — #[ignore] by design (they create a large fixture repo).
// Run with: cargo test -p lory-cli --test performance_test -- --ignored --test-threads=1

mod common;

use assert_cmd::Command;
use common::FixtureRepo;
use std::time::{Duration, Instant};

#[test]
#[ignore]
fn query_1000_commits_under_500ms() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["context", "."])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {:?}", elapsed);
    assert!(
        elapsed < Duration::from_millis(500),
        "query took {elapsed:?}, expected <500ms ({} commits)",
        repo.commit_count()
    );
}

#[test]
#[ignore]
fn index_sync_1000_commits_under_10s() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["init"])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {:?}", elapsed);
    assert!(
        elapsed < Duration::from_secs(10),
        "init took {elapsed:?}, expected <10s ({} commits)",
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

        std::process::Command::new("git")
            .current_dir(repo.path())
            .args(["add", &filename])
            .status()
            .expect("git add failed");

        std::process::Command::new("git")
            .current_dir(repo.path())
            .args(["commit", "-m", &format!("incremental commit {i}")])
            .status()
            .expect("git commit failed");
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

    eprintln!("Elapsed: {:?}", elapsed);
    assert!(
        elapsed < Duration::from_millis(500),
        "incremental sync + query took {elapsed:?}, expected <500ms"
    );
}

#[test]
#[ignore]
fn stale_detection_1000_commits_under_2s() {
    let repo = FixtureRepo::large().expect("failed to create large fixture repo");

    let start = Instant::now();
    Command::cargo_bin("lory")
        .expect("binary not found")
        .current_dir(repo.path())
        .args(["stale"])
        .assert()
        .success();
    let elapsed = start.elapsed();

    eprintln!("Elapsed: {:?}", elapsed);
    assert!(
        elapsed < Duration::from_secs(2),
        "stale detection took {elapsed:?}, expected <2s ({} commits)",
        repo.commit_count()
    );
}
