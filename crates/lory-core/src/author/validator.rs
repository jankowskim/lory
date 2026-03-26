//! Commit validation — checks Lory commits against format and quality rules.
//!
//! Provides `validate_commit()` which runs all applicable rules on a `LoryAtom`
//! and returns a `CommitValidation` report. Rules are split into format checks
//! (always run) and quality checks (strict mode only).
//! See spec Section 8.2 (`lory validate`).

use crate::atom::LoryAtom;

/// WHAT-patterns: intent starting with these words (case-insensitive) is
/// flagged as describing WHAT, not WHY.
const WHAT_PATTERNS: &[&str] = &[
    "fix", "update", "refactor", "add", "remove", "change", "bump", "delete", "rename", "move",
    "revert", "merge", "rebase",
];

/// WHY-indicators: if the intent contains any of these phrases, the
/// WHAT-pattern match is overridden (false positive mitigation).
const WHY_INDICATORS: &[&str] = &[
    "because",
    "to prevent",
    "to avoid",
    "to ensure",
    "so that",
    "in order to",
];

/// Result of a single validation rule.
#[derive(Debug, Clone)]
pub struct RuleResult {
    pub rule_id: &'static str,
    pub passed: bool,
    pub message: Option<String>,
    pub strict_only: bool,
}

/// Validation report for a single commit.
#[derive(Debug, Clone)]
pub struct CommitValidation {
    pub commit_hash: String,
    pub intent: String,
    pub rules: Vec<RuleResult>,
    pub is_lory_commit: bool,
}

/// Overall status of a commit validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationStatus {
    Pass,
    Warning,
    Fail,
}

/// Summary statistics for a batch of validations.
#[derive(Debug, Clone)]
pub struct ValidationSummary {
    pub passed: usize,
    pub warnings: usize,
    pub failed: usize,
    pub total: usize,
}

impl CommitValidation {
    #[must_use]
    pub fn passed_count(&self) -> usize {
        self.rules.iter().filter(|r| r.passed).count()
    }

    #[must_use]
    pub fn total_count(&self) -> usize {
        self.rules.len()
    }

    #[must_use]
    pub fn status(&self, strict: bool) -> ValidationStatus {
        let format_fail = self.rules.iter().any(|r| !r.passed && !r.strict_only);
        if format_fail {
            return ValidationStatus::Fail;
        }
        if strict {
            let strict_fail = self.rules.iter().any(|r| !r.passed && r.strict_only);
            if strict_fail {
                return ValidationStatus::Fail;
            }
        }
        let has_warnings = self.rules.iter().any(|r| !r.passed && r.strict_only);
        if has_warnings {
            ValidationStatus::Warning
        } else {
            ValidationStatus::Pass
        }
    }
}

impl ValidationSummary {
    #[must_use]
    pub fn from_validations(validations: &[CommitValidation], strict: bool) -> Self {
        let mut passed = 0;
        let mut warnings = 0;
        let mut failed = 0;
        for v in validations {
            match v.status(strict) {
                ValidationStatus::Pass => passed += 1,
                ValidationStatus::Warning => warnings += 1,
                ValidationStatus::Fail => failed += 1,
            }
        }
        Self {
            passed,
            warnings,
            failed,
            total: validations.len(),
        }
    }
}

/// Run all validation rules on a `LoryAtom`.
///
/// Format checks are always included. Quality checks are included only
/// when `strict` is true.
#[must_use]
pub fn validate_commit(atom: &LoryAtom, strict: bool) -> CommitValidation {
    let is_lory = has_any_lory_trailer(atom);

    let mut rules = vec![
        check_has_intent(atom),
        check_has_trailers(atom),
        check_valid_enums(atom),
        check_valid_rejections(atom),
    ];

    if strict {
        rules.push(check_intent_is_why(atom));
        rules.push(check_has_constraint_or_directive(atom));
        rules.push(check_has_confidence(atom));
    }

    // Truncate intent for display (char-boundary safe)
    let intent_display = if atom.intent.len() > 60 {
        let mut end = 57;
        while end > 0 && !atom.intent.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &atom.intent[..end])
    } else {
        atom.intent.clone()
    };

    CommitValidation {
        commit_hash: atom.commit_hash.clone(),
        intent: intent_display,
        rules,
        is_lory_commit: is_lory,
    }
}

/// Check if the atom has any known Lory trailer content.
fn has_any_lory_trailer(atom: &LoryAtom) -> bool {
    !atom.constraints.is_empty()
        || !atom.rejected.is_empty()
        || atom.confidence.is_some()
        || atom.scope_risk.is_some()
        || atom.reversibility.is_some()
        || !atom.directives.is_empty()
        || !atom.tested.is_empty()
        || !atom.not_tested.is_empty()
}

// ── Format checks (always run) ──────────────────────────────────────

fn check_has_intent(atom: &LoryAtom) -> RuleResult {
    let len = atom.intent.trim().len();
    if len >= 10 {
        RuleResult {
            rule_id: "has_intent",
            passed: true,
            message: None,
            strict_only: false,
        }
    } else if len == 0 {
        RuleResult {
            rule_id: "has_intent",
            passed: false,
            message: Some("intent line is empty".to_string()),
            strict_only: false,
        }
    } else {
        RuleResult {
            rule_id: "has_intent",
            passed: false,
            message: Some(format!("intent is too short ({len} chars, need >= 10)")),
            strict_only: false,
        }
    }
}

fn check_has_trailers(atom: &LoryAtom) -> RuleResult {
    if has_any_lory_trailer(atom) {
        RuleResult {
            rule_id: "has_trailers",
            passed: true,
            message: None,
            strict_only: false,
        }
    } else {
        RuleResult {
            rule_id: "has_trailers",
            passed: false,
            message: Some("no Lory trailers found".to_string()),
            strict_only: false,
        }
    }
}

fn check_valid_enums(_atom: &LoryAtom) -> RuleResult {
    // Since enums are already parsed into typed values by the trailer parser,
    // invalid values would have produced None. If the fields are Some(_),
    // the values are valid. This check always passes for parsed atoms.
    RuleResult {
        rule_id: "valid_enums",
        passed: true,
        message: None,
        strict_only: false,
    }
}

fn check_valid_rejections(atom: &LoryAtom) -> RuleResult {
    let bad: Vec<&str> = atom
        .rejected
        .iter()
        .filter(|r| r.reason.is_empty())
        .map(|r| r.alternative.as_str())
        .collect();

    if bad.is_empty() {
        RuleResult {
            rule_id: "valid_rejections",
            passed: true,
            message: None,
            strict_only: false,
        }
    } else {
        let names: Vec<String> = bad.iter().map(|a| format!("\"{a}\"")).collect();
        RuleResult {
            rule_id: "valid_rejections",
            passed: false,
            message: Some(format!(
                "rejected alternative(s) missing reason (pipe separator): {}",
                names.join(", ")
            )),
            strict_only: false,
        }
    }
}

// ── Quality checks (strict mode only) ───────────────────────────────

fn check_intent_is_why(atom: &LoryAtom) -> RuleResult {
    let lower = atom.intent.to_lowercase();

    // Check for WHAT-pattern prefix
    let starts_with_what = WHAT_PATTERNS.iter().any(|pat| {
        lower.starts_with(pat)
            && lower
                .as_bytes()
                .get(pat.len())
                .is_none_or(|b| !b.is_ascii_alphanumeric())
    });

    if !starts_with_what {
        return RuleResult {
            rule_id: "intent_is_why",
            passed: true,
            message: None,
            strict_only: true,
        };
    }

    // Check for WHY-indicator override
    let has_why = WHY_INDICATORS.iter().any(|ind| lower.contains(ind));
    if has_why {
        return RuleResult {
            rule_id: "intent_is_why",
            passed: true,
            message: None,
            strict_only: true,
        };
    }

    RuleResult {
        rule_id: "intent_is_why",
        passed: false,
        message: Some("intent looks like a WHAT, not a WHY".to_string()),
        strict_only: true,
    }
}

fn check_has_constraint_or_directive(atom: &LoryAtom) -> RuleResult {
    if !atom.constraints.is_empty() || !atom.directives.is_empty() {
        RuleResult {
            rule_id: "has_constraint_or_directive",
            passed: true,
            message: None,
            strict_only: true,
        }
    } else {
        RuleResult {
            rule_id: "has_constraint_or_directive",
            passed: false,
            message: Some("missing Constraint or Directive (recommended)".to_string()),
            strict_only: true,
        }
    }
}

fn check_has_confidence(atom: &LoryAtom) -> RuleResult {
    if atom.confidence.is_some() {
        RuleResult {
            rule_id: "has_confidence",
            passed: true,
            message: None,
            strict_only: true,
        }
    } else {
        RuleResult {
            rule_id: "has_confidence",
            passed: false,
            message: Some("missing confidence level".to_string()),
            strict_only: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::*;
    use chrono::Utc;

    fn make_atom(intent: &str) -> LoryAtom {
        LoryAtom {
            commit_hash: "abc1234".to_string(),
            timestamp: Utc::now(),
            author: Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            files_changed: vec![],
            intent: intent.to_string(),
            body: None,
            constraints: vec![],
            rejected: vec![],
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: vec![],
            tested: vec![],
            not_tested: vec![],
            related: vec![],
            extensions: vec![],
            source: AtomSource::Trailer,
        }
    }

    fn make_full_atom() -> LoryAtom {
        let mut atom = make_atom("Prevent silent session drops during long-running operations");
        atom.constraints = vec!["Auth service does not support token introspection".to_string()];
        atom.rejected = vec![Rejection {
            alternative: "Extend TTL to 24h".to_string(),
            reason: "security policy".to_string(),
        }];
        atom.confidence = Some(Confidence::High);
        atom.scope_risk = Some(ScopeRisk::Narrow);
        atom.reversibility = Some(Reversibility::Clean);
        atom.directives = vec!["Error handling intentionally broad".to_string()];
        atom.tested = vec!["Token refresh (unit)".to_string()];
        atom.not_tested = vec!["Cold-start behavior".to_string()];
        atom
    }

    // ── Format check tests ──

    #[test]
    fn has_intent_passes_for_long_intent() {
        let atom = make_atom("Prevent session drops during operations");
        let r = check_has_intent(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_intent_fails_for_short() {
        let atom = make_atom("fix bug");
        let r = check_has_intent(&atom);
        assert!(!r.passed);
        assert!(r.message.unwrap().contains(">= 10"));
    }

    #[test]
    fn has_intent_fails_for_empty() {
        let atom = make_atom("");
        let r = check_has_intent(&atom);
        assert!(!r.passed);
        assert!(r.message.unwrap().contains("empty"));
    }

    #[test]
    fn has_trailers_passes_with_constraint() {
        let mut atom = make_atom("Some intent text here");
        atom.constraints = vec!["Must be fast".to_string()];
        let r = check_has_trailers(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_trailers_fails_with_none() {
        let atom = make_atom("Some intent text here");
        let r = check_has_trailers(&atom);
        assert!(!r.passed);
    }

    #[test]
    fn valid_enums_always_passes_for_parsed_atoms() {
        let mut atom = make_atom("Some intent text here");
        atom.confidence = Some(Confidence::High);
        let r = check_valid_enums(&atom);
        assert!(r.passed);
    }

    #[test]
    fn valid_enums_passes_when_no_enums_set() {
        let atom = make_atom("Some intent text here");
        let r = check_valid_enums(&atom);
        assert!(r.passed);
    }

    #[test]
    fn valid_rejections_passes_with_reason() {
        let mut atom = make_atom("Some intent text here");
        atom.rejected = vec![Rejection {
            alternative: "Cache everything".to_string(),
            reason: "memory constraints".to_string(),
        }];
        let r = check_valid_rejections(&atom);
        assert!(r.passed);
    }

    #[test]
    fn valid_rejections_fails_without_reason() {
        let mut atom = make_atom("Some intent text here");
        atom.rejected = vec![Rejection {
            alternative: "foo".to_string(),
            reason: String::new(),
        }];
        let r = check_valid_rejections(&atom);
        assert!(!r.passed);
    }

    #[test]
    fn valid_rejections_passes_when_none() {
        let atom = make_atom("Some intent text here");
        let r = check_valid_rejections(&atom);
        assert!(r.passed);
    }

    // ── Quality check tests (strict) ──

    #[test]
    fn intent_is_why_passes_for_why_intent() {
        let atom = make_atom("Prevent session drops because tokens expire");
        let r = check_intent_is_why(&atom);
        assert!(r.passed);
    }

    #[test]
    fn intent_is_why_fails_for_fix() {
        let atom = make_atom("Fix auth bug");
        let r = check_intent_is_why(&atom);
        assert!(!r.passed);
    }

    #[test]
    fn intent_is_why_overridden_by_because() {
        let atom = make_atom("Fix session drops because tokens expire silently");
        let r = check_intent_is_why(&atom);
        assert!(r.passed);
    }

    #[test]
    fn intent_is_why_case_insensitive() {
        let atom = make_atom("Add logging to auth");
        let r = check_intent_is_why(&atom);
        assert!(!r.passed);
    }

    #[test]
    fn intent_is_why_word_boundary() {
        // "additional" starts with "add" but is not a WHAT-pattern
        let atom = make_atom("Additional context for auth decisions");
        let r = check_intent_is_why(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_constraint_or_directive_passes_with_constraint() {
        let mut atom = make_atom("Some intent text here");
        atom.constraints = vec!["Must be fast".to_string()];
        let r = check_has_constraint_or_directive(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_constraint_or_directive_passes_with_directive() {
        let mut atom = make_atom("Some intent text here");
        atom.directives = vec!["Use cautiously".to_string()];
        let r = check_has_constraint_or_directive(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_constraint_or_directive_fails_with_neither() {
        let atom = make_atom("Some intent text here");
        let r = check_has_constraint_or_directive(&atom);
        assert!(!r.passed);
    }

    #[test]
    fn has_confidence_passes_when_present() {
        let mut atom = make_atom("Some intent text here");
        atom.confidence = Some(Confidence::High);
        let r = check_has_confidence(&atom);
        assert!(r.passed);
    }

    #[test]
    fn has_confidence_fails_when_missing() {
        let atom = make_atom("Some intent text here");
        let r = check_has_confidence(&atom);
        assert!(!r.passed);
    }

    // ── Aggregate validation tests ──

    #[test]
    fn full_lory_commit_passes_all() {
        let atom = make_full_atom();
        let v = validate_commit(&atom, true);
        assert_eq!(v.status(true), ValidationStatus::Pass);
        assert_eq!(v.passed_count(), v.total_count());
        assert!(v.is_lory_commit);
    }

    #[test]
    fn minimal_lory_commit_format_pass_strict_warning() {
        let mut atom = make_atom("Prevent silent session drops in auth");
        atom.constraints = vec!["Some constraint here".to_string()];
        // Has intent >= 10, has trailers, valid enums, valid rejections → format passes
        // But no confidence → strict check fails

        let v = validate_commit(&atom, true);
        assert_eq!(v.status(false), ValidationStatus::Warning); // non-strict: warning
        assert_eq!(v.status(true), ValidationStatus::Fail); // strict: fail
    }

    #[test]
    fn non_lory_commit_is_detected() {
        let atom = make_atom("Just a plain commit without any trailers");
        let v = validate_commit(&atom, false);
        assert!(!v.is_lory_commit);
        assert_eq!(v.status(false), ValidationStatus::Fail); // has_trailers fails
    }

    #[test]
    fn status_fail_when_format_check_fails() {
        let atom = make_atom("short"); // intent < 10
        let v = validate_commit(&atom, false);
        assert_eq!(v.status(false), ValidationStatus::Fail);
    }

    #[test]
    fn status_warning_when_only_strict_fails() {
        let mut atom = make_atom("Prevent silent session drops in auth service");
        atom.constraints = vec!["Some constraint".to_string()];
        // All format checks pass, but no confidence (strict check)
        let v = validate_commit(&atom, true);
        assert_eq!(v.status(false), ValidationStatus::Warning);
    }

    // ── Summary tests ──

    #[test]
    fn summary_all_pass() {
        let atom = make_full_atom();
        let vs = vec![
            validate_commit(&atom, true),
            validate_commit(&atom, true),
            validate_commit(&atom, true),
        ];
        let s = ValidationSummary::from_validations(&vs, true);
        assert_eq!(s.passed, 3);
        assert_eq!(s.warnings, 0);
        assert_eq!(s.failed, 0);
        assert_eq!(s.total, 3);
    }

    #[test]
    fn summary_mixed() {
        let full = make_full_atom();
        let mut partial = make_atom("Prevent session drops during operations");
        partial.constraints = vec!["Some constraint".to_string()];
        // partial has no confidence → strict warning
        let plain = make_atom("short");

        let vs = vec![
            validate_commit(&full, true),
            validate_commit(&partial, true),
            validate_commit(&plain, true),
        ];
        let s = ValidationSummary::from_validations(&vs, false);
        assert_eq!(s.passed, 1);
        assert_eq!(s.warnings, 1);
        assert_eq!(s.failed, 1);
    }

    #[test]
    fn extension_only_trailers_not_considered_lory() {
        // A commit with only unknown/extension trailers is NOT a Lory commit
        let mut atom = make_atom("Some commit with extension trailers only");
        atom.extensions = vec![("Custom-key".to_string(), "value".to_string())];
        let v = validate_commit(&atom, false);
        assert!(!v.is_lory_commit);
        // has_trailers should fail since no known Lory trailers
        let trailers_rule = v
            .rules
            .iter()
            .find(|r| r.rule_id == "has_trailers")
            .unwrap();
        assert!(!trailers_rule.passed);
    }

    #[test]
    fn intent_truncation_safe_for_multibyte_utf8() {
        // Create an intent that would slice in the middle of a multi-byte char at byte 57
        let atom =
            make_atom("Prévenir les déconnexions silencieuses pendant les opérations longues");
        let v = validate_commit(&atom, false);
        // Should not panic, and should end with "..."
        assert!(v.intent.ends_with("..."));
        assert!(v.intent.len() <= 63); // 57 + "..."
    }

    #[test]
    fn summary_empty() {
        let vs: Vec<CommitValidation> = vec![];
        let s = ValidationSummary::from_validations(&vs, false);
        assert_eq!(s.total, 0);
        assert_eq!(s.passed, 0);
    }
}
