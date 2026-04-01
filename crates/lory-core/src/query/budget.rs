//! Token budget management for context-budget-aware output.
//!
//! Ensures query results fit within a specified token budget, truncating
//! or summarizing as needed to respect agent context window constraints.
//! See spec Design Principle 5 and Section 7.2.
//!
//! # Budget algorithm (spec §7.2)
//!
//! 1. Receive a ranked list of atoms (already sorted by relevance score).
//! 2. Estimate token count per atom using `estimate_tokens()` (~4 chars per token).
//! 3. Walk the list, accumulating tokens. Include each atom while
//!    `running_total + atom_tokens <= budget`.
//! 4. Once the budget is exhausted, stop including atoms.
//! 5. If there are omitted atoms, generate a summary string describing
//!    what was left out (count and types of atoms).
//! 6. The summary is always included as metadata — it does not count
//!    against the token budget.
//!
//! # Token estimation
//!
//! Token count is approximated as `rendered_chars / 4`, where the rendered
//! representation includes the atom's intent, body, constraints, rejections,
//! directives, and metadata fields. This matches the spec's "~4 chars per
//! token" heuristic.
//!
//! The estimation targets the **compact** output format (spec §7.3) since
//! that is what agents typically consume. Human-readable format may use
//! more tokens but we budget conservatively.

use crate::atom::LoryAtom;
use crate::query::engine::ScoredAtom;

/// Approximate characters per token for budget estimation.
/// See spec Section 7.2: "~4 chars per token".
pub(crate) const CHARS_PER_TOKEN: u32 = 4;

/// Result of budget trimming.
#[derive(Debug)]
pub struct BudgetResult {
    /// Atoms that fit within the budget, in score order.
    pub included: Vec<ScoredAtom>,
    /// Total estimated tokens of included atoms.
    pub included_tokens: u32,
    /// Number of atoms that were omitted.
    pub omitted_count: usize,
    /// Human-readable summary of omitted atoms (always included as metadata,
    /// not counted against the token budget). `None` when no atoms are omitted.
    /// Example: `"3 additional atoms omitted (2 with constraints, 1 with directives)"`
    pub summary: Option<String>,
}

/// Estimate the token count for a rendered [`LoryAtom`].
///
/// Approximation: count the total characters of all rendered fields
/// and divide by [`CHARS_PER_TOKEN`].
///
/// Fields counted:
/// - intent (always present)
/// - body (if present)
/// - each constraint string
/// - each rejection (alternative + reason)
/// - each directive string
/// - metadata line (confidence, `scope_risk`, reversibility)
/// - each tested / `not_tested` string
///
/// Returns at least 1 token for any non-empty atom.
#[must_use]
pub(crate) fn estimate_tokens(atom: &LoryAtom) -> u32 {
    let mut chars: usize = 0;

    chars += atom.intent.len();

    if let Some(ref body) = atom.body {
        chars += body.len();
    }

    for c in &atom.constraints {
        chars += c.len();
    }

    for r in &atom.rejected {
        chars += r.alternative.len() + r.reason.len();
    }

    for d in &atom.directives {
        chars += d.len();
    }

    // Metadata line: use known display lengths to avoid heap allocations.
    if let Some(ref conf) = atom.confidence {
        use crate::atom::Confidence;
        chars += "confidence=".len()
            + match conf {
                Confidence::Low => 3,
                Confidence::Medium => 6,
                Confidence::High => 4,
            };
    }
    if let Some(ref risk) = atom.scope_risk {
        use crate::atom::ScopeRisk;
        chars += "scope-risk=".len()
            + match risk {
                ScopeRisk::Narrow => 6,
                ScopeRisk::Moderate => 8,
                ScopeRisk::Wide => 4,
            };
    }
    if let Some(ref rev) = atom.reversibility {
        use crate::atom::Reversibility;
        chars += "reversibility=".len()
            + match rev {
                Reversibility::Clean => 5,
                Reversibility::MigrationNeeded => 16,
                Reversibility::Irreversible => 12,
            };
    }

    for t in &atom.tested {
        chars += t.len();
    }
    for t in &atom.not_tested {
        chars += t.len();
    }

    let tokens = u32::try_from(chars).unwrap_or(u32::MAX) / CHARS_PER_TOKEN;
    tokens.max(1)
}

/// Trim a ranked list of scored atoms to fit within the token budget.
///
/// The input `atoms` must already be sorted by relevance score (highest
/// first). This function walks the list greedily, including atoms while
/// they fit.
///
/// # Budget summary
///
/// If atoms are omitted, a summary string is always generated describing
/// the omitted content. The summary is metadata and does not count
/// against the token budget.
#[must_use]
pub(crate) fn trim_to_budget(atoms: Vec<ScoredAtom>, budget: u32) -> BudgetResult {
    let mut included = Vec::new();
    let mut included_tokens: u32 = 0;
    let mut omitted = Vec::new();

    for sa in atoms {
        let tok = estimate_tokens(&sa.atom);
        if included_tokens.saturating_add(tok) <= budget {
            included_tokens += tok;
            included.push(sa);
        } else {
            omitted.push(sa);
        }
    }

    let omitted_count = omitted.len();
    // Summary is always generated when atoms are omitted — it's metadata
    // about what was left out, not content that should count against the
    // token budget.
    let summary = generate_omission_summary(&omitted);

    BudgetResult {
        included,
        included_tokens,
        omitted_count,
        summary,
    }
}

/// Generate a human-readable summary of omitted atoms.
///
/// Returns `None` if no atoms were omitted.
///
/// # Format
///
/// `"{n} additional atoms omitted ({details})"`
///
/// Where `{details}` breaks down the omitted atoms by content type.
#[must_use]
pub(crate) fn generate_omission_summary(omitted: &[ScoredAtom]) -> Option<String> {
    if omitted.is_empty() {
        return None;
    }

    let mut with_constraints = 0usize;
    let mut with_rejections = 0usize;
    let mut with_directives = 0usize;

    for sa in omitted {
        if !sa.atom.constraints.is_empty() {
            with_constraints += 1;
        }
        if !sa.atom.rejected.is_empty() {
            with_rejections += 1;
        }
        if !sa.atom.directives.is_empty() {
            with_directives += 1;
        }
    }

    let mut details = Vec::new();
    if with_constraints > 0 {
        details.push(format!("{with_constraints} with constraints"));
    }
    if with_rejections > 0 {
        details.push(format!("{with_rejections} with rejections"));
    }
    if with_directives > 0 {
        details.push(format!("{with_directives} with directives"));
    }

    let n = omitted.len();
    if details.is_empty() {
        Some(format!("{n} additional atoms omitted"))
    } else {
        Some(format!(
            "{n} additional atoms omitted ({})",
            details.join(", ")
        ))
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{Confidence, LoryAtom, Rejection, ScopeRisk};
    use crate::test_fixtures::TestAtomBuilder;

    // ── Helpers ──────────────────────────────────────────────────────

    fn make_atom(intent: &str, files: &[&str]) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash(&format!("{:0>12x}", intent.len()))
            .intent(intent)
            .files(files)
            .days_ago(0)
            .build()
    }

    fn scored(atom: LoryAtom, score: f64) -> ScoredAtom {
        ScoredAtom {
            atom,
            score,
            compacted: false,
        }
    }

    fn atom_with_constraints(n: usize) -> LoryAtom {
        let constraints: Vec<String> = (0..n).map(|i| format!("Constraint {i}")).collect();
        let constraint_refs: Vec<&str> = constraints.iter().map(String::as_str).collect();
        TestAtomBuilder::new()
            .intent("Atom with constraints")
            .files(&["src/a.rs"])
            .constraints(&constraint_refs)
            .days_ago(0)
            .build()
    }

    fn atom_with_directives(n: usize) -> LoryAtom {
        let directives: Vec<String> = (0..n).map(|i| format!("Directive {i}")).collect();
        let directive_refs: Vec<&str> = directives.iter().map(String::as_str).collect();
        TestAtomBuilder::new()
            .intent("Atom with directives")
            .files(&["src/b.rs"])
            .directives(&directive_refs)
            .days_ago(0)
            .build()
    }

    // ── estimate_tokens ──────────────────────────────────────────────

    #[test]
    fn estimate_tokens_minimal_atom() {
        let atom = make_atom("Fix bug", &["src/main.rs"]);
        let tokens = estimate_tokens(&atom);
        assert!(tokens >= 1, "expected >= 1 tokens, got {tokens}");
    }

    #[test]
    fn estimate_tokens_counts_all_fields() {
        let bare = make_atom("Fix bug", &["src/main.rs"]);
        let mut rich = make_atom("Fix bug", &["src/main.rs"]);
        rich.body = Some("A detailed explanation of the fix.".to_string());
        rich.constraints = vec!["Must not break API".to_string()];
        rich.rejected = vec![Rejection {
            alternative: "Rewrite everything".to_string(),
            reason: "too risky".to_string(),
        }];
        rich.directives = vec!["Check upstream first".to_string()];
        rich.confidence = Some(Confidence::High);
        rich.scope_risk = Some(ScopeRisk::Wide);

        let bare_tokens = estimate_tokens(&bare);
        let rich_tokens = estimate_tokens(&rich);
        assert!(
            rich_tokens > bare_tokens,
            "rich ({rich_tokens}) should exceed bare ({bare_tokens})"
        );
    }

    #[test]
    fn estimate_tokens_returns_at_least_one() {
        let atom = make_atom("X", &[]);
        assert!(estimate_tokens(&atom) >= 1);
    }

    // ── trim_to_budget ───────────────────────────────────────────────

    #[test]
    fn trim_includes_all_when_under_budget() {
        let atoms = vec![
            scored(make_atom("Fix A", &["a.rs"]), 0.9),
            scored(make_atom("Fix B", &["b.rs"]), 0.8),
        ];
        let result = trim_to_budget(atoms, 10_000);
        assert_eq!(result.included.len(), 2);
        assert_eq!(result.omitted_count, 0);
        assert!(result.summary.is_none());
    }

    #[test]
    fn trim_respects_budget_limit() {
        let atoms = vec![
            scored(make_atom("Short", &["a.rs"]), 0.9),
            scored(
                make_atom(
                    "A very long intent that should consume many tokens by itself",
                    &["b.rs"],
                ),
                0.8,
            ),
            scored(make_atom("Another", &["c.rs"]), 0.7),
        ];
        let result = trim_to_budget(atoms, 5);
        assert!(
            result.included.len() < 3,
            "should not include all 3 atoms with budget=5"
        );
        assert!(result.omitted_count > 0);
    }

    #[test]
    fn trim_included_tokens_within_budget() {
        let atoms = vec![
            scored(make_atom("Alpha", &["a.rs"]), 0.9),
            scored(make_atom("Bravo", &["b.rs"]), 0.8),
            scored(make_atom("Charlie", &["c.rs"]), 0.7),
        ];
        let budget = 10;
        let result = trim_to_budget(atoms, budget);
        assert!(
            result.included_tokens <= budget,
            "included_tokens {} exceeds budget {}",
            result.included_tokens,
            budget
        );
    }

    #[test]
    fn trim_preserves_score_order() {
        let atoms = vec![
            scored(make_atom("Best", &["a.rs"]), 0.95),
            scored(make_atom("Good", &["b.rs"]), 0.80),
            scored(make_atom("OK", &["c.rs"]), 0.60),
        ];
        let result = trim_to_budget(atoms, 10_000);
        for i in 1..result.included.len() {
            assert!(
                result.included[i - 1].score >= result.included[i].score,
                "atoms not in score order at index {i}"
            );
        }
    }

    #[test]
    fn trim_zero_budget_includes_nothing_but_has_summary() {
        let atoms = vec![scored(make_atom("X", &["a.rs"]), 0.9)];
        let result = trim_to_budget(atoms, 0);
        assert!(result.included.is_empty());
        assert_eq!(result.omitted_count, 1);
        // Summary should still be generated even at budget=0
        assert!(
            result.summary.is_some(),
            "should have summary even at budget=0"
        );
    }

    // ── Budget summary ───────────────────────────────────────────────

    #[test]
    fn summary_mentions_omitted_count() {
        let omitted = vec![
            scored(atom_with_constraints(2), 0.5),
            scored(atom_with_constraints(1), 0.4),
            scored(atom_with_directives(1), 0.3),
        ];
        let summary = generate_omission_summary(&omitted).unwrap();
        assert!(
            summary.contains('3'),
            "summary should mention 3 omitted atoms: {summary}"
        );
    }

    #[test]
    fn summary_categorizes_by_content_type() {
        let omitted = vec![
            scored(atom_with_constraints(2), 0.5),
            scored(atom_with_directives(1), 0.3),
        ];
        let summary = generate_omission_summary(&omitted).unwrap();
        assert!(
            summary.contains("constraint"),
            "should mention constraints: {summary}"
        );
        assert!(
            summary.contains("directive"),
            "should mention directives: {summary}"
        );
    }

    #[test]
    fn summary_none_when_nothing_omitted() {
        let summary = generate_omission_summary(&[]);
        assert!(summary.is_none());
    }
}
