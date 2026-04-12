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
