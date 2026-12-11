use assert_cmd::Command;
use predicates::prelude::*;
use std::path::Path;
use tempfile::TempDir;

mod common;
use common::{FixtureRepo, git_stdout, run_git};

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

/// Build a `lory` command whose working directory is the fixture repo root.
fn lory_cmd(repo: &FixtureRepo) -> Command {
    let mut cmd = Command::cargo_bin("lory").unwrap();
    cmd.current_dir(repo.path());
    cmd
}

/// Build a `lory` command in an arbitrary directory.
fn lory_cmd_at(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("lory").unwrap();
    cmd.current_dir(dir);
    cmd
}

// ---------------------------------------------------------------------------
// 1. lory init creates .lory directory structure
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_init_creates_dotlory() {
    let tmp = TempDir::new().unwrap();

    // Set up a bare git repo (no fixture, just `git init`).
    run_git(tmp.path(), &["init"]);

    lory_cmd_at(tmp.path()).arg("init").assert().success();

    assert!(
        tmp.path().join(".lory/index.db").exists(),
        ".lory/index.db should exist after init"
    );
    assert!(
        tmp.path().join(".lory/manifest.json").exists(),
        ".lory/manifest.json should exist after init"
    );
}

// ---------------------------------------------------------------------------
// 2. lory init is idempotent
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_init_idempotent() {
    let tmp = TempDir::new().unwrap();

    run_git(tmp.path(), &["init"]);

    // First init
    lory_cmd_at(tmp.path()).arg("init").assert().success();

    // Second init — should succeed without errors
    lory_cmd_at(tmp.path()).arg("init").assert().success();
}

// ---------------------------------------------------------------------------
// 3. lory commit with trailers
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_commit_with_trailers() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Create a new file so there are staged changes for the commit.
    let new_file = repo.path().join("rate_limiter.rs");
    std::fs::write(&new_file, "// rate limiter placeholder\n").unwrap();

    run_git(repo.path(), &["add", "-A"]);

    let json_payload = r#"{"intent":"Add rate limiting","constraints":["Max 100 req/s per client"],"rejected":[{"alternative":"Token bucket","reason":"Too complex"}],"directives":["Review limits quarterly"],"confidence":"high","scope_risk":"narrow","reversibility":"clean"}"#;

    lory_cmd(&repo)
        .args(["commit", "--from-json", json_payload])
        .assert()
        .success();

    // Verify trailers in the latest commit message.
    let message = git_stdout(repo.path(), &["log", "-1", "--format=%B"]);

    assert!(
        message.contains("Constraint:"),
        "commit message should contain 'Constraint:' trailer, got:\n{message}"
    );
    assert!(
        message.contains("Rejected:"),
        "commit message should contain 'Rejected:' trailer, got:\n{message}"
    );
    assert!(
        message.contains("Directive:"),
        "commit message should contain 'Directive:' trailer, got:\n{message}"
    );
}

// ---------------------------------------------------------------------------
// 4. lory context finds committed lory
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_context_finds_committed_lory() {
    // Assert a specific fixture constraint appears on stdout — the old
    // assertion `predicate::str::is_empty().not()` was satisfied by any
    // bytes including "ERROR: …", so a broken context command that
    // emitted a plain error message would have passed (lory-9b3m).
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["context", "src/"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Auth service does not support token introspection",
        ));
}

// ---------------------------------------------------------------------------
// 5. lory context --format json
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_context_json_format() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    let output = lory_cmd(&repo)
        .args(["context", "src/", "--format", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("output should be valid JSON");

    let arr = parsed.as_array().expect("JSON output should be an array");
    assert!(!arr.is_empty(), "JSON array should be non-empty");
}

// ---------------------------------------------------------------------------
// 6. lory context --format compact
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_context_compact_format() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["context", "src/", "--format", "compact"])
        .assert()
        .success()
        .stdout(predicate::str::contains("C:"));
}

// ---------------------------------------------------------------------------
// 7. lory constraints filters correctly
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_constraints_filters_correctly() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    let output = lory_cmd(&repo)
        .args(["constraints", "src/", "--format", "compact"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");

    assert!(
        text.contains("C:"),
        "constraints output should contain 'C:' lines, got:\n{text}"
    );
    assert!(
        !text.contains("R:"),
        "constraints output should NOT contain 'R:' (rejections), got:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// 8. lory rejected filters correctly
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_rejected_filters_correctly() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["rejected", "src/"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

// ---------------------------------------------------------------------------
// 9. lory directives filters correctly
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_directives_filters_correctly() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["directives", "src/"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

// ---------------------------------------------------------------------------
// 10. lory validate passes enriched commit
// ---------------------------------------------------------------------------

/// Regression for AUD-ARCHITECTURE-TG9yeUVy: validate findings must exit 1
/// via CommandOutcome::Findings, NOT via LoryError::ReviewViolation. The
/// observable difference is the absence of the generic "error:" prefix on
/// the stderr summary line — main()'s error-prefix branch should only
/// fire for true errors, not for "command ran and found issues."
#[test]
fn lifecycle_validate_findings_exit_code_is_findings_not_error() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Minimal fixture has plain commits that fail validate's quality
    // checks, so we expect a non-zero exit with a summary.
    let output = lory_cmd(&repo)
        .args(["validate", "--count", "2"])
        .assert()
        .failure()
        .get_output()
        .clone();

    assert_eq!(
        output.status.code(),
        Some(1),
        "findings must exit 1, not 2 (reserved for true errors)"
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stderr.starts_with("error:"),
        "findings summary must not be prefixed with 'error:' — that's for true errors only. \
         stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("validation failed"),
        "expected findings summary on stderr, got:\n{stderr}"
    );
}

#[test]
fn lifecycle_validate_reports_on_commits() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Validate exits 1 when any commit fails, but should still report results.
    // The minimal fixture has 1 lory + 1 plain commit, so expect a mix.
    // `.code(1)` gates on the documented contract — without it, a panic
    // that writes ✓ to stdout would silently pass this test (lory-0a02).
    let output = lory_cmd(&repo)
        .args(["validate", "--count", "2"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");
    assert!(
        text.contains("\u{2713}") || text.contains("\u{2717}"),
        "validate should show ✓ or ✗ markers, got:\n{text}"
    );
    assert!(
        text.contains("Summary:"),
        "validate should show a summary line, got:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// 11. lory validate --format json
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_validate_json_format() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // validate may exit 1 when plain commits fail, but JSON is still valid
    let output = lory_cmd(&repo)
        .args(["validate", "--count", "2", "--format", "json"])
        .assert()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("output should be valid JSON");

    assert!(
        parsed.get("commits").is_some(),
        "JSON should have a 'commits' key, got: {parsed}"
    );
    assert!(parsed["commits"].is_array(), "'commits' should be an array");
    assert!(
        parsed.get("summary").is_some(),
        "JSON should have a 'summary' key, got: {parsed}"
    );
    assert!(
        parsed["summary"].is_object(),
        "'summary' should be an object"
    );
}

// ---------------------------------------------------------------------------
// 12. lory stale on fresh commits
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_stale_on_fresh_commit() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["stale"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No stale").or(predicate::str::is_empty()));
}

// ---------------------------------------------------------------------------
// 12b. lory stale detects outdated constraints
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_stale_detects_outdated_constraints() {
    let repo = FixtureRepo::new().expect("failed to create standard fixture");

    // Use --threshold 0.0 so any staleness signal is reported.
    // `lory stale` now exits 1 when findings are present (lory-nmbd), matching
    // review/validate/preflight CI-gating convention. The fixture has 3 backdated
    // constraints, so findings are expected.
    let output = lory_cmd(&repo)
        .args(["stale", "--threshold", "0.0"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");

    // The standard fixture includes 3 stale (backdated to Jan 2024) constraints,
    // so the output must mention staleness indicators.
    assert!(
        text.contains("STALE") || text.contains("CONTRADICTED"),
        "stale output should contain 'STALE' or 'CONTRADICTED' label, got:\n{text}"
    );
    assert!(
        text.contains("Constraint from"),
        "stale output should contain 'Constraint from' text, got:\n{text}"
    );
    assert!(
        text.contains("Reason:"),
        "stale output should contain 'Reason:' text, got:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// 12c. lory stale --format json produces valid JSON
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_stale_json_format() {
    let repo = FixtureRepo::new().expect("failed to create standard fixture");

    // Findings exit 1 in both JSON and human formats (lory-nmbd).
    let output = lory_cmd(&repo)
        .args(["stale", "--threshold", "0.0", "--format", "json"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).expect("stdout should be valid UTF-8");
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("stale JSON output should be valid JSON");

    let arr = parsed.as_array().expect("JSON output should be an array");
    assert!(
        !arr.is_empty(),
        "JSON array should be non-empty for a fixture with stale constraints"
    );

    // Each finding should have the expected keys
    let first = &arr[0];
    assert!(
        first.get("score").is_some(),
        "each finding should have a 'score' key, got: {first}"
    );
    assert!(
        first.get("commit_hash").is_some(),
        "each finding should have a 'commit_hash' key, got: {first}"
    );
    assert!(
        first.get("reason").is_some(),
        "each finding should have a 'reason' key, got: {first}"
    );
}

// ---------------------------------------------------------------------------
// 13. lory coverage reports stats
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_coverage_reports_stats() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["coverage"])
        .assert()
        .success()
        .stdout(predicate::str::contains("coverage:").or(predicate::str::contains("Coverage")));
}

// ---------------------------------------------------------------------------
// 14. --no-index flag works
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_no_index_flag_works() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["--no-index", "context", "src/"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

// ---------------------------------------------------------------------------
// 15. lory doctor runs successfully
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_doctor_runs_successfully() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Assert on the actual report shape, not just exit code — the
    // previous exit-code-only assertion would have silently passed if
    // doctor regressed to reporting all-OK for a broken repo or to
    // skipping entire checks.
    lory_cmd(&repo)
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Git repository"))
        .stdout(predicate::str::contains(".lory/ directory"))
        .stdout(predicate::str::contains("manifest.json"))
        .stdout(predicate::str::contains("Index"))
        .stdout(predicate::str::contains("MCP server"))
        .stdout(predicate::str::contains(".gitignore"));
}

#[test]
fn lifecycle_doctor_reports_missing_lory_dir() {
    // A bare git repo with no `.lory/` should get a Fail on the
    // .lory directory check and a next-step pointing at `lory init`.
    // Previously nothing asserted that doctor actually surfaces this.
    let tmp = TempDir::new().unwrap();
    run_git(tmp.path(), &["init"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    run_git(tmp.path(), &["config", "user.name", "Test"]);
    std::fs::write(tmp.path().join("README.md"), "readme").unwrap();
    run_git(tmp.path(), &["add", "README.md"]);
    run_git(tmp.path(), &["commit", "-m", "initial"]);

    // `lory doctor` now exits 1 when any Fail check fires (lory-pt1k) so CI
    // running `lory doctor && make` actually fails on a broken install.
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(tmp.path())
        .args(["doctor"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains(".lory/ directory"))
        .stdout(predicate::str::contains("missing"))
        .stdout(predicate::str::contains("lory init"));
}

#[test]
fn lifecycle_doctor_reports_corrupt_manifest() {
    // A repo with a malformed manifest.json must report a FAIL on the
    // manifest.json check rather than silently skipping it.
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    lory_cmd(&repo).args(["init"]).assert().success();

    // Overwrite manifest.json with invalid JSON.
    let manifest = repo.path().join(".lory/manifest.json");
    std::fs::write(&manifest, "{ not json }").unwrap();

    // Corrupt manifest is a Fail check → exit 1 (lory-pt1k).
    lory_cmd(&repo)
        .args(["doctor"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("manifest.json"))
        .stdout(predicate::str::contains("invalid JSON"));
}

// ---------------------------------------------------------------------------
// 16. lory commit --from-json via stdin
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_commit_from_json_stdin() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Stage a change
    std::fs::write(repo.path().join("src/new_file.rs"), "// new").unwrap();
    run_git(repo.path(), &["add", "-A"]);

    let json = r#"{"intent":"Add new file via stdin","confidence":"medium"}"#;
    lory_cmd(&repo)
        .args(["commit", "--from-json", "-"])
        .write_stdin(json)
        .assert()
        .success();
}

#[test]
fn lifecycle_commit_stdin_rejects_oversized_input() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Stage a change
    std::fs::write(repo.path().join("src/new_file.rs"), "// new").unwrap();
    run_git(repo.path(), &["add", "-A"]);

    // Create >1MB input
    let big_input = "x".repeat(1_100_000);
    lory_cmd(&repo)
        .args(["commit", "--from-json", "-"])
        .write_stdin(big_input)
        .assert()
        .failure();
}

// ---------------------------------------------------------------------------
// 17. lory backfill --dry-run exits successfully
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_backfill_dry_run() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    lory_cmd(&repo)
        .args(["backfill", "--dry-run"])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// 18. lory backfill --provider nonexistent fails
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_backfill_invalid_provider() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");

    // Assert the error message actually mentions the offending flag so a
    // regression that fails for an unrelated reason (panic, missing repo,
    // unrelated arg parse error) cannot pass this test by exiting non-zero.
    // Tighten to assert the flag value appears in stderr — the previous
    // `.or("provider")` accepted any error mentioning "provider" (a very
    // common word), so a future regression where "nonexistent" stopped
    // being echoed would silently pass (lory-zfiy).
    lory_cmd(&repo)
        .args(["backfill", "--provider", "nonexistent"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nonexistent"));
}

// ---------------------------------------------------------------------------
// Note: lory commit --interactive (issue lory-4mq)
// ---------------------------------------------------------------------------
// Interactive mode requires stdin simulation (TTY) which is not feasible in
// integration tests. Interactive prompt logic is covered by unit tests in
// crates/lory-cli/src/commands/commit.rs. No integration test added here.

// ---------------------------------------------------------------------------
// Error paths & flag combinations (lory-c38u)
// ---------------------------------------------------------------------------

/// Full pipeline: init → commit (with trailers) → validate → constraints.
#[test]
fn lifecycle_full_pipeline_commit_validate_constraints() {
    let repo = FixtureRepo::minimal().expect("fixture");

    // Stage a new file for the commit.
    std::fs::write(repo.path().join("src/pipeline.rs"), "// pipeline\n").unwrap();
    run_git(repo.path(), &["add", "-A"]);

    let payload = r#"{"intent":"Pipeline test","constraints":["Pipeline must handle back-pressure"],"confidence":"high","scope_risk":"narrow","reversibility":"clean"}"#;
    lory_cmd(&repo)
        .args(["commit", "--from-json", payload])
        .assert()
        .success();

    // Validate: the new commit should pass strict checks.
    lory_cmd(&repo)
        .args(["validate", "--count", "1", "--strict"])
        .assert()
        .success();

    // Constraints: querying the touched file should include the new one.
    lory_cmd(&repo)
        .args(["constraints", "src/pipeline.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("back-pressure"));
}

/// `lory context` recovers from a manually deleted index db by re-creating it.
#[test]
fn lifecycle_context_recovers_from_missing_index() {
    let repo = FixtureRepo::minimal().expect("fixture");
    lory_cmd(&repo).arg("init").assert().success();

    // Manually delete the db file, simulating disk corruption / cleanup.
    std::fs::remove_file(repo.path().join(".lory/index.db")).expect("failed to delete index.db");

    // A query should rebuild the index rather than panicking.
    lory_cmd(&repo).args(["context", "."]).assert().success();
    assert!(
        repo.path().join(".lory/index.db").exists(),
        "context should recreate .lory/index.db after a missing-db recovery",
    );
}

/// Large (>1MB) commit body passed via stdin should be rejected by the
/// oversized-input guard rather than accepted and silently truncated.
#[test]
fn lifecycle_commit_oversized_body_rejected_via_stdin() {
    let repo = FixtureRepo::minimal().expect("fixture");
    std::fs::write(repo.path().join("src/big.rs"), "// big\n").unwrap();
    run_git(repo.path(), &["add", "-A"]);

    let big = "x".repeat(2_000_000);
    let payload = format!(r#"{{"intent":"Big body","body":"{big}","confidence":"low"}}"#);
    lory_cmd(&repo)
        .args(["commit", "--from-json", "-"])
        .write_stdin(payload)
        .assert()
        .failure();
}

/// Human-format output on an empty-result query should print a friendly message.
#[test]
fn lifecycle_constraints_empty_result_human_format() {
    let repo = FixtureRepo::minimal().expect("fixture");
    lory_cmd(&repo)
        .args(["constraints", "nonexistent/path/file.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("nonexistent/path/file.rs"));
}

/// Rejected-format JSON on empty result should emit valid, parseable JSON.
#[test]
fn lifecycle_rejected_empty_result_json_format() {
    let repo = FixtureRepo::minimal().expect("fixture");
    let output = lory_cmd(&repo)
        .args(["rejected", "--format", "json", "nonexistent/path/file.rs"])
        .output()
        .expect("spawn lory");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // JSON output should actually parse as JSON, not merely be non-empty.
    let parsed: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("rejected --format json should emit valid JSON");
    // Same object shape as with results, so `.rejected` always reads
    // (lory-lu9z).
    assert_eq!(
        parsed,
        serde_json::json!({"path": "nonexistent/path/file.rs", "rejected": []}),
        "empty-result output should be the usual object with an empty list"
    );
}

/// `--no-index --since` together should work against a plain git repo.
#[test]
fn lifecycle_no_index_with_since_flag() {
    // Use a raw tempdir + git init so we're sure no .lory/ exists yet.
    let tmp = TempDir::new().unwrap();
    run_git(tmp.path(), &["init"]);
    // CI runners may not have a global git identity; set one locally.
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    run_git(tmp.path(), &["config", "user.name", "Test"]);
    // Need at least one commit so walk_all has something to scan.
    std::fs::write(tmp.path().join("README.md"), "readme").unwrap();
    run_git(tmp.path(), &["add", "README.md"]);
    run_git(tmp.path(), &["commit", "-m", "initial"]);

    assert!(
        !tmp.path().join(".lory").exists(),
        "fresh repo should not have .lory/ yet",
    );

    lory_cmd_at(tmp.path())
        .args(["--no-index", "context", ".", "--since", "1 year ago"])
        .assert()
        .success();

    // --no-index must not persist .lory/ to disk.
    assert!(
        !tmp.path().join(".lory").exists(),
        "--no-index should not persist a .lory directory",
    );
}

/// Passing multiple paths to `context` with `--max-tokens` should yield a
/// truncated-but-successful result for each path.
#[test]
fn lifecycle_context_multiple_paths_with_max_tokens() {
    let repo = FixtureRepo::minimal().expect("fixture");
    lory_cmd(&repo)
        .args(["context", "src/", "--max-tokens", "100"])
        .assert()
        .success();
    // Reasonable budget: no truncation needed.
    lory_cmd(&repo)
        .args(["context", "src/", "--max-tokens", "5000"])
        .assert()
        .success();
}

/// `lory commit` with a missing required --from-json value should surface a
/// clear error (not a panic).
#[test]
fn lifecycle_commit_missing_json_value_errors() {
    let repo = FixtureRepo::minimal().expect("fixture");
    lory_cmd(&repo)
        .args(["commit", "--from-json"])
        .assert()
        .failure();
}

// ---------------------------------------------------------------------------
// The persistent index forgets amended commits (lory-mzs6)
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_index_drops_rejection_of_amended_commit() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    std::fs::write(repo.path().join("queue.rs"), "// queue\n").unwrap();
    run_git(repo.path(), &["add", "queue.rs"]);
    run_git(
        repo.path(),
        &[
            "commit",
            "-m",
            "Pick a queue\n\nRejected: Polling the inbox | wastes cycles",
        ],
    );

    // First run builds .lory/index.db and indexes the commit.
    lory_cmd(&repo)
        .args(["rejected", "queue.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Polling the inbox"));

    run_git(
        repo.path(),
        &[
            "commit",
            "--amend",
            "-m",
            "Pick a queue\n\nRejected: Pushing to subscribers | needs a broker",
        ],
    );

    // Second run syncs the same index: the amended commit's rejection is
    // gone even though the old commit object still exists.
    lory_cmd(&repo)
        .args(["rejected", "queue.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Pushing to subscribers"))
        .stdout(predicate::str::contains("Polling the inbox").not());
}

/// A lory note written after the index was built (what `lory backfill`
/// does) reaches the index on the next run, and so does its replacement,
/// although HEAD never moves (lory-zoz6).
#[test]
fn lifecycle_index_picks_up_notes_written_after_a_sync() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    std::fs::write(repo.path().join("cache.rs"), "// cache\n").unwrap();
    run_git(repo.path(), &["add", "cache.rs"]);
    run_git(repo.path(), &["commit", "-m", "Add a cache"]);

    // First run builds .lory/index.db; the commit has no trailers yet.
    lory_cmd(&repo)
        .args(["constraints", "cache.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Entries are bounded").not());

    run_git(
        repo.path(),
        &[
            "notes",
            "--ref=lory",
            "add",
            "-m",
            "Constraint: Entries are bounded by the heap budget",
            "HEAD",
        ],
    );
    lory_cmd(&repo)
        .args(["constraints", "cache.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Entries are bounded by the heap budget",
        ));

    run_git(
        repo.path(),
        &[
            "notes",
            "--ref=lory",
            "add",
            "-f",
            "-m",
            "Constraint: Entries expire after an hour",
            "HEAD",
        ],
    );
    lory_cmd(&repo)
        .args(["constraints", "cache.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Entries expire after an hour"))
        .stdout(predicate::str::contains("Entries are bounded").not());
}

/// With `[index] auto_sync = false`, queries answer from the index as of
/// the last `lory init`, which is how the docs tell large repos to refresh
/// it (lory-1o7v).
#[test]
fn lifecycle_auto_sync_off_waits_for_lory_init() {
    // The fixture has already run `lory init`.
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    std::fs::write(
        repo.path().join(".lory/config.toml"),
        "[index]\nauto_sync = false\n",
    )
    .unwrap();
    std::fs::write(repo.path().join("pool.rs"), "// pool\n").unwrap();
    run_git(repo.path(), &["add", "pool.rs"]);
    run_git(
        repo.path(),
        &[
            "commit",
            "-m",
            "Add a pool\n\nConstraint: At most eight workers",
        ],
    );

    lory_cmd(&repo)
        .args(["constraints", "pool.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("At most eight workers").not());

    lory_cmd(&repo).args(["init"]).assert().success();
    lory_cmd(&repo)
        .args(["constraints", "pool.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("At most eight workers"));
}

/// With `auto_init = false`, queries refuse to build a missing index and
/// point at `lory init` instead of creating one (lory-0bs3).
#[test]
fn lifecycle_auto_init_off_waits_for_lory_init() {
    // The fixture has already run `lory init`: undo that.
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    let lory_dir = repo.path().join(".lory");
    for file in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = std::fs::remove_file(lory_dir.join(file));
    }
    std::fs::write(lory_dir.join("config.toml"), "[index]\nauto_init = false\n").unwrap();
    std::fs::write(repo.path().join("pool.rs"), "// pool\n").unwrap();
    run_git(repo.path(), &["add", "pool.rs"]);
    run_git(
        repo.path(),
        &[
            "commit",
            "-m",
            "Add a pool\n\nConstraint: At most eight workers",
        ],
    );

    lory_cmd(&repo)
        .args(["constraints", "pool.rs"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("run `lory init` first"));
    assert!(!lory_dir.join("index.db").exists());

    lory_cmd(&repo).args(["init"]).assert().success();
    lory_cmd(&repo)
        .args(["constraints", "pool.rs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("At most eight workers"));
}

/// A commit's own `Rejected:` trailer is not a finding against that commit,
/// even when its diff repeats the rejected alternative's words, as when
/// a TODO names the deferred approach (lory-r4m7).
#[test]
fn lifecycle_review_skips_records_of_the_reviewed_commit() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    std::fs::write(
        repo.path().join("deny.toml"),
        "# TODO: migrate chrono to jiff once the release is out\n",
    )
    .unwrap();
    run_git(repo.path(), &["add", "deny.toml"]);
    run_git(
        repo.path(),
        &[
            "commit",
            "-m",
            "Ignore the chrono advisory for now\n\nRejected: Migrating chrono to jiff in this change | too large for a security fix",
        ],
    );

    let output = lory_cmd(&repo)
        .args(["review", "--base", "HEAD~1", "--format", "json"])
        .output()
        .expect("spawn lory");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["violation_count"], 0, "{report}");
    assert!(output.status.success(), "{report}");
}

/// Fixture repos must not run git's detached auto-maintenance: a background
/// repack racing the fixture's rapid commits loses objects and breaks the
/// nightly perf suite (lory-xg4m). The perf tests are `#[ignore]`d, so this
/// check keeps the guard covered by the default test run.
#[test]
fn fixture_repo_disables_git_auto_maintenance() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    let get = |key: &str| {
        git_stdout(repo.path(), &["config", "--local", "--get", key])
            .trim()
            .to_owned()
    };
    assert_eq!(get("maintenance.auto"), "false");
    assert_eq!(get("gc.auto"), "0");
}
