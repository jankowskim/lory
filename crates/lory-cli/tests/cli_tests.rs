//! Integration tests for the lory CLI binary.
//!
//! Uses `assert_cmd` to invoke the `lory` binary and verify output.
//! See spec Section 8 (CLI Interface) for expected behavior.

use assert_cmd::Command;
use predicates::prelude::*;

mod common;
use common::FixtureRepo;

// ---------------------------------------------------------------------------
// Help & version
// ---------------------------------------------------------------------------

#[test]
fn cli_help_exits_zero() {
    Command::cargo_bin("lory")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("structured decision records"));
}

#[test]
fn cli_version_exits_zero() {
    Command::cargo_bin("lory")
        .unwrap()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn cli_help_lists_all_subcommands() {
    let output = Command::cargo_bin("lory")
        .unwrap()
        .arg("--help")
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    for cmd in &[
        "context",
        "constraints",
        "rejected",
        "directives",
        "coverage",
        "stale",
        "commit",
        "validate",
        "backfill",
        "init",
        "completions",
    ] {
        assert!(
            stdout.contains(cmd),
            "Expected --help to list '{cmd}' subcommand"
        );
    }
}

#[test]
fn cli_unknown_subcommand_fails() {
    Command::cargo_bin("lory")
        .unwrap()
        .arg("nonexistent")
        .assert()
        .failure();
}

// ---------------------------------------------------------------------------
// `lory context` — spec Section 8.2
// ---------------------------------------------------------------------------

#[test]
fn context_with_path_exits_successfully() {
    // Run against a fixture repo, not the production lory repo. The old
    // test omitted `current_dir` so `cargo test`'s CWD (crates/lory-cli/)
    // exposed the real Lory history; a `git filter-branch` or rebase
    // would change atom counts and flip the assertion in ways that had
    // nothing to do with the CLI under test (lory-hjqn).
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["--no-index", "context", "src/"])
        .assert()
        .success();
}

#[test]
fn context_nonexistent_path_returns_empty_not_error() {
    // Querying a path that doesn't exist should NOT be a hard error —
    // it simply has no lory atoms to return. Run against a fixture so the
    // production repo's history cannot influence the result (lory-8n0x).
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["--no-index", "context", "nonexistent/path"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No lory context found"));
}

#[test]
fn context_format_json_returns_valid_json() {
    let repo = FixtureRepo::minimal().expect("failed to create fixture repo");
    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["context", "src/auth", "--format", "json"])
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    // Should be valid JSON — either an array of atoms or an empty array
    let parsed: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("Expected valid JSON, got error: {e}\nOutput: {stdout}"));
    assert!(parsed.is_array(), "JSON output should be an array");
}

#[test]
fn context_format_compact_returns_compact_output() {
    let repo = FixtureRepo::minimal().expect("failed to create fixture repo");
    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["context", "src/auth", "--format", "compact"])
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains('[') && stdout.contains(']') && stdout.contains("C:"),
        "Compact format should contain [date hash] prefix and C: trailer counts, got:\n{stdout}"
    );
}

// Note: tests flag parsing acceptance only (exit code), not output content.
// Use --no-index to avoid SQLite lock contention with parallel tests.
// Pinned to a fixture repo so the production CWD cannot leak into the
// test boundary (lory-8n0x).
#[test]
fn context_accepts_max_tokens_flag() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["--no-index", "context", ".", "--max-tokens", "2000"])
        .assert()
        .success();
}

// Note: tests flag parsing acceptance only (exit code), not output content.
// Use --no-index to avoid SQLite lock contention with parallel tests.
// Pinned to a fixture repo so the production CWD cannot leak into the
// test boundary (lory-8n0x).
#[test]
fn context_accepts_since_flag() {
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["--no-index", "context", ".", "--since", "2024-01-01"])
        .assert()
        .success();
}

#[test]
fn context_requires_at_least_one_path() {
    Command::cargo_bin("lory")
        .unwrap()
        .arg("context")
        .assert()
        .failure()
        .stderr(predicate::str::contains("PATHS"));
}

// ---------------------------------------------------------------------------
// Global flags
// ---------------------------------------------------------------------------

#[test]
fn global_no_index_flag_accepted() {
    // Pinned to a fixture repo so the production CWD cannot leak into
    // the test boundary (lory-8n0x).
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["--no-index", "context", "."])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// Outside a git repo — helpful error
// ---------------------------------------------------------------------------

#[test]
fn outside_git_repo_shows_helpful_error() {
    let tmp = tempfile::tempdir().unwrap();

    Command::cargo_bin("lory")
        .unwrap()
        .args(["context", "."])
        .current_dir(tmp.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("git init"));
}

// ---------------------------------------------------------------------------
// JSON format for nonexistent path returns empty array
// ---------------------------------------------------------------------------

#[test]
fn context_nonexistent_path_json_returns_empty_array() {
    // Use --no-index to avoid SQLite lock contention with parallel tests.
    let output = Command::cargo_bin("lory")
        .unwrap()
        .args([
            "--no-index",
            "context",
            "nonexistent/path",
            "--format",
            "json",
        ])
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert_eq!(stdout.trim(), "[]");
}

// ---------------------------------------------------------------------------
// Human format shows commit hashes for real repo
// ---------------------------------------------------------------------------

#[test]
fn context_human_format_shows_structure() {
    let repo = FixtureRepo::minimal().expect("failed to create fixture repo");
    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["context", "src/auth", "--format", "human"])
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("═══"),
        "Human format should contain ═══ separators, got:\n{stdout}"
    );
}

// ---------------------------------------------------------------------------
// Invalid --since date shows error
// ---------------------------------------------------------------------------

#[test]
fn context_invalid_since_date_shows_error() {
    // Pinned to a fixture repo so date-parsing failure surfaces
    // independent of production CWD state (lory-8n0x).
    let repo = FixtureRepo::minimal().expect("failed to create minimal fixture");
    Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["context", ".", "--since", "not-a-date"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid date"));
}

// ---------------------------------------------------------------------------
// Path with ".." segments resolves correctly
// ---------------------------------------------------------------------------

#[test]
fn context_path_with_dotdot_resolves() {
    let repo = FixtureRepo::minimal().expect("failed to create fixture repo");
    // Run from src/auth, query "../auth" which resolves back to src/auth
    let subdir = repo.path().join("src/auth");

    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(&subdir)
        .args(["context", "../auth", "--format", "compact"])
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains('[') && stdout.contains(']') && stdout.contains("C:"),
        "Compact format should contain [date hash] prefix and C: trailer counts, got:\n{stdout}"
    );
}

// ---------------------------------------------------------------------------
// Output does not contain raw ANSI escape sequences
// ---------------------------------------------------------------------------

#[test]
fn context_output_does_not_contain_esc_byte() {
    // Verify that no ESC (0x1B) bytes appear in human/compact output.
    // Even if commit messages contain them, they should be stripped.
    let repo = FixtureRepo::minimal().expect("failed to create fixture repo");
    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(["context", "src/auth", "--format", "human"])
        .assert()
        .success();

    let stdout = output.get_output().stdout.clone();
    assert!(
        !stdout.contains(&0x1Bu8),
        "Output must not contain ESC (0x1B) bytes"
    );
}

// ---------------------------------------------------------------------------
// --format json has one shape with and without results (lory-lu9z)
// ---------------------------------------------------------------------------

/// `lory constraints|rejected|directives --format json` print the same
/// object whether or not anything matched, so a consumer can always read
/// the list (`jq .constraints` used to fail on the empty case's `[]`).
#[test]
fn json_output_keeps_its_object_shape_when_nothing_matches() {
    let repo = FixtureRepo::new().expect("failed to create fixture repo");
    for (command, list) in [
        ("constraints", "constraints"),
        ("rejected", "rejected"),
        ("directives", "directives"),
    ] {
        let json_for = |path: &str| -> serde_json::Value {
            let output = Command::cargo_bin("lory")
                .unwrap()
                .current_dir(repo.path())
                .args([command, path, "--format", "json", "--max-tokens", "200000"])
                .output()
                .unwrap();
            assert!(output.status.success(), "`lory {command} {path}` failed");
            serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|e| panic!("`lory {command} {path}` printed invalid JSON ({e})"))
        };

        let found = json_for("src");
        assert_eq!(found["path"], "src", "{found}");
        assert!(
            found[list]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
            "`lory {command} src` should list results under `{list}`: {found}"
        );

        let empty = json_for("nonexistent/path");
        assert_eq!(
            empty,
            serde_json::json!({"path": "nonexistent/path", list: []}),
            "`lory {command}` without results should print the same object with an empty list"
        );
    }
}

// ---------------------------------------------------------------------------
// --format json stays valid JSON over the token budget (lory-3gto)
// ---------------------------------------------------------------------------

/// Run `lory <args> --format json --max-tokens 50` on the standard fixture
/// and parse stdout. The exit status is not checked: `review` exits 1 when
/// it reports violations, which is not what this test is about.
fn json_over_budget(repo: &FixtureRepo, args: &[&str]) -> serde_json::Value {
    let output = Command::cargo_bin("lory")
        .unwrap()
        .current_dir(repo.path())
        .args(args)
        .args(["--format", "json", "--max-tokens", "50"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "`lory {}` printed invalid JSON ({e}):\n{stdout}",
            args.join(" ")
        )
    })
}

#[test]
fn json_output_over_token_budget_stays_valid_for_every_budgeted_command() {
    let repo = FixtureRepo::new().expect("failed to create fixture repo");
    for (args, list) in [
        (&["constraints", "src"][..], "constraints"),
        (&["rejected", "src"][..], "rejected"),
        (&["directives", "src"][..], "directives"),
        (&["coverage"][..], "covered"),
        (&["review", "--base", "HEAD~20"][..], "findings"),
    ] {
        let parsed = json_over_budget(&repo, args);
        assert!(
            parsed["truncated"].is_object(),
            "`lory {}` should exceed 50 tokens on the fixture and report the cut: {parsed}",
            args.join(" ")
        );
        assert!(
            parsed[list].is_array(),
            "`lory {}` should keep its `{list}` list: {parsed}",
            args.join(" ")
        );
    }
}
