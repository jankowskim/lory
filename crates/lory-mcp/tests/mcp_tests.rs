//! Integration tests for the lory MCP server.
//!
//! Tests MCP tool call handling via the stdio transport.
//! See spec Section 9 (MCP Server Interface) for expected behavior.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

// ── Security edge case tests (lory-57ap) ────────────────────────────────

#[test]
fn lory_stale_older_than_days_exceeds_max_returns_error() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    // older_than_days = 5000 exceeds the 3650 cap
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_stale","arguments":{"older_than_days":5000}},"id":10}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    // Stage a change so there is something to commit
    std::fs::write(dir.path().join("src/auth.rs"), "fn auth() { /* v3 */ }").unwrap();
    Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir.path())
        .output()
        .expect("git add failed");

    // Attempt to commit with a path-traversal file path
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Sneaky commit","files":["../../etc/passwd"]}},"id":11}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

    // Should return an error due to path traversal rejection
    assert!(
        response["error"].is_object(),
        "expected error for path traversal in files: {response}"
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
    stdout: &mut impl BufRead,
    msg: &str,
) -> serde_json::Value {
    writeln!(stdin, "{msg}").expect("write failed");
    stdin.flush().expect("flush failed");

    let mut line = String::new();
    stdout.read_line(&mut line).expect("read failed");
    serde_json::from_str(&line).expect("invalid JSON response")
}

/// Helper: send a notification (no response expected).
fn send_notification(stdin: &mut impl Write, msg: &str) {
    writeln!(stdin, "{msg}").expect("write failed");
    stdin.flush().expect("flush failed");
    // Intentional short sleep: notifications have no response, so we need a brief
    // pause to let the server process the message before sending the next request.
    // A retry loop is not applicable here because there is nothing to poll.
    std::thread::sleep(Duration::from_millis(100));
}

/// Helper: initialize the MCP session (required before any tool calls).
fn initialize_session(stdin: &mut impl Write, stdout: &mut impl BufRead) -> serde_json::Value {
    let init_msg = r#"{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}},"id":1}"#;
    let response = send_and_receive(stdin, stdout, init_msg);

    let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    send_notification(stdin, notif);

    response
}

/// Create a temp git repo with a lory-enriched commit for testing.
fn setup_test_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let path = dir.path();

    // Initialize git repo
    Command::new("git")
        .args(["init"])
        .current_dir(path)
        .output()
        .expect("git init failed");

    Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(path)
        .output()
        .expect("git config failed");

    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(path)
        .output()
        .expect("git config failed");

    // Create a file and a lory-enriched commit
    std::fs::create_dir_all(path.join("src")).unwrap();
    std::fs::write(path.join("src/auth.rs"), "fn auth() {}").unwrap();

    Command::new("git")
        .args(["add", "-A"])
        .current_dir(path)
        .output()
        .expect("git add failed");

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

    Command::new("git")
        .args(["commit", "-m", commit_msg])
        .current_dir(path)
        .output()
        .expect("git commit failed");

    dir
}

#[test]
fn server_starts_and_responds_to_initialize() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let response = initialize_session(&mut stdin, &mut stdout);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let list_msg = r#"{"jsonrpc":"2.0","method":"tools/list","id":2}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, list_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"nonexistent/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_constraints","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_validate","arguments":{"count":1}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_coverage","arguments":{}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_rejected","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_directives","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_review","arguments":{"staged":false}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

    // Review may return a result or an error (e.g., no changes to review),
    // but should not crash or hang.
    assert!(
        response["result"].is_object() || response["error"].is_object(),
        "expected result or error from lory_review: {response}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_commit_with_uppercase_enums() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    // Stage a change for the commit
    std::fs::write(dir.path().join("src/auth.rs"), "fn auth() { /* v2 */ }").unwrap();
    Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir.path())
        .output()
        .expect("git add failed");

    // Call lory_commit with uppercase enum values (should be normalized via to_lowercase)
    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Improve auth module","confidence":"High","scope_risk":"Narrow","reversibility":"Clean"}},"id":4}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
            dir.path().to_str().unwrap(),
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
fn lory_commit_rejects_invalid_enum() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_commit","arguments":{"intent":"Test","confidence":"super-high"}},"id":5}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

    // Should return an error, not a result
    assert!(
        response["error"].is_object(),
        "expected error for invalid enum: {response}"
    );
    let err_msg = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("invalid confidence"),
        "expected confidence error message: {err_msg}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_stale_returns_results() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_stale","arguments":{"path":"src/"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

    // Should return a successful result (text content), even if no stale constraints found
    assert!(
        response["result"].is_object(),
        "expected result from lory_stale: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content from lory_stale");
    assert!(
        text.contains("STALE") || text.contains("No stale") || text.contains("stale"),
        "expected stale-related content in output: {text}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn lory_validate_strict_mode() {
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_validate","arguments":{"count":1,"strict":true}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
    let dir = setup_test_repo();
    let mut child = start_server(dir.path());

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    initialize_session(&mut stdin, &mut stdout);

    let call_msg = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"lory_context","arguments":{"path":"src/","since":"2020-01-01"}},"id":3}"#;
    let response = send_and_receive(&mut stdin, &mut stdout, call_msg);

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
