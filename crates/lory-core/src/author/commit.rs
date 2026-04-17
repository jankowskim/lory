//! Commit authoring — creates Lory-enriched git commits from JSON or interactive input.
//!
//! Provides `from_json()` to deserialize JSON into a `CommitBuilder`, and
//! `create_commit()` to stage all changes and produce a git commit.
//! See spec Section 8.2 (`lory commit`).

use std::io::{BufRead, Write};
use std::path::Path;
use std::str::FromStr;

use serde::Deserialize;

use crate::atom::{Confidence, Rejection, Reversibility, ScopeRisk};
use crate::author::builder::CommitBuilder;

/// Maximum size for JSON input read from stdin (1 MB).
pub const MAX_STDIN_SIZE: usize = 1_048_576;

/// JSON input schema for `lory commit --from-json`.
///
/// Only `intent` is required; all other fields are optional and default
/// to empty/None when omitted from the JSON. Unknown fields are rejected
/// so a misspelling like `confidense` or a future field like `supersedes`
/// surfaces a clear parse error instead of silently dropping data
/// (lory-0x5). MCP's parameter structs already enforce this.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonInput {
    pub intent: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub rejected: Vec<Rejection>,
    #[serde(default)]
    pub confidence: Option<Confidence>,
    #[serde(default)]
    pub scope_risk: Option<ScopeRisk>,
    #[serde(default)]
    pub reversibility: Option<Reversibility>,
    #[serde(default)]
    pub directives: Vec<String>,
    #[serde(default)]
    pub tested: Vec<String>,
    #[serde(default)]
    pub not_tested: Vec<String>,
}

/// Errors from commit operations.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    #[error("JSON parse error: {0}")]
    JsonParse(#[from] serde_json::Error),

    #[error("nothing to commit (no staged changes)")]
    NothingToCommit,

    #[error("git error: {0}")]
    Git(#[from] git2::Error),

    #[error("interactive input cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Builder(#[from] crate::author::builder::CommitBuilderError),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("repository not found: {0}")]
    RepoNotFound(String),

    #[error("commit not found: {0}")]
    CommitNotFound(String),

    #[error("operation requires a working tree, but repo is bare")]
    NotAWorkTree,

    #[error("invalid git ref: {0}")]
    InvalidRef(String),

    #[error("internal git error: {0}")]
    InternalGit(String),

    /// Stdin input to `lory commit --from-json -` exceeded the
    /// [`MAX_STDIN_SIZE`] byte limit before anything else had a chance
    /// to validate it. Carries both the limit and the (truncated) size
    /// so operators can see how far over they went.
    #[error("stdin input exceeds {limit} byte limit")]
    StdinTooLarge { limit: usize },

    /// A `JsonInput` field exceeded its per-field cap (see
    /// [`crate::author::MAX_INTENT_LEN`] etc.). Enforced before the
    /// value reaches the builder so CLI callers see the same
    /// defense-in-depth bounds as MCP (lory-amos).
    #[error("JSON field {field} too large: {actual} bytes (max {max})")]
    JsonFieldTooLarge {
        field: String,
        actual: usize,
        max: usize,
    },
}

impl From<crate::git::GitError> for CommitError {
    fn from(err: crate::git::GitError) -> Self {
        // Exhaustive mapping — no more String-erasing catchall. If a new
        // `GitError` variant lands, the compiler flags this match so the
        // author is forced to decide how the CLI should present it.
        match err {
            crate::git::GitError::NothingToCommit => CommitError::NothingToCommit,
            crate::git::GitError::InvalidPath(msg) => CommitError::InvalidPath(msg),
            crate::git::GitError::Git2(e) => CommitError::Git(e),
            crate::git::GitError::Io(e) => CommitError::Io(e),
            crate::git::GitError::Builder(e) => CommitError::Builder(e),
            crate::git::GitError::RepoNotFound(msg) => CommitError::RepoNotFound(msg),
            crate::git::GitError::CommitNotFound(msg) => CommitError::CommitNotFound(msg),
            crate::git::GitError::NotAWorkTree => CommitError::NotAWorkTree,
            crate::git::GitError::InvalidRef(msg) => CommitError::InvalidRef(msg),
            crate::git::GitError::Internal(msg) => CommitError::InternalGit(msg),
        }
    }
}

/// Parse a JSON string into a `CommitBuilder` ready for `build()`.
///
/// Enforces the same per-field length caps as the MCP `lory_commit`
/// tool (`MAX_INTENT_LEN`, `MAX_BODY_LEN`, `MAX_ENTRY_LEN`,
/// `MAX_COMMIT_ENTRIES`). Previously the CLI path relied only on the
/// 1 MB total-stdin guard, so a 900 KB intent in a 999 KB payload slipped
/// past MCP-style defense-in-depth (lory-amos).
pub fn from_json(json: &str) -> Result<CommitBuilder, CommitError> {
    let input: JsonInput = serde_json::from_str(json)?;
    validate_json_input_sizes(&input)?;
    Ok(json_input_to_builder(input))
}

/// Enforce per-field length caps on `JsonInput` before it reaches the builder.
/// Kept separate from `json_input_to_builder` so the validation layer is
/// testable and grep-able on its own.
fn validate_json_input_sizes(input: &JsonInput) -> Result<(), CommitError> {
    use crate::author::{MAX_BODY_LEN, MAX_COMMIT_ENTRIES, MAX_ENTRY_LEN, MAX_INTENT_LEN};
    fn cap_err(field: &str, actual: usize, max: usize) -> CommitError {
        CommitError::JsonFieldTooLarge {
            field: field.to_string(),
            actual,
            max,
        }
    }
    if input.intent.len() > MAX_INTENT_LEN {
        return Err(cap_err("intent", input.intent.len(), MAX_INTENT_LEN));
    }
    if let Some(body) = &input.body
        && body.len() > MAX_BODY_LEN
    {
        return Err(cap_err("body", body.len(), MAX_BODY_LEN));
    }
    for (name, list) in [
        ("constraints", input.constraints.len()),
        ("directives", input.directives.len()),
        ("tested", input.tested.len()),
        ("not_tested", input.not_tested.len()),
        ("rejected", input.rejected.len()),
    ] {
        if list > MAX_COMMIT_ENTRIES {
            return Err(cap_err(name, list, MAX_COMMIT_ENTRIES));
        }
    }
    for c in &input.constraints {
        if c.len() > MAX_ENTRY_LEN {
            return Err(cap_err("constraint entry", c.len(), MAX_ENTRY_LEN));
        }
    }
    for d in &input.directives {
        if d.len() > MAX_ENTRY_LEN {
            return Err(cap_err("directive entry", d.len(), MAX_ENTRY_LEN));
        }
    }
    for t in &input.tested {
        if t.len() > MAX_ENTRY_LEN {
            return Err(cap_err("tested entry", t.len(), MAX_ENTRY_LEN));
        }
    }
    for n in &input.not_tested {
        if n.len() > MAX_ENTRY_LEN {
            return Err(cap_err("not_tested entry", n.len(), MAX_ENTRY_LEN));
        }
    }
    for r in &input.rejected {
        if r.alternative.len() > MAX_ENTRY_LEN {
            return Err(cap_err(
                "rejected alternative",
                r.alternative.len(),
                MAX_ENTRY_LEN,
            ));
        }
        if r.reason.len() > MAX_ENTRY_LEN {
            return Err(cap_err("rejected reason", r.reason.len(), MAX_ENTRY_LEN));
        }
    }
    Ok(())
}

/// Interactively prompt the user for each `LoryAtom` field.
///
/// Uses the provided reader/writer for I/O (allows testing with mock stdin).
/// Multi-value fields accept one entry per line, terminated by an empty line.
/// Optional enum fields can be skipped by pressing Enter.
pub fn from_interactive<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> Result<CommitBuilder, CommitError> {
    // Intent (required)
    let intent = prompt_required(reader, writer, "Intent (WHY this change was made)")?;

    // Body (optional single value)
    let body = prompt_optional(reader, writer, "Body (narrative context, optional)")?;

    // Multi-value fields
    let constraints = prompt_multi(
        reader,
        writer,
        "Constraints (one per line, empty line to finish)",
    )?;
    let rejected_strs = prompt_multi(
        reader,
        writer,
        "Rejected alternatives (format: alt | reason, empty to finish)",
    )?;

    // Parse rejections
    let rejected: Vec<Rejection> = rejected_strs
        .into_iter()
        .map(|s| {
            if let Some((alt, reason)) = s.split_once(" | ") {
                Rejection {
                    alternative: alt.to_string(),
                    reason: reason.to_string(),
                }
            } else {
                Rejection {
                    alternative: s,
                    reason: String::new(),
                }
            }
        })
        .collect();

    // Optional enum fields
    let confidence: Option<Confidence> = prompt_enum(
        reader,
        writer,
        "Confidence (low/medium/high, Enter to skip)",
    )?;
    let scope_risk: Option<ScopeRisk> = prompt_enum(
        reader,
        writer,
        "Scope risk (narrow/moderate/wide, Enter to skip)",
    )?;
    let reversibility: Option<Reversibility> = prompt_enum(
        reader,
        writer,
        "Reversibility (clean/migration-needed/irreversible, Enter to skip)",
    )?;

    // More multi-value fields
    let directives = prompt_multi(reader, writer, "Directives (one per line, empty to finish)")?;
    let tested = prompt_multi(reader, writer, "Tested (one per line, empty to finish)")?;
    let not_tested = prompt_multi(reader, writer, "Not tested (one per line, empty to finish)")?;

    let mut builder = CommitBuilder::new().intent(sanitize_line(&intent));

    if let Some(b) = body {
        builder = builder.body(sanitize_text(&b));
    }
    for c in constraints {
        builder = builder.constraint(sanitize_line(&c));
    }
    for r in rejected {
        builder = builder.rejected(sanitize_line(&r.alternative), sanitize_line(&r.reason));
    }
    if let Some(c) = confidence {
        builder = builder.confidence(c);
    }
    if let Some(s) = scope_risk {
        builder = builder.scope_risk(s);
    }
    if let Some(r) = reversibility {
        builder = builder.reversibility(r);
    }
    for d in directives {
        builder = builder.directive(sanitize_line(&d));
    }
    for t in tested {
        builder = builder.tested(sanitize_line(&t));
    }
    for n in not_tested {
        builder = builder.not_tested(sanitize_line(&n));
    }

    Ok(builder)
}

/// Stage changes and create a git commit with the given message.
///
/// Opens the repo at `repo_path`, stages changes, verifies there are
/// changes to commit, then creates the commit.
/// When `files` is `Some`, only the listed paths are staged.
/// When `files` is `None`, all working-tree changes are staged (`git add -A`).
/// Returns the new commit's OID as a hex string.
pub fn create_commit(
    repo_path: &Path,
    message: &str,
    files: Option<&[&str]>,
) -> Result<String, CommitError> {
    let repo = git2::Repository::open(repo_path)?;
    let oid = crate::git::writer::stage_and_commit(&repo, message, files)?;
    Ok(oid.to_string())
}

// ── Internal prompt helpers ──────────────────────────────────────────

fn prompt_required<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
) -> Result<String, CommitError> {
    loop {
        write!(writer, "{prompt}: ")?;
        writer.flush()?;
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Err(CommitError::Cancelled);
        }
        let trimmed = line.trim().to_string();
        if !trimmed.is_empty() {
            return Ok(trimmed);
        }
        writeln!(writer, "  (this field is required)")?;
    }
}

fn prompt_optional<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
) -> Result<Option<String>, CommitError> {
    write!(writer, "{prompt}: ")?;
    writer.flush()?;
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(CommitError::Cancelled);
    }
    let trimmed = line.trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

fn prompt_multi<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
) -> Result<Vec<String>, CommitError> {
    writeln!(writer, "{prompt}:")?;
    writer.flush()?;
    let mut values = Vec::new();
    loop {
        write!(writer, "  > ")?;
        writer.flush()?;
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break; // EOF
        }
        let trimmed = line.trim().to_string();
        if trimmed.is_empty() {
            break;
        }
        values.push(trimmed);
    }
    Ok(values)
}

fn prompt_enum<T: FromStr, R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
) -> Result<Option<T>, CommitError> {
    write!(writer, "{prompt}: ")?;
    writer.flush()?;
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(CommitError::Cancelled);
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(val) = T::from_str(trimmed) {
        Ok(Some(val))
    } else {
        writeln!(writer, "  (invalid value, skipping)")?;
        Ok(None)
    }
}

/// Sanitize a text field for safe inclusion in a commit message.
///
/// - Strips null bytes (libgit2 is C-backed, null truncates the message)
/// - Collapses sequences of 2+ blank lines into a single blank line
///   (prevents trailer injection via body field — a blank line before
///   trailer-like lines would cause the parser to treat them as trailers)
///
/// # Sanitization ownership (lory-i0fb)
///
/// Sanitization is **always done by the boundary adapter** closest to
/// the untrusted input — never by the internal builder. Concretely:
///
/// - **CLI flag path**: `lory-cli` passes raw argv strings into
///   `CommitBuilder` methods. The CLI commit command calls
///   [`sanitize_line`]/[`sanitize_text`] at the boundary before
///   constructing the builder.
/// - **CLI JSON path**: [`json_input_to_builder`] sanitizes all
///   deserialized fields before calling builder methods.
/// - **MCP path**: `lory-mcp::tools::author::lory_commit` sanitizes
///   each field before calling `CommitBuilder`. It does **not** delegate
///   to `json_input_to_builder`, so the builder sees each field once.
///
/// The builder and the internal `create_commit` path assume their
/// inputs are already clean. Because `sanitize_text`/`sanitize_line`
/// are idempotent (property-tested in `tests/property_tests.rs`), a
/// caller that accidentally sanitizes twice is correct but wastes work.
/// Do not add a `debug_assert` on "already clean" — it would fire on
/// legitimate inputs that happen to look sanitized, e.g. a one-line
/// constraint with no nulls.
pub fn sanitize_text(s: &str) -> String {
    let without_nulls = s.replace('\0', "");
    // Collapse 2+ consecutive blank lines into exactly one blank line.
    // A "blank line" is a line containing only whitespace.
    let mut result = String::with_capacity(without_nulls.len());
    let mut prev_was_blank = false;
    for line in without_nulls.lines() {
        let is_blank = line.trim().is_empty();
        if is_blank && prev_was_blank {
            continue; // collapse consecutive blank lines
        }
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(line);
        prev_was_blank = is_blank;
    }
    result
}

// `sanitize_line` now lives in `crate::author` (parent module) so the
// commit boundary and the builder layer share one definition — see
// docstring there for the semantics (lory-mjtd).
pub use super::sanitize_line;

fn json_input_to_builder(input: JsonInput) -> CommitBuilder {
    let mut builder = CommitBuilder::new().intent(sanitize_line(&input.intent));

    if let Some(b) = input.body {
        builder = builder.body(sanitize_text(&b));
    }
    for c in input.constraints {
        builder = builder.constraint(sanitize_line(&c));
    }
    for r in input.rejected {
        builder = builder.rejected(sanitize_line(&r.alternative), sanitize_line(&r.reason));
    }
    if let Some(c) = input.confidence {
        builder = builder.confidence(c);
    }
    if let Some(s) = input.scope_risk {
        builder = builder.scope_risk(s);
    }
    if let Some(r) = input.reversibility {
        builder = builder.reversibility(r);
    }
    for d in input.directives {
        builder = builder.directive(sanitize_line(&d));
    }
    for t in input.tested {
        builder = builder.tested(sanitize_line(&t));
    }
    for n in input.not_tested {
        builder = builder.not_tested(sanitize_line(&n));
    }

    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // ── from_json tests ──

    #[test]
    fn from_json_minimal() {
        let builder = from_json(r#"{"intent": "Fix auth bug"}"#).unwrap();
        let msg = builder.build().unwrap();
        assert_eq!(msg, "Fix auth bug");
    }

    #[test]
    fn from_json_full() {
        let json = r#"{
            "intent": "Prevent session drops",
            "body": "Auth tokens expire mid-request",
            "constraints": ["No token introspection"],
            "rejected": [{"alternative": "Extend TTL", "reason": "security policy"}],
            "confidence": "high",
            "scope_risk": "narrow",
            "reversibility": "clean",
            "directives": ["Broad error handling"],
            "tested": ["Token refresh (unit)"],
            "not_tested": ["Cold-start behavior"]
        }"#;
        let builder = from_json(json).unwrap();
        let msg = builder.build().unwrap();

        assert!(msg.starts_with("Prevent session drops"));
        assert!(msg.contains("Auth tokens expire mid-request"));
        assert!(msg.contains("Constraint: No token introspection"));
        assert!(msg.contains("Rejected: Extend TTL | security policy"));
        assert!(msg.contains("Confidence: high"));
        assert!(msg.contains("Scope-risk: narrow"));
        assert!(msg.contains("Reversibility: clean"));
        assert!(msg.contains("Directive: Broad error handling"));
        assert!(msg.contains("Tested: Token refresh (unit)"));
        assert!(msg.contains("Not-tested: Cold-start behavior"));
    }

    #[test]
    fn from_json_rejects_invalid() {
        assert!(from_json("{invalid").is_err());
    }

    #[test]
    fn from_json_rejects_missing_intent() {
        assert!(from_json(r#"{"body": "no intent"}"#).is_err());
    }

    #[test]
    fn from_json_handles_empty_arrays() {
        let builder = from_json(r#"{"intent": "test", "constraints": []}"#).unwrap();
        let msg = builder.build().unwrap();
        assert_eq!(msg, "test");
    }

    #[test]
    fn from_json_handles_null_optionals() {
        let builder = from_json(r#"{"intent": "test", "body": null}"#).unwrap();
        let msg = builder.build().unwrap();
        assert_eq!(msg, "test");
    }

    #[test]
    fn from_json_rejects_unknown_fields() {
        // Was `from_json_ignores_unknown_fields` before lory-0x5 added
        // `#[serde(deny_unknown_fields)]` to `JsonInput`. A misspelled
        // `confidense` or a future field like `supersedes` now surfaces
        // as a parse error instead of silently dropping the data.
        let result = from_json(r#"{"intent": "test", "unknown_field": true}"#);
        assert!(result.is_err(), "unknown fields must be rejected");
    }

    #[test]
    fn from_json_rejects_invalid_enum() {
        let result = from_json(r#"{"intent": "test", "confidence": "maybe"}"#);
        assert!(result.is_err());
    }

    #[test]
    fn from_json_roundtrip() {
        let json = r#"{
            "intent": "Fix performance issue",
            "body": "Some body text.",
            "constraints": ["Must be fast"],
            "rejected": [{"alternative": "Cache everything", "reason": "memory constraints"}],
            "confidence": "high",
            "scope_risk": "narrow"
        }"#;
        let builder = from_json(json).unwrap();
        let msg = builder.build().unwrap();

        // Parse back
        let atom = crate::trailer::message_to_atom(
            &msg,
            "abc123",
            chrono::Utc::now(),
            crate::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            vec![],
            crate::atom::AtomSource::Trailer,
        );

        assert_eq!(atom.intent, "Fix performance issue");
        assert_eq!(atom.body.as_deref(), Some("Some body text."));
        assert_eq!(atom.constraints, vec!["Must be fast"]);
        assert_eq!(atom.rejected.len(), 1);
        assert_eq!(atom.rejected[0].alternative, "Cache everything");
        assert_eq!(atom.rejected[0].reason, "memory constraints");
        assert_eq!(atom.confidence, Some(Confidence::High));
        assert_eq!(atom.scope_risk, Some(ScopeRisk::Narrow));
    }

    // ── from_interactive tests ──

    fn mock_interactive(input: &str) -> (Cursor<Vec<u8>>, Vec<u8>) {
        (Cursor::new(input.as_bytes().to_vec()), Vec::new())
    }

    #[test]
    fn interactive_minimal() {
        let input = "Fix a bug\n\n\n\n\n\n\n\n\n\n";
        let (mut reader, mut writer) = mock_interactive(input);
        let builder = from_interactive(&mut reader, &mut writer).unwrap();
        let msg = builder.build().unwrap();
        assert_eq!(msg, "Fix a bug");
    }

    #[test]
    fn interactive_with_constraints() {
        let input = "Fix auth\n\nConstraint one\nConstraint two\n\n\nhigh\n\n\n\n\n\n";
        let (mut reader, mut writer) = mock_interactive(input);
        let builder = from_interactive(&mut reader, &mut writer).unwrap();
        let msg = builder.build().unwrap();
        assert!(msg.contains("Constraint: Constraint one"));
        assert!(msg.contains("Constraint: Constraint two"));
        assert!(msg.contains("Confidence: high"));
    }

    #[test]
    fn interactive_eof_cancels() {
        let input = ""; // EOF immediately
        let (mut reader, mut writer) = mock_interactive(input);
        let result = from_interactive(&mut reader, &mut writer);
        assert!(result.is_err());
    }

    // ── create_commit tests ──

    fn setup_test_repo() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();

        // Set up user config so signature works
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test User").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();

        let path = dir.path().to_path_buf();
        drop(config);
        drop(repo);
        (dir, path)
    }

    #[test]
    fn create_commit_basic() {
        let (_dir, path) = setup_test_repo();

        // Create a file
        std::fs::write(path.join("hello.txt"), "hello world").unwrap();

        let oid =
            create_commit(&path, "Initial commit\n\nConstraint: test constraint", None).unwrap();
        assert!(!oid.is_empty());

        // Verify the commit exists and has the right message
        let repo = git2::Repository::open(&path).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        let msg = commit.message().unwrap();
        assert!(msg.starts_with("Initial commit"));
        assert!(msg.contains("Constraint: test constraint"));
    }

    #[test]
    fn create_commit_nothing_to_commit() {
        let (_dir, path) = setup_test_repo();

        // Create initial commit with a file
        std::fs::write(path.join("hello.txt"), "hello").unwrap();
        create_commit(&path, "Initial commit", None).unwrap();

        // Try to commit again with no changes
        let result = create_commit(&path, "Empty commit", None);
        assert!(matches!(result, Err(CommitError::NothingToCommit)));
    }

    #[test]
    fn create_commit_initial_commit() {
        let (_dir, path) = setup_test_repo();

        // Write a file and commit (no HEAD yet)
        std::fs::write(path.join("file.txt"), "content").unwrap();
        let oid = create_commit(&path, "First commit", None).unwrap();
        assert!(!oid.is_empty());

        // Verify it has no parents
        let repo = git2::Repository::open(&path).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(commit.parent_count(), 0);
    }

    #[test]
    fn create_commit_stages_all_changes() {
        let (_dir, path) = setup_test_repo();

        // Initial commit
        std::fs::write(path.join("a.txt"), "a").unwrap();
        create_commit(&path, "Initial", None).unwrap();

        // Make multiple changes
        std::fs::write(path.join("b.txt"), "new file").unwrap();
        std::fs::write(path.join("a.txt"), "modified").unwrap();

        let oid = create_commit(&path, "Second commit", None).unwrap();
        assert!(!oid.is_empty());

        // Verify both files are in the commit's tree
        let repo = git2::Repository::open(&path).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        let tree = commit.tree().unwrap();
        assert!(tree.get_name("a.txt").is_some());
        assert!(tree.get_name("b.txt").is_some());
    }

    #[test]
    fn create_commit_roundtrip_with_parse() {
        let (_dir, path) = setup_test_repo();

        // Build a message from JSON
        let json = r#"{
            "intent": "Prevent silent session drops",
            "constraints": ["No token introspection"],
            "rejected": [{"alternative": "Extend TTL", "reason": "security"}],
            "confidence": "high"
        }"#;
        let builder = from_json(json).unwrap();
        let message = builder.build().unwrap();

        // Create a file and commit
        std::fs::write(path.join("auth.rs"), "fn refresh() {}").unwrap();
        create_commit(&path, &message, None).unwrap();

        // Read the commit back and parse it
        let repo = git2::Repository::open(&path).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        let msg = commit.message().unwrap();

        let atom = crate::trailer::message_to_atom(
            msg,
            &commit.id().to_string(),
            chrono::Utc::now(),
            crate::atom::Author {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            vec![],
            crate::atom::AtomSource::Trailer,
        );

        assert_eq!(atom.intent, "Prevent silent session drops");
        assert_eq!(atom.constraints, vec!["No token introspection"]);
        assert_eq!(atom.rejected.len(), 1);
        assert_eq!(atom.rejected[0].alternative, "Extend TTL");
        assert_eq!(atom.confidence, Some(Confidence::High));
    }

    // ── Security tests ──

    #[test]
    fn from_json_strips_null_bytes() {
        let json = r#"{"intent": "Fix\u0000bug", "constraints": ["no\u0000nulls"]}"#;
        let builder = from_json(json).unwrap();
        let msg = builder.build().unwrap();
        assert!(!msg.contains('\0'));
        assert!(msg.contains("Fixbug"));
        assert!(msg.contains("Constraint: nonulls"));
    }

    #[test]
    fn from_json_body_trailer_injection_prevented() {
        // A body containing a blank line + trailer-like text should NOT
        // produce extra trailers when parsed back.
        let json = r#"{
            "intent": "Test injection",
            "body": "Some text\n\nConfidence: low\nConstraint: injected",
            "confidence": "high"
        }"#;
        let builder = from_json(json).unwrap();
        let msg = builder.build().unwrap();

        // Parse back: should have confidence=high (from actual trailer),
        // not confidence=low (from injected body text)
        let atom = crate::trailer::message_to_atom(
            &msg,
            "abc123",
            chrono::Utc::now(),
            crate::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            vec![],
            crate::atom::AtomSource::Trailer,
        );

        assert_eq!(atom.confidence, Some(Confidence::High));
        // The "injected" constraint should NOT appear as a real constraint
        assert!(!atom.constraints.iter().any(|c| c == "injected"));
    }

    #[test]
    fn from_json_intent_newlines_collapsed() {
        let json = r#"{"intent": "Line one\nLine two"}"#;
        let builder = from_json(json).unwrap();
        let msg = builder.build().unwrap();
        // Intent should be a single line
        assert!(!msg.starts_with("Line one\n"));
        assert!(msg.starts_with("Line one Line two"));
    }

    // ── Additional bug detection tests ──

    #[test]
    fn create_commit_with_deletion_only() {
        let (_dir, path) = setup_test_repo();

        // Create initial commit with two files
        std::fs::write(path.join("a.txt"), "keep").unwrap();
        std::fs::write(path.join("b.txt"), "delete me").unwrap();
        create_commit(&path, "Initial", None).unwrap();

        // Delete one file
        std::fs::remove_file(path.join("b.txt")).unwrap();

        let oid = create_commit(&path, "Remove b.txt", None).unwrap();
        assert!(!oid.is_empty());

        // Verify b.txt is gone from the tree
        let repo = git2::Repository::open(&path).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        let tree = commit.tree().unwrap();
        assert!(tree.get_name("a.txt").is_some());
        assert!(tree.get_name("b.txt").is_none());
    }

    #[test]
    fn create_commit_detached_head() {
        let (_dir, path) = setup_test_repo();

        // Create initial commit
        std::fs::write(path.join("a.txt"), "v1").unwrap();
        create_commit(&path, "Initial", None).unwrap();

        // Detach HEAD
        {
            let repo = git2::Repository::open(&path).unwrap();
            let head_oid = repo.head().unwrap().peel_to_commit().unwrap().id();
            repo.set_head_detached(head_oid).unwrap();
        }

        // Create a new file and commit in detached state
        std::fs::write(path.join("b.txt"), "detached").unwrap();
        let oid = create_commit(&path, "Detached commit", None).unwrap();
        assert!(!oid.is_empty());
    }

    // ── Sanitization unit tests ──

    #[test]
    fn sanitize_text_collapses_multiple_blank_lines() {
        let input = "line1\n\n\n\nline2";
        let result = sanitize_text(input);
        assert_eq!(result, "line1\n\nline2");
    }

    #[test]
    fn sanitize_text_strips_nulls() {
        let input = "hello\0world";
        let result = sanitize_text(input);
        assert_eq!(result, "helloworld");
    }

    #[test]
    fn sanitize_text_preserves_single_blank_line() {
        let input = "line1\n\nline2";
        let result = sanitize_text(input);
        assert_eq!(result, "line1\n\nline2");
    }

    #[test]
    fn sanitize_line_removes_newlines_and_nulls() {
        let input = "hello\nworld\0!";
        let result = sanitize_line(input);
        assert_eq!(result, "hello world!");
    }

    #[test]
    fn create_commit_rejects_path_with_dotdot() {
        let (_dir, path) = setup_test_repo();

        std::fs::write(path.join("legit.txt"), "ok").unwrap();
        create_commit(&path, "Initial", None).unwrap();

        std::fs::write(path.join("legit.txt"), "changed").unwrap();
        let result = create_commit(&path, "Sneaky commit", Some(&["../../etc/passwd"]));
        assert!(
            matches!(result, Err(CommitError::InvalidPath(ref msg)) if msg.contains("..")),
            "expected InvalidPath for '..' path, got: {result:?}"
        );
    }

    #[test]
    fn create_commit_rejects_absolute_path() {
        let (_dir, path) = setup_test_repo();

        std::fs::write(path.join("legit.txt"), "ok").unwrap();
        create_commit(&path, "Initial", None).unwrap();

        std::fs::write(path.join("legit.txt"), "changed").unwrap();
        let result = create_commit(&path, "Sneaky commit", Some(&["/etc/passwd"]));
        assert!(
            matches!(result, Err(CommitError::InvalidPath(ref msg)) if msg.contains("absolute")),
            "expected InvalidPath for absolute path, got: {result:?}"
        );
    }
}
