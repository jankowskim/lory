//! Commit authoring — builds Lory-enriched commit messages and creates git commits.
//!
//! Provides a builder API for constructing commit messages with structured
//! trailers conforming to the Lory trailer protocol, plus JSON/interactive
//! input parsing and git commit creation.
//! See spec Section 4 (Layer A) and Section 8 (CLI: `lory commit`).

pub mod builder;
pub mod commit;
pub mod validator;

use crate::atom::{Confidence, Reversibility, ScopeRisk};

/// Maximum length for a commit intent (subject line).
///
/// Shared between the MCP `lory_commit` tool and the CLI `lory commit
/// --from-json` path so both adapters enforce the same per-field caps.
/// Previously MCP had these caps inline and the CLI relied only on the
/// 1 MB total-stdin guard, so a 900 KB `intent` value in a 999 KB JSON
/// payload would slip past the MCP-style defense-in-depth (lory-amos).
pub const MAX_INTENT_LEN: usize = 5000;

/// Maximum length for the commit body (prose between intent and trailers).
pub const MAX_BODY_LEN: usize = 50_000;

/// Maximum length for any single trailer-bound entry (constraint,
/// directive, tested, not_tested, rejected alt/reason).
pub const MAX_ENTRY_LEN: usize = 5000;

/// Maximum number of entries in any trailer-bound `Vec<String>` field.
/// Defends against a pathological 100000-entry `constraints` array.
pub const MAX_COMMIT_ENTRIES: usize = 100;

/// Canonical sanitizer for any string destined for a commit message or
/// git-note trailer value.
///
/// Replaces newlines with a space, strips carriage returns, and strips
/// NUL bytes. Newlines MUST NOT survive because `format_trailers` emits
/// each trailer as `{key}: {value}\n`; an embedded `\n` would split the
/// trailer across two lines and the second half would terminate
/// `parse_trailers`' backwards scan, silently dropping every trailer
/// above it. NULs are stripped for the same C-FFI-safety reason as
/// `validate_path` (rusqlite/git2 pass paths through C strings which
/// truncate at the first NUL).
///
/// Previously `commit.rs` had this function with replace-with-space
/// semantics while `builder.rs` had its own `sanitize_trailer_value`
/// that stripped newlines entirely. A value routed through only the
/// builder path became `"foobar"` where the CLI boundary produced
/// `"foo bar"` — a measurable divergence for the same input. Unified
/// here on the replace-with-space behaviour so passing a value through
/// both paths is idempotent (lory-mjtd).
pub fn sanitize_line(s: impl Into<String>) -> String {
    let s: String = s.into();
    s.replace('\0', "").replace('\n', " ").replace('\r', "")
}

/// Rejected alternative considered during authoring.
///
/// This mirrors the `Rejected:` trailer semantics (alternative | reason)
/// without imposing a serde shape, so MCP / CLI layers can convert from
/// their own input types without round-tripping through JSON.
#[derive(Debug, Clone)]
pub struct RejectedAlternative {
    pub alternative: String,
    pub reason: String,
}

/// Bundle of per-commit authoring parameters.
///
/// Previously the MCP `lory_commit` wrapper took 12 positional arguments
/// — most of them `Option<&[String]>` — and carried a
/// `#[allow(clippy::too_many_arguments)]` escape hatch. Two adjacent
/// list fields swapped at a call site would compile silently but
/// produce the wrong commit trailers.
///
/// Bundling the parameters into a named struct makes call sites
/// field-checked and gives adapters (MCP, CLI, future library consumers)
/// a single place to construct a commit request.
#[derive(Debug, Default)]
pub struct CommitRequest {
    /// WHY this change was made (commit subject line). Required.
    pub intent: String,
    /// Extended prose body. Optional.
    pub body: Option<String>,
    /// Active constraints that influenced this decision.
    pub constraints: Vec<String>,
    /// Alternatives considered and rejected, with their reasons.
    pub rejected: Vec<RejectedAlternative>,
    /// Confidence level for the decision.
    pub confidence: Option<Confidence>,
    /// Scope-of-change risk classification.
    pub scope_risk: Option<ScopeRisk>,
    /// Reversibility classification.
    pub reversibility: Option<Reversibility>,
    /// Forward-looking directives for future maintainers.
    pub directives: Vec<String>,
    /// What was tested.
    pub tested: Vec<String>,
    /// What was NOT tested.
    pub not_tested: Vec<String>,
    /// Specific files to include in the commit (defaults to all staged).
    pub files: Vec<String>,
}
