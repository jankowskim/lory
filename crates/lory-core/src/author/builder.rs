//! Commit message builder — constructs structured commit messages with Lory trailers.
//!
//! Accepts intent, constraints, alternatives, and directives, then formats
//! them into a valid Lory-enriched commit message.
//! See spec Section 4 (Layer A: Git Trailer Protocol).

use crate::atom::{
    Confidence, Rejection, Relationship, RelationshipKind, Reversibility, ScopeRisk,
};
use crate::init::BUILTIN_TRAILER_KEYS;
use crate::trailer::{Trailer, format_trailers};

use super::sanitize_line;

/// Strip trailing lines from a body that match known Lory trailer keys.
///
/// This prevents trailer injection: if a body ends with blank lines followed
/// by lines whose key is one of the known Lory trailer keys, those lines are
/// removed so they cannot be parsed as real trailers. Lines with unknown keys
/// (e.g. "See:", "Note:", "Ref:") are left in place.
///
/// Blank lines *between* trailer groups are skipped so the stripper matches
/// `parse_trailers`' tolerant behavior — otherwise an attacker could split
/// their injected trailers with a blank line and only the final group would
/// be removed, letting every earlier group survive into the commit message
/// where the real parser would still pick them up.
///
/// Returns `(stripped_body, was_stripped)` where `was_stripped` is `true` if
/// any lines were removed.
fn strip_trailing_trailers(body: &str) -> (String, bool) {
    let lines: Vec<&str> = body.lines().collect();
    let original_len = lines.len();
    let mut end = original_len;
    // Walk backwards, skip trailing blank lines
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let end_before_strip = end;
    // Walk backwards past any lines whose key is a known Lory trailer,
    // tolerating blank lines between trailer groups. We only commit to a
    // blank-line skip if we then find another known-trailer line past it —
    // otherwise we leave the blank line untouched and stop there.
    loop {
        if end == 0 {
            break;
        }
        let line = lines[end - 1];
        if is_known_trailer_line(line) {
            end -= 1;
            continue;
        }
        if line.trim().is_empty() {
            // Look back past any run of blank lines for another trailer.
            let mut probe = end - 1;
            while probe > 0 && lines[probe - 1].trim().is_empty() {
                probe -= 1;
            }
            if probe > 0 && is_known_trailer_line(lines[probe - 1]) {
                end = probe; // skip the blank run; outer loop consumes the trailer
                continue;
            }
        }
        break;
    }
    let was_stripped = end < end_before_strip;
    // Trim trailing blank lines after removing trailers
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    (lines[..end].join("\n"), was_stripped)
}

/// True if `line` starts with one of the built-in Lory trailer keys.
///
/// Used by `strip_trailing_trailers` to recognise (and remove) body lines
/// that could otherwise be re-parsed as trailers. The key list comes from
/// [`BUILTIN_TRAILER_KEYS`] — single source of truth shared with init.rs
/// so a new reserved trailer is added in exactly one place (lory-ma1t).
fn is_known_trailer_line(line: &str) -> bool {
    let Some(colon) = line.find(": ") else {
        return false;
    };
    let key = &line[..colon];
    BUILTIN_TRAILER_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(key))
}

/// Builder for constructing Lory-enriched commit messages.
///
/// Provides a fluent API for setting each field of a commit message
/// with proper Lory trailer formatting. See spec Section 4.2.
#[derive(Debug, Default)]
#[must_use]
pub struct CommitBuilder {
    intent: Option<String>,
    body: Option<String>,
    constraints: Vec<String>,
    rejected: Vec<Rejection>,
    confidence: Option<Confidence>,
    scope_risk: Option<ScopeRisk>,
    reversibility: Option<Reversibility>,
    directives: Vec<String>,
    tested: Vec<String>,
    not_tested: Vec<String>,
    related: Vec<Relationship>,
}

impl CommitBuilder {
    /// Create a new empty commit builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the intent (subject line — WHY this change was made).
    pub fn intent(mut self, intent: impl Into<String>) -> Self {
        self.intent = Some(intent.into());
        self
    }

    /// Set the optional body text.
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Add a constraint trailer.
    ///
    /// The value is sanitized the same way [`Self::related`] sanitizes
    /// commit hashes: newlines, carriage returns, and NUL bytes are stripped
    /// so that `format_trailers` cannot emit a `Key: value` line that splits
    /// across multiple lines. A non-sanitized `\n` inside any trailer value
    /// terminates the trailer block during parsing and silently drops every
    /// trailer above it.
    pub fn constraint(mut self, constraint: impl Into<String>) -> Self {
        self.constraints.push(sanitize_line(constraint));
        self
    }

    /// Add a rejected alternative with reason.
    pub fn rejected(mut self, alternative: impl Into<String>, reason: impl Into<String>) -> Self {
        self.rejected.push(Rejection {
            alternative: sanitize_line(alternative),
            reason: sanitize_line(reason),
        });
        self
    }

    /// Set the confidence level.
    pub fn confidence(mut self, confidence: Confidence) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// Set the scope risk level.
    pub fn scope_risk(mut self, scope_risk: ScopeRisk) -> Self {
        self.scope_risk = Some(scope_risk);
        self
    }

    /// Set the reversibility level.
    pub fn reversibility(mut self, reversibility: Reversibility) -> Self {
        self.reversibility = Some(reversibility);
        self
    }

    /// Add a directive trailer.
    pub fn directive(mut self, directive: impl Into<String>) -> Self {
        self.directives.push(sanitize_line(directive));
        self
    }

    /// Add a tested record.
    pub fn tested(mut self, tested: impl Into<String>) -> Self {
        self.tested.push(sanitize_line(tested));
        self
    }

    /// Add a not-tested record.
    pub fn not_tested(mut self, not_tested: impl Into<String>) -> Self {
        self.not_tested.push(sanitize_line(not_tested));
        self
    }

    /// Add a typed relationship to another commit.
    ///
    /// The commit hash is sanitized to prevent trailer injection: newlines,
    /// carriage returns, and NUL bytes are stripped.
    pub fn related(mut self, commit_hash: impl Into<String>, kind: RelationshipKind) -> Self {
        self.related.push(Relationship {
            commit_hash: sanitize_line(commit_hash),
            kind,
        });
        self
    }

    /// Collect the trailer block as a `Vec<Trailer>`, in the canonical
    /// order that the Lory spec prescribes.
    ///
    /// Exposed as `pub` so backfill's note-content formatter can reuse
    /// the exact same emission logic as `build()` (lory-c3be). Previously
    /// `backfill::engine::format_note_content` hand-rolled the same
    /// `Constraint: …`, `Rejected: a | r`, `Confidence: …` ladder inline
    /// — divergent order, no sanitization, one more place that had to be
    /// updated whenever a trailer kind was added.
    ///
    /// The return type is `Vec<Trailer>` rather than a formatted `String`
    /// so callers (backfill) can mix in their own extension trailers
    /// (`Backfilled-by: …`) before running `format_trailers`.
    #[must_use]
    pub fn collect_trailers(&self) -> Vec<Trailer> {
        let mut trailers = Vec::new();

        // Helper: push a batch of simple key-value trailers.
        fn push_all(trailers: &mut Vec<Trailer>, key: &str, values: &[String]) {
            for v in values {
                trailers.push(Trailer {
                    key: key.to_string(),
                    value: v.clone(),
                });
            }
        }

        push_all(&mut trailers, "Constraint", &self.constraints);

        for r in &self.rejected {
            let value = if r.reason.is_empty() {
                r.alternative.clone()
            } else {
                format!("{} | {}", r.alternative, r.reason)
            };
            trailers.push(Trailer {
                key: "Rejected".to_string(),
                value,
            });
        }

        if let Some(c) = &self.confidence {
            trailers.push(Trailer {
                key: "Confidence".to_string(),
                value: c.to_string(),
            });
        }

        if let Some(s) = &self.scope_risk {
            trailers.push(Trailer {
                key: "Scope-risk".to_string(),
                value: s.to_string(),
            });
        }

        if let Some(r) = &self.reversibility {
            trailers.push(Trailer {
                key: "Reversibility".to_string(),
                value: r.to_string(),
            });
        }

        push_all(&mut trailers, "Directive", &self.directives);
        push_all(&mut trailers, "Tested", &self.tested);
        push_all(&mut trailers, "Not-tested", &self.not_tested);

        for r in &self.related {
            trailers.push(Trailer {
                key: r.kind.trailer_key().to_string(),
                value: r.commit_hash.clone(),
            });
        }

        trailers
    }

    /// Build the complete commit message string with trailers.
    ///
    /// # Errors
    ///
    /// Returns [`CommitBuilderError::MissingIntent`] if intent was not set.
    pub fn build(self) -> Result<String, CommitBuilderError> {
        let intent = self
            .intent
            .clone()
            .ok_or(CommitBuilderError::MissingIntent)?;

        let mut message = intent;

        if let Some(body) = &self.body {
            let (safe_body, was_stripped) = strip_trailing_trailers(body);
            if was_stripped {
                tracing::warn!(
                    "body text ending with Lory trailer-like lines was stripped to prevent injection"
                );
            }
            if !safe_body.is_empty() {
                message.push_str("\n\n");
                message.push_str(&safe_body);
            }
        }

        let trailers = self.collect_trailers();
        if !trailers.is_empty() {
            message.push_str("\n\n");
            message.push_str(format_trailers(&trailers).trim_end());
        }

        Ok(message)
    }
}

impl From<&crate::atom::LoryAtom> for CommitBuilder {
    /// Build a `CommitBuilder` pre-populated from an existing `LoryAtom`.
    ///
    /// Values are sanitized through the normal builder setters so the
    /// constructed builder produces byte-identical trailers to one built
    /// field-by-field. Used by backfill to reuse `collect_trailers` for
    /// note-content formatting (lory-c3be). `intent` and `body` are
    /// copied verbatim (they are not part of the note content) so
    /// `.build()` on the result round-trips the full message.
    ///
    /// `extensions` are NOT copied — the builder vocabulary is
    /// intentionally limited to the built-in trailer keys. Callers that
    /// need extension trailers (e.g. backfill's `Backfilled-by:`) should
    /// append them to the `collect_trailers` result before formatting.
    fn from(atom: &crate::atom::LoryAtom) -> Self {
        let mut b = Self::new().intent(atom.intent.clone());
        if let Some(body) = &atom.body {
            b = b.body(body.clone());
        }
        for c in &atom.constraints {
            b = b.constraint(c.clone());
        }
        for r in &atom.rejected {
            b = b.rejected(r.alternative.clone(), r.reason.clone());
        }
        if let Some(c) = atom.confidence {
            b = b.confidence(c);
        }
        if let Some(s) = atom.scope_risk {
            b = b.scope_risk(s);
        }
        if let Some(r) = atom.reversibility {
            b = b.reversibility(r);
        }
        for d in &atom.directives {
            b = b.directive(d.clone());
        }
        for t in &atom.tested {
            b = b.tested(t.clone());
        }
        for n in &atom.not_tested {
            b = b.not_tested(n.clone());
        }
        for r in &atom.related {
            b = b.related(r.commit_hash.clone(), r.kind);
        }
        b
    }
}

/// Errors from the commit builder.
#[derive(Debug, thiserror::Error)]
pub enum CommitBuilderError {
    #[error("intent (subject line) is required")]
    MissingIntent,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{Confidence, Reversibility, ScopeRisk};

    #[test]
    fn build_minimal_commit() {
        let msg = CommitBuilder::new()
            .intent("Fix auth token refresh")
            .build()
            .unwrap();
        assert_eq!(msg, "Fix auth token refresh");
    }

    #[test]
    fn build_requires_intent() {
        let result = CommitBuilder::new().build();
        assert!(result.is_err());
    }

    #[test]
    fn build_with_body() {
        let msg = CommitBuilder::new()
            .intent("Fix bug")
            .body("Detailed explanation.")
            .build()
            .unwrap();
        assert!(msg.contains("Fix bug\n\nDetailed explanation."));
    }

    #[test]
    fn build_with_constraints() {
        let msg = CommitBuilder::new()
            .intent("Fix bug")
            .constraint("Must not break API")
            .constraint("Must be backwards compatible")
            .build()
            .unwrap();
        assert!(msg.contains("Constraint: Must not break API"));
        assert!(msg.contains("Constraint: Must be backwards compatible"));
    }

    #[test]
    fn build_with_rejected() {
        let msg = CommitBuilder::new()
            .intent("Fix bug")
            .rejected("Cache everything", "memory constraints")
            .build()
            .unwrap();
        assert!(msg.contains("Rejected: Cache everything | memory constraints"));
    }

    #[test]
    fn build_with_rejected_no_reason() {
        let msg = CommitBuilder::new()
            .intent("Fix bug")
            .rejected("Alternative approach", "")
            .build()
            .unwrap();
        assert!(msg.contains("Rejected: Alternative approach"));
        assert!(!msg.contains(" | "));
    }

    #[test]
    fn build_with_all_fields() {
        let msg = CommitBuilder::new()
            .intent("Prevent silent session drops")
            .body("The auth service returns inconsistent status codes.")
            .constraint("Auth service does not support token introspection")
            .rejected("Extend token TTL to 24h", "security policy violation")
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(Reversibility::Clean)
            .directive("Error handling intentionally broad")
            .tested("Single expired token refresh (unit)")
            .not_tested("Auth service cold-start > 500ms behavior")
            .related("b2c3d4e", RelationshipKind::RelatesTo)
            .build()
            .unwrap();

        assert!(msg.starts_with("Prevent silent session drops"));
        assert!(msg.contains("inconsistent status codes"));
        assert!(msg.contains("Constraint: Auth service does not support token introspection"));
        assert!(msg.contains("Rejected: Extend token TTL to 24h | security policy violation"));
        assert!(msg.contains("Confidence: high"));
        assert!(msg.contains("Scope-risk: narrow"));
        assert!(msg.contains("Reversibility: clean"));
        assert!(msg.contains("Directive: Error handling intentionally broad"));
        assert!(msg.contains("Tested: Single expired token refresh (unit)"));
        assert!(msg.contains("Not-tested: Auth service cold-start > 500ms behavior"));
        assert!(msg.contains("Related: b2c3d4e"));
    }

    #[test]
    fn build_roundtrip_with_parse() {
        let msg = CommitBuilder::new()
            .intent("Fix performance issue")
            .body("Some body text.")
            .constraint("Must be fast")
            .rejected("Cache everything", "memory constraints")
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .build()
            .unwrap();

        let atom = crate::trailer::message_to_atom(
            &msg,
            "abc123",
            crate::time::now(),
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
        assert_eq!(atom.confidence, Some(Confidence::High));
        assert_eq!(atom.scope_risk, Some(ScopeRisk::Narrow));
    }

    #[test]
    fn builder_fluent_api_sets_fields() {
        let builder = CommitBuilder::new()
            .intent("test")
            .body("body")
            .constraint("c1")
            .directive("d1")
            .tested("t1")
            .not_tested("nt1")
            .related("abc1234", RelationshipKind::RelatesTo);

        // Verify the builder has the fields set (by building and checking output)
        let msg = builder.build().unwrap();
        assert!(msg.contains("Constraint: c1"));
        assert!(msg.contains("Directive: d1"));
        assert!(msg.contains("Tested: t1"));
        assert!(msg.contains("Not-tested: nt1"));
        assert!(msg.contains("Related: abc1234"));
    }

    #[test]
    fn default_builder_is_empty() {
        let builder = CommitBuilder::default();
        assert!(builder.build().is_err());
    }

    #[test]
    fn build_strips_trailer_injection_from_body() {
        // Body ending with trailer-like lines should have them stripped
        let msg = CommitBuilder::new()
            .intent("Test injection")
            .body("Real body text\n\nConstraint: Evil\nConfidence: low")
            .confidence(Confidence::High)
            .build()
            .unwrap();

        // Parse back and verify injected trailers are not present
        let atom = crate::trailer::message_to_atom(
            &msg,
            "abc123",
            crate::time::now(),
            crate::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            vec![],
            crate::atom::AtomSource::Trailer,
        );

        assert_eq!(atom.confidence, Some(Confidence::High));
        assert!(
            atom.constraints.is_empty(),
            "injected constraint must not appear"
        );
        assert!(msg.contains("Real body text"));
    }

    #[test]
    fn build_body_without_trailers_preserved() {
        let msg = CommitBuilder::new()
            .intent("Normal commit")
            .body("Just a normal body with no trailer-like endings.")
            .build()
            .unwrap();
        assert!(msg.contains("Just a normal body with no trailer-like endings."));
    }

    #[test]
    fn strip_trailing_trailers_unit() {
        // Direct unit test of the helper
        assert_eq!(
            strip_trailing_trailers("body text\n\nConstraint: Evil"),
            ("body text".to_string(), true)
        );
        assert_eq!(
            strip_trailing_trailers("body text"),
            ("body text".to_string(), false)
        );
        assert_eq!(
            strip_trailing_trailers("line1\nline2\n\nConstraint: val\nConfidence: high"),
            ("line1\nline2".to_string(), true)
        );
        // Non-trailer lines should be kept
        assert_eq!(
            strip_trailing_trailers("line1\n123: not a trailer"),
            ("line1\n123: not a trailer".to_string(), false)
        );
    }

    #[test]
    fn strip_trailing_trailers_preserves_url_body() {
        // "See: https://example.com" is NOT a known Lory trailer key,
        // so it must not be stripped.
        assert_eq!(
            strip_trailing_trailers("Check this out\n\nSee: https://example.com"),
            (
                "Check this out\n\nSee: https://example.com".to_string(),
                false
            )
        );
    }

    #[test]
    fn strip_trailing_trailers_strips_known_key() {
        // "Constraint: Evil" IS a known Lory trailer key and should be stripped.
        let (body, was_stripped) = strip_trailing_trailers("Real body\n\nConstraint: Evil");
        assert_eq!(body, "Real body");
        assert!(was_stripped);
    }

    #[test]
    fn strip_trailing_trailers_preserves_unknown_key_only_body() {
        // A body that is entirely trailer-like lines from unknown keys
        // should NOT be stripped.
        let (body, was_stripped) =
            strip_trailing_trailers("Note: remember this\nRef: some-ref\nSee: link");
        assert_eq!(body, "Note: remember this\nRef: some-ref\nSee: link");
        assert!(!was_stripped);
    }

    #[test]
    fn build_strips_blank_line_separated_injected_trailers() {
        // Regression for AUD-BUGS-VHJhaWxl: strip_trailing_trailers used to
        // stop at the first blank line walking backwards, so a body ending
        // with "Constraint: Evil\n\nConfidence: low" had only "Confidence:
        // low" stripped; "Constraint: Evil" survived and was parsed as a
        // real trailer by parse_trailers (which DOES tolerate blank lines
        // between trailer groups).
        let msg = CommitBuilder::new()
            .intent("Test blank-line injection")
            .body("Real body text\n\nConstraint: Evil\n\nConfidence: low")
            .confidence(Confidence::High)
            .build()
            .unwrap();

        let atom = crate::trailer::message_to_atom(
            &msg,
            "abc123",
            crate::time::now(),
            crate::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            vec![],
            crate::atom::AtomSource::Trailer,
        );

        assert_eq!(atom.confidence, Some(Confidence::High));
        assert!(
            atom.constraints.is_empty(),
            "blank-line-separated injected constraint must not appear, got: {:?}",
            atom.constraints
        );
        assert!(msg.contains("Real body text"));
    }

    #[test]
    fn trailer_value_newlines_are_sanitized_across_all_fields() {
        // Every trailer-accepting field should neutralise \n/\r/\0 so a
        // malicious or accidental value cannot inject fake trailer lines
        // or silently drop the trailer block during parsing. After
        // lory-mjtd unified the sanitizer on replace-with-space semantics,
        // newlines inside values become spaces rather than being stripped —
        // the injection-safety invariant is the same (no standalone
        // "Fake:" line appears) but the concatenated content now has a
        // space where the newline was. Carriage returns and NULs are still
        // stripped entirely since there's no readable substitute.
        let message = CommitBuilder::new()
            .intent("subject")
            .constraint("C1\nFake: injection")
            .rejected("alt\nFake: injection", "reason\rmore")
            .directive("D1\nFake: injection")
            .tested("T1\nFake: injection")
            .not_tested("NT1\nFake: injection")
            .build()
            .expect("build succeeds");

        // No line in the message should start with "Fake:" — the injection
        // attempt must not surface as a standalone trailer line.
        assert!(
            !message.lines().any(|l| l.starts_with("Fake:")),
            "sanitized trailer values must not reintroduce injected trailer lines:\n{message}"
        );

        // The original content (with newlines replaced by spaces) should
        // still be present on its correct trailer line.
        assert!(message.contains("Constraint: C1 Fake: injection"));
        assert!(message.contains("Directive: D1 Fake: injection"));
        assert!(message.contains("Tested: T1 Fake: injection"));
        assert!(message.contains("Not-tested: NT1 Fake: injection"));
        assert!(message.contains("Rejected: alt Fake: injection | reasonmore"));

        // Round-trip through parse_trailers: every emitted trailer must be
        // recovered — the injection-bypass bug dropped all trailers above the
        // first newlined value.
        let parsed = crate::trailer::parse_trailers(&message);
        assert_eq!(parsed.len(), 5, "expected 5 trailers, got {parsed:?}");
    }
}
