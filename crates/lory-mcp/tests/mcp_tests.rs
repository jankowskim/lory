//! Integration tests for the lory MCP server.
//!
//! Tests MCP tool call handling via the stdio transport.
//! See spec Section 9 (MCP Server Interface) for expected behavior.

use std::io::{self, BufRead, BufReader, Write};
// `BufRead` is used by `read_line` inside the reader thread.
use std::path::Path;
use std::process::{ChildStdout, Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

/// Wall-clock ceiling on how long a single `recv_line` call will wait for
/// the lory-mcp child to produce a newline-terminated response before the
/// test panics. Hit during development when the server hangs, crashes,
/// or the JSON-RPC framing gets out of sync — previously `read_line`
/// blocked indefinitely and a single server bug could freeze the entire
/// MCP test suite with no indication of which test was stuck.
const MCP_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Reader-side wrapper around a child process's stdout that provides a
/// timeout for line reads. The wrapper spawns a background thread that
/// owns the `BufReader` and pushes each line through an mpsc channel; the
/// test thread then does `recv_timeout` on the channel so a hung server
/// surfaces as a panic in the test that triggered it rather than a hang
/// of the whole `cargo test` invocation.
struct MessageReader {
    rx: mpsc::Receiver<io::Result<String>>,
    /// Retain the JoinHandle so that panics in the reader thread (e.g.
    /// a future `.expect()` or an arithmetic overflow) surface when the
    /// MessageReader is dropped instead of being silently swallowed
    /// into the detached thread's scope (lory-jj0c). Wrapped in Option
    /// so Drop can .take() and join once.
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MessageReader {
    fn new(stdout: ChildStdout) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        Self {
            rx,
            handle: Some(handle),
        }
    }

    fn recv_line(&self) -> String {
        match self.rx.recv_timeout(MCP_READ_TIMEOUT) {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => panic!("MCP stdout read error: {e}"),
            Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                "MCP server did not respond within {MCP_READ_TIMEOUT:?} — likely hung; \
                 check for a server-side panic or JSON-RPC framing mismatch"
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("MCP server stdout closed before sending a response")
            }
        }
    }
}

/// Helper: run `git add -A` in `path`, asserting exit success.
///
/// `populate_fixture_repo` already does this correctly for the shared
/// setup, but four inline test bodies used `.expect("git add failed")`
/// on the raw Command output — which only catches spawn failure, not
/// exit failure. A git install that rejected the staging (e.g.
/// missing identity on a fresh checkout) would have been silently
/// ignored, and the test would proceed with an empty index (lory-63i8).
fn git_add_all(path: &std::path::Path) {
    let out = std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(path)
        .output()
        .expect("git add failed to spawn");
    assert!(
        out.status.success(),
        "git add -A failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Drop for MessageReader {
    /// Join the reader thread at drop so any panic inside the read loop
    /// propagates into the test that owned the reader, rather than
    /// vanishing in a detached scope (lory-jj0c).
    fn drop(&mut self) {
        // Never join while unwinding from a failed assertion. Tests declare
        // `stdin` before the reader, so it is dropped *after* us: the server
        // never sees EOF, its stdout never closes, and join() would block
        // forever, turning a red test into a hung `cargo test`. A reader-thread
        // panic could not be re-raised during unwinding anyway (nested panics
        // abort), so detaching loses nothing; the thread exits once `stdin`
        // is dropped and the server shuts down.
        if std::thread::panicking() {
            return;
        }
        if let Some(handle) = self.handle.take()
            && let Err(panic) = handle.join()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

// ── Security edge case tests (lory-57ap) ────────────────────────────────

#[test]
fn lory_stale_older_than_days_exceeds_max_returns_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // older_than_days = 5000 exceeds the 3650 cap
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_stale","arguments":{"older_than_days":5000}},"id":10}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["error"].is_object(),
        "expected error for older_than_days > 3650: {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("3650"),
        "error should mention the 3650 limit: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_commit_path_traversal_in_files_returns_error() {
    // Mutating test: writes src/auth.rs and stages it before the MCP
    // server rejects the commit for path traversal. Must hold its own
    // fresh fixture so parallel tests don't race on the working tree.
    let fresh = setup_test_repo();
    let mut child = start_server(fresh.path());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // Stage a change so there is something to commit
    std::fs::write(fresh.path().join("src/auth.rs"), "fn auth() { /* v3 */ }").unwrap();
    git_add_all(fresh.path());

    // Attempt to commit with a path-traversal file path
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Sneaky commit","files":["../../etc/passwd"]}},"id":11}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Should return an error due to path traversal rejection
    assert!(
        response["error"].is_object(),
        "expected error for path traversal in files: {response}"
    );

    drop(stdin);
    let _ = child.wait();
}

// ── Path traversal defense-in-depth tests (lory-eqsf) ────────────────

#[test]
fn lory_context_path_traversal_returns_empty() {
    // ../../etc/passwd should be rejected at the MCP boundary.
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"../../etc/passwd"}},"id":50}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Should return a protocol error rejecting the traversal path
    assert!(
        response["error"].is_object(),
        "expected error for traversal path: {response}"
    );
    let msg = response["error"]["message"]
        .as_str()
        .expect("expected error message");
    assert!(
        msg.contains("must be relative"),
        "expected path validation error: {msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_constraints_absolute_path_returns_empty() {
    // /etc/passwd should be rejected at the MCP boundary.
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_constraints","arguments":{"path":"/etc/passwd"}},"id":51}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Should return a protocol error rejecting the absolute path
    assert!(
        response["error"].is_object(),
        "expected error for absolute path: {response}"
    );
    let msg = response["error"]["message"]
        .as_str()
        .expect("expected error message");
    assert!(
        msg.contains("must be relative"),
        "expected path validation error: {msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

// ── Oversized input tests (lory-eqsf) ───────────────────────────────

#[test]
fn lory_commit_oversized_intent_returns_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // intent with > 5000 chars should return invalid_params error
    let big_intent = "x".repeat(5001);
    let call_msg = format!(
        r#"{{"jsonrpc":"2.0","method":"tools/call","params":{{"name":"lory_commit","arguments":{{"intent":"{big_intent}"}}}},"id":52}}"#
    );
    let response = send_and_receive(&mut stdin, &stdout, &call_msg);

    assert!(
        response["error"].is_object(),
        "expected error for oversized intent: {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("intent") && err_msg.contains("maximum length"),
        "error should mention intent max length: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_commit_oversized_body_returns_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // body with > 50000 chars should return invalid_params error
    let big_body = "y".repeat(50001);
    let call_msg = format!(
        r#"{{"jsonrpc":"2.0","method":"tools/call","params":{{"name":"lory_commit","arguments":{{"intent":"Valid intent","body":"{big_body}"}}}},"id":53}}"#
    );
    let response = send_and_receive(&mut stdin, &stdout, &call_msg);

    assert!(
        response["error"].is_object(),
        "expected error for oversized body: {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("body") && err_msg.contains("maximum length"),
        "error should mention body max length: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_rejected_oversized_keyword_returns_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // keyword with > 256 chars should return invalid_params error
    let big_keyword = "z".repeat(257);
    let call_msg = format!(
        r#"{{"jsonrpc":"2.0","method":"tools/call","params":{{"name":"lory_rejected","arguments":{{"path":"src/","keyword":"{big_keyword}"}}}},"id":54}}"#
    );
    let response = send_and_receive(&mut stdin, &stdout, &call_msg);

    assert!(
        response["error"].is_object(),
        "expected error for oversized keyword: {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("keyword") && err_msg.contains("maximum length"),
        "error should mention keyword max length: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

/// Helper: start lory-mcp as a subprocess in a temp git repo with .lory/ initialized.
fn start_server(repo_dir: &std::path::Path) -> std::process::Child {
    let bin = assert_cmd::cargo::cargo_bin("lory-mcp");
    Command::new(bin)
        .arg("--repo")
        .arg(repo_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start lory-mcp")
}

/// Helper: send a JSON-RPC message and read the response.
fn send_and_receive(
    stdin: &mut impl Write,
    stdout: &MessageReader,
    msg: &str,
) -> serde_json::Value {
    writeln!(stdin, "{msg}").expect("write failed");
    stdin.flush().expect("flush failed");

    let line = stdout.recv_line();
    serde_json::from_str(&line).expect("invalid JSON response")
}

/// Helper: send a notification (no response expected).
///
/// JSON-RPC notifications have no response, so this helper cannot wait for
/// one. Callers that need to know the notification has been *processed*
/// (not just written) must follow it with a request whose response acts
/// as a synchronization barrier — see `initialize_session` for the
/// canonical pattern.
fn send_notification(stdin: &mut impl Write, msg: &str) {
    writeln!(stdin, "{msg}").expect("write failed");
    stdin.flush().expect("flush failed");
}

/// Helper: initialize the MCP session (required before any tool calls).
fn initialize_session(stdin: &mut impl Write, stdout: &MessageReader) -> serde_json::Value {
    let init_msg = r#"{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}},"id":1}"#;
    let response = send_and_receive(stdin, stdout, init_msg);

    let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    send_notification(stdin, notif);

    // Synchronization barrier: send a cheap request and wait for its
    // response. JSON-RPC processes messages in order, so once we've seen
    // the `tools/list` reply we know the server has already handled
    // `notifications/initialized`. Replaces the previous 100ms sleep,
    // which raced on slow CI runners.
    let barrier_msg = r#"{"jsonrpc":"2.0","method":"tools/list","params":{},"id":99}"#;
    let _ = send_and_receive(stdin, stdout, barrier_msg);

    response
}

/// Build a fresh temp git repo with a single lory-enriched commit.
///
/// Each call spawns 5 git subprocesses (init, 2× config, add, commit). Use
/// this for tests that *mutate* the working tree or the index — the
/// per-test isolation lets those tests run in parallel without colliding
/// on `src/auth.rs` or the repository state. Tests that are truly
/// read-only should call `shared_read_only_repo()` instead so they pay
/// the setup cost once for the whole suite.
fn setup_test_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    populate_fixture_repo(dir.path());
    dir
}

/// Populate `path` with a git repo + lory-enriched commit.
///
/// Split out of `setup_test_repo` so the shared-fixture initializer can
/// reuse the same sequence without duplicating the subprocess calls and
/// the commit message string.
fn populate_fixture_repo(path: &Path) {
    // Each helper must check `status.success()`, not just `.expect()` —
    // the latter only catches spawn failure. A missing git identity on
    // a CI runner would otherwise produce a silently broken fixture and
    // mask real MCP test failures. Mirrors `run_git` in the CLI tests.
    let run = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn `git {}`: {e}", args.join(" ")));
        assert!(
            output.status.success(),
            "`git {}` exited with {}: stdout={} stderr={}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    };

    run(&["init"]);
    run(&["config", "user.email", "test@test.com"]);
    run(&["config", "user.name", "Test"]);

    // Create a file and a lory-enriched commit
    std::fs::create_dir_all(path.join("src")).unwrap();
    std::fs::write(path.join("src/auth.rs"), "fn auth() {}").unwrap();

    run(&["add", "-A"]);

    // Trailers use Lory vocabulary keys (spec Section 4.1):
    // Constraint, Rejected, Directive, Confidence, Scope-risk, Reversibility
    let commit_msg = "Use opaque tokens for auth

Constraint: Auth service does not support token introspection
Constraint: Must support revocation within 5 minutes
Rejected: JWT with short expiry | No revocation mechanism
Directive: Update token_store abstraction when adding auth providers
Confidence: high
Scope-risk: moderate
Reversibility: migration-needed";

    run(&["commit", "-m", commit_msg]);
}

/// Return the path to a single fixture repo shared across every
/// read-only test in the suite.
///
/// The audit bead `lory-jyb.15` flagged the previous pattern of calling
/// `setup_test_repo()` in each of 30+ MCP tests: each call spawned 5 git
/// subprocesses (init, 2× config, add, commit) and then each test spawned
/// its own lory-mcp server. Under cargo test's default parallelism that
/// is ~200 subprocess spawns and 30+ independent temp git repos per
/// test run, and MCP test wall-clock time dominated the workspace
/// test suite.
///
/// Share one fixture via `OnceLock`. The fixture is built by the first
/// test to call this function; subsequent calls (including concurrent
/// calls from other test threads) block briefly inside `get_or_init`
/// and then receive the same `&'static Path`. Each test still spawns
/// its own `lory-mcp` child and its own stdin/stdout pipes against
/// that path — what's shared is the on-disk git repo and its
/// pre-warmed `.lory/index.db`.
///
/// **Only read-only tests may use this fixture.** The working tree is
/// shared, so any test that writes `src/auth.rs`, stages a change, or
/// successfully calls `lory_commit` *must* call `setup_test_repo()`
/// instead — otherwise parallel tests race on filesystem state. The
/// only two current mutators are `lory_commit_with_uppercase_enums`
/// (which successfully creates a commit) and
/// `lory_commit_path_traversal_in_files_returns_error` (which writes
/// and stages a file before the server rejects the commit).
///
/// The fixture's `.lory/index.db` is pre-warmed by calling
/// `QueryEngine::from_repo` once from the initializer thread. This
/// serializes the initial index sync so the subsequent parallel
/// lory-mcp spawns all find an already-populated, already-synced
/// database and hit the `check_or_create_index_db` regular-file
/// branch rather than racing on first-time creation.
fn shared_read_only_repo() -> &'static Path {
    static SHARED: OnceLock<tempfile::TempDir> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let dir = tempfile::tempdir().expect("failed to create shared fixture tempdir");
            populate_fixture_repo(dir.path());
            // Pre-warm .lory/index.db by running the same initialization
            // path that `lory-mcp --repo <path>` would run. This happens
            // on a single thread inside OnceLock, so there are no races
            // against concurrent test-owned lory-mcp spawns that come
            // after this function returns.
            let _ = lory_core::query::engine::QueryEngine::from_repo(dir.path(), false)
                .expect("pre-warm lory index");
            dir
        })
        .path()
}

/// With `[index] auto_init = false` and no index, the server does not
/// start, and says why in words (lory-0bs3).
#[test]
fn server_without_an_index_asks_for_lory_init_when_auto_init_is_off() {
    let repo = setup_test_repo();
    let lory_dir = repo.path().join(".lory");
    std::fs::create_dir_all(&lory_dir).unwrap();
    std::fs::write(lory_dir.join("config.toml"), "[index]\nauto_init = false\n").unwrap();

    let output = Command::new(assert_cmd::cargo::cargo_bin("lory-mcp"))
        .arg("--repo")
        .arg(repo.path())
        .stdin(Stdio::null())
        .output()
        .expect("failed to run lory-mcp");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("run `lory init` first"), "stderr: {stderr}");
    assert!(!lory_dir.join("index.db").exists());
}

#[test]
fn server_starts_and_responds_to_initialize() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    let response = initialize_session(&mut stdin, &stdout);

    // Check response structure
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 1);
    assert!(response["result"]["capabilities"]["tools"].is_object());
    assert_eq!(response["result"]["serverInfo"]["name"], "lory-mcp");

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn server_lists_all_eleven_tools() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let list_msg = r#"{"jsonrpc":"2.0","method":"tools/list","id":2}"#;
    let response = send_and_receive(&mut stdin, &stdout, list_msg);

    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools should be array");
    assert_eq!(tools.len(), 11, "expected 11 tools, got {}", tools.len());

    // Verify all expected tool names
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"lory_context"));
    assert!(names.contains(&"lory_constraints"));
    assert!(names.contains(&"lory_rejected"));
    assert!(names.contains(&"lory_directives"));
    assert!(names.contains(&"lory_stale"));
    assert!(names.contains(&"lory_coverage"));
    assert!(names.contains(&"lory_commit"));
    assert!(names.contains(&"lory_validate"));
    assert!(names.contains(&"lory_review"));
    assert!(names.contains(&"lory_preflight"));
    assert!(names.contains(&"lory_export"));

    // Each tool should have description and inputSchema
    for tool in tools {
        assert!(
            tool["description"].is_string(),
            "tool missing description: {tool}"
        );
        assert!(
            tool["inputSchema"].is_object(),
            "tool missing inputSchema: {tool}"
        );
    }

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_context_returns_results_for_enriched_repo() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");

    // Should contain our constraint and rejection
    assert!(
        text.contains("C:"),
        "expected constraints in output: {text}"
    );
    assert!(text.contains("R:"), "expected rejections in output: {text}");
    assert!(text.contains("D:"), "expected directives in output: {text}");
    assert!(
        text.contains("token introspection") || text.contains("opaque tokens"),
        "expected auth context: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_context_nonexistent_path_returns_empty() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"nonexistent/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("No decision context"),
        "expected empty result message: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_constraints_returns_constraints() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_constraints","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("C:"),
        "expected constraint prefix in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_validate_reports_on_commits() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_validate","arguments":{"count":1}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    // Should show PASS or FAIL status
    assert!(
        text.contains("PASS") || text.contains("FAIL") || text.contains("WARN"),
        "expected validation status: {text}"
    );
    assert!(text.contains("commits"), "expected summary: {text}");

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_coverage_returns_report() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_coverage","arguments":{}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("coverage:"),
        "expected coverage report: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_rejected_returns_rejections() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_rejected","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("R:"),
        "expected rejection info in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_directives_returns_directives() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_directives","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("D:"),
        "expected directive info in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_review_returns_report() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_review","arguments":{"staged":false}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // The test repo has no staged changes, so review should succeed with a
    // "no changes" message rather than returning an error.
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_review");
    assert!(
        text.contains("No changes to review"),
        "expected 'No changes to review' in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_commit_with_uppercase_enums() {
    // Mutating test: stages src/auth.rs and successfully creates a
    // commit via the MCP server, then inspects `git log`. Must hold
    // its own fresh fixture so the committed state doesn't bleed into
    // other read-only tests running in parallel.
    let fresh = setup_test_repo();
    let mut child = start_server(fresh.path());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // Stage a change for the commit
    std::fs::write(fresh.path().join("src/auth.rs"), "fn auth() { /* v2 */ }").unwrap();
    git_add_all(fresh.path());

    // Call lory_commit with uppercase enum values (should be normalized via to_lowercase)
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Improve auth module","confidence":"High","scope_risk":"Narrow","reversibility":"Clean"}},"id":4}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    assert!(
        text.contains("Commit created"),
        "expected commit success: {text}"
    );

    // Verify trailers were written with normalized (lowercase) enum values
    drop(stdin);
    let _ = child.wait();

    let log_output = Command::new("git")
        .args([
            "-C",
            fresh.path().to_str().unwrap(),
            "log",
            "-1",
            "--format=%B",
        ])
        .output()
        .expect("git log failed");
    let commit_msg = String::from_utf8_lossy(&log_output.stdout);
    assert!(
        commit_msg.contains("Confidence: high"),
        "expected normalized 'Confidence: high' trailer in commit, got:\n{commit_msg}"
    );
}

#[test]
fn lory_commit_rate_limit_rejects_second_call() {
    // Mutating test: fresh fixture with `.lory/config.toml` pinning the
    // commit rate limit to 1/minute so a second `lory_commit` inside the
    // same session is guaranteed to hit the limiter before reaching the
    // commit machinery. Exercises lory-7c6.14 end-to-end through the
    // MCP transport so a regression in the wiring (forgetting to acquire
    // the limiter, reading the wrong config field, etc.) is caught
    // alongside the unit tests in `rate_limit.rs`.
    let fresh = setup_test_repo();
    std::fs::create_dir_all(fresh.path().join(".lory")).expect("mkdir .lory");
    std::fs::write(
        fresh.path().join(".lory/config.toml"),
        "[mcp]\ncommit_rate_limit_per_minute = 1\n",
    )
    .expect("write config.toml");

    let mut child = start_server(fresh.path());
    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // First commit — should succeed and consume the one-slot budget.
    std::fs::write(fresh.path().join("src/auth.rs"), "fn auth() { /* v2 */ }").unwrap();
    git_add_all(fresh.path());
    let call1 = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"first commit"}},"id":10}"#;
    let resp1 = send_and_receive(&mut stdin, &stdout, call1);
    assert!(
        resp1["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Commit created"),
        "first commit should succeed: {resp1}"
    );

    // Second commit — stage new changes so "nothing to commit" cannot
    // reach the same error surface; the limiter must reject first.
    std::fs::write(fresh.path().join("src/auth.rs"), "fn auth() { /* v3 */ }").unwrap();
    git_add_all(fresh.path());
    let call2 = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"second commit"}},"id":11}"#;
    let resp2 = send_and_receive(&mut stdin, &stdout, call2);

    assert!(
        resp2["error"].is_object(),
        "second commit must be rejected by the limiter: {resp2}"
    );
    let msg = resp2["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("rate limit"),
        "error message should mention rate limit, got: {msg}"
    );
    let data = &resp2["error"]["data"];
    assert_eq!(
        data["error"].as_str(),
        Some("rate_limited"),
        "error data should carry a rate_limited marker: {data}"
    );
    assert_eq!(
        data["limit_per_minute"].as_u64(),
        Some(1),
        "error data should report the configured limit: {data}"
    );
    let retry_after = data["retry_after_seconds"]
        .as_u64()
        .expect("retry_after_seconds must be a u64");
    assert!(
        (1..=60).contains(&retry_after),
        "retry_after_seconds should be in (0, 60]: {retry_after}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_commit_rejects_invalid_enum() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Test","confidence":"super-high"}},"id":5}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // rmcp 3 reports argument-deserialization failures in-band as a tool
    // execution error (`isError: true`) rather than a JSON-RPC error, so the
    // calling model sees the message and can correct its arguments. Errors
    // raised by our own handlers via McpError::invalid_params are still
    // JSON-RPC errors (see the security edge-case tests near the top).
    assert!(
        response["error"].is_null() && response["result"]["isError"] == true,
        "expected an in-band tool error for invalid enum: {response}"
    );
    let err_msg = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    // The error is raised at JSON deserialization time (lory-245l). The
    // message includes the invalid value and the list of accepted values.
    assert!(
        err_msg.contains("super-high") && err_msg.contains("low"),
        "expected deserialize error naming the bad value and the allowed set: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_stale_returns_results() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_stale","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Should return a successful result (text content), even if no stale constraints found
    assert!(
        response["result"].is_object(),
        "expected result from lory_stale: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_stale");
    // The commit is seconds old, so nothing should be stale.
    assert!(
        text.contains("No stale constraints found"),
        "expected 'No stale constraints found' for a fresh repo: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_validate_strict_mode() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_validate","arguments":{"count":1,"strict":true}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content");
    // Should show PASS or FAIL status
    assert!(
        text.contains("PASS") || text.contains("FAIL") || text.contains("WARN"),
        "expected validation status: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_context_with_since_parameter() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"src/","since":"2020-01-01"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Should return a successful result with text content
    assert!(
        response["result"].is_object(),
        "expected result from lory_context with since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_context with since");
    assert!(
        text.contains("[")
            || text.contains("No decision")
            || text.contains("C:")
            || text.contains("D:"),
        "expected context or empty message in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

// ── Preflight tests ────────────────────────────────────────────────

#[test]
fn lory_preflight_returns_report() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_preflight","arguments":{}},"id":20}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_preflight: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_preflight");

    // The response is a JSON report; parse it and verify structure
    let report: serde_json::Value =
        serde_json::from_str(text).expect("preflight output should be valid JSON");
    assert!(
        report["checks"].is_array(),
        "expected 'checks' array in preflight report: {report}"
    );
    assert!(
        report["total_issues"].is_number(),
        "expected 'total_issues' number in preflight report: {report}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_preflight_strict_mode_returns_tool_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_preflight","arguments":{"strict":true}},"id":21}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    // Strict mode should return a result (not a protocol error), containing
    // the structured JSON report. If there are issues, is_error will be true.
    assert!(
        response["result"].is_object(),
        "expected result (not protocol error) from strict preflight: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from strict preflight");

    // The response should still be valid JSON with the report structure
    let report: serde_json::Value =
        serde_json::from_str(text).expect("strict preflight output should be valid JSON");
    assert!(
        report["checks"].is_array(),
        "expected 'checks' array in strict preflight report: {report}"
    );
    assert!(
        report["total_issues"].is_number(),
        "expected 'total_issues' in strict preflight report: {report}"
    );

    // If there are issues, the result should have is_error set
    let is_error = response["result"]["isError"].as_bool().unwrap_or(false);
    let total_issues = report["total_issues"].as_u64().unwrap_or(0);
    if total_issues > 0 {
        assert!(
            is_error,
            "expected is_error=true when total_issues={total_issues}"
        );
    }

    drop(stdin);
    let _ = child.wait();
}

// ── Export tests ───────────────────────────────────────────────────

#[test]
fn lory_export_returns_jsonl() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_export","arguments":{"format":"json"}},"id":30}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_export json: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_export json");

    // Each non-empty line should be valid JSON (JSONL format)
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(trimmed);
        assert!(
            parsed.is_ok(),
            "expected valid JSON per line, got parse error for: {trimmed}"
        );
    }

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_export_human_format() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_export","arguments":{"format":"human"}},"id":31}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_export human: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_export human");

    // Human-readable format starts lines with [date hash] pattern
    assert!(
        text.contains('['),
        "expected '[' date pattern in human output: {text}"
    );
    // Should contain constraint/rejection/directive markers
    assert!(
        text.contains("C:") || text.contains("R:") || text.contains("D:"),
        "expected decision markers in human output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_export_invalid_format_returns_error() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_export","arguments":{"format":"xml"}},"id":32}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["error"].is_object(),
        "expected error for invalid format 'xml': {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("invalid format") || err_msg.contains("xml"),
        "error should mention the invalid format: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

// ── --since filtering on constraints/rejected/directives ──────────

#[test]
fn lory_constraints_with_since_future_filters_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-future date should filter out all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_constraints","arguments":{"path":"src/","since":"2099-01-01"}},"id":40}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_constraints with future since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_constraints with since");
    // With a far-future since date, no constraints should match
    assert!(
        !text.contains("C:"),
        "expected no constraints with future since date, but got: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_constraints_with_since_past_includes_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-past date should include all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_constraints","arguments":{"path":"src/","since":"2005-01-01"}},"id":41}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_constraints with past since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains("C:"),
        "expected constraints with past since date: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_rejected_with_since_future_filters_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-future date should filter out all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_rejected","arguments":{"path":"src/","since":"2099-01-01"}},"id":42}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_rejected with future since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_rejected with since");
    // With a far-future since date, no rejections should match
    assert!(
        !text.contains("R:"),
        "expected no rejections with future since date, but got: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_rejected_with_since_past_includes_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-past date should include all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_rejected","arguments":{"path":"src/","since":"2005-01-01"}},"id":43}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_rejected with past since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains("R:"),
        "expected rejections with past since date: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_directives_with_since_future_filters_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-future date should filter out all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_directives","arguments":{"path":"src/","since":"2099-01-01"}},"id":44}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_directives with future since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_directives with since");
    // With a far-future since date, no directives should match
    assert!(
        !text.contains("D:"),
        "expected no directives with future since date, but got: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_directives_with_since_past_includes_all() {
    let mut child = start_server(shared_read_only_repo());

    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &stdout);

    // A far-past date should include all results
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_directives","arguments":{"path":"src/","since":"2005-01-01"}},"id":45}"#;
    let response = send_and_receive(&mut stdin, &stdout, call_msg);

    assert!(
        response["result"].is_object(),
        "expected result from lory_directives with past since: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains("D:"),
        "expected directives with past since date: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

/// Call `name` with `arguments` and return the first text block of the
/// result.
fn call_tool_text(
    stdin: &mut impl Write,
    stdout: &MessageReader,
    id: u64,
    name: &str,
    arguments: serde_json::Value,
) -> String {
    let msg = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
        "id": id,
    });
    let response = send_and_receive(stdin, stdout, &msg.to_string());
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content from {name}: {response}"))
        .to_string()
}

/// The server syncs its index before each query, so decisions made after
/// it started show up without a restart: committed through `lory_commit`,
/// committed with plain git, or added as a lory note (lory-2m0u).
#[test]
fn query_tools_see_decisions_made_after_startup() {
    // Mutating test: commits and writes notes, so it needs its own repo.
    let fresh = setup_test_repo();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(fresh.path())
            .output()
            .expect("failed to spawn git");
        assert!(
            output.status.success(),
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let mut child = start_server(fresh.path());
    let mut stdin = child.stdin.take().unwrap();
    let stdout = MessageReader::new(child.stdout.take().unwrap());
    initialize_session(&mut stdin, &stdout);
    let constraints = |stdin: &mut std::process::ChildStdin, id: u64, path: &str| {
        call_tool_text(
            stdin,
            &stdout,
            id,
            "lory_constraints",
            serde_json::json!({"path": path}),
        )
    };

    let before = constraints(&mut stdin, 10, "src/");
    assert!(!before.contains("Queue stays bounded"), "{before}");

    // A commit made with plain git.
    std::fs::write(fresh.path().join("src/queue.rs"), "fn queue() {}").unwrap();
    git(&["add", "src/queue.rs"]);
    git(&[
        "commit",
        "-m",
        "Add a queue\n\nConstraint: Queue stays bounded",
    ]);
    let after_git = constraints(&mut stdin, 11, "src/queue.rs");
    assert!(after_git.contains("Queue stays bounded"), "{after_git}");

    // A commit made through the server itself.
    std::fs::write(fresh.path().join("src/pool.rs"), "fn pool() {}").unwrap();
    git_add_all(fresh.path());
    let committed = call_tool_text(
        &mut stdin,
        &stdout,
        12,
        "lory_commit",
        serde_json::json!({
            "intent": "Add a worker pool",
            "constraints": ["Pool holds at most eight workers"],
            "confidence": "high",
            "scope_risk": "narrow",
            "reversibility": "clean",
        }),
    );
    assert!(committed.contains("Commit created"), "{committed}");
    let after_commit = constraints(&mut stdin, 13, "src/pool.rs");
    assert!(
        after_commit.contains("at most eight workers"),
        "{after_commit}"
    );

    // A lory note on the fixture's first commit, as `lory backfill` writes.
    git(&[
        "notes",
        "--ref=lory",
        "add",
        "-m",
        "Constraint: Auth tokens rotate daily",
        "HEAD~2",
    ]);
    let after_note = constraints(&mut stdin, 14, "src/auth.rs");
    assert!(
        after_note.contains("Auth tokens rotate daily"),
        "{after_note}"
    );

    drop(stdin);
    let _ = child.wait();
}
