//! Trailer parsing and formatting — Layer A of the Lory protocol.
//!
//! Handles parsing git commit trailers (e.g., `Constraint:`, `Rejected:`)
//! and formatting them for new commits.
//! See spec Section 4 (Layer A: Git Trailer Protocol).
//!
//! # Commit Message Structure
//!
//! A Lory-formatted commit message has three parts:
//!
//! ```text
//! <intent line — WHY this change was made>
//!
//! <optional body — narrative context, background>
//!
//! Constraint: <constraint text>
//! Rejected: <alternative> | <reason>
//! Confidence: <level>
//! ```
//!
//! # Parsing Rules (spec Section 4.3)
//!
//! 1. **Trailer block location**: Trailers are key-value pairs at the end of a
//!    commit message, separated from the body by a blank line. The trailer block
//!    is the contiguous run of trailer-formatted lines at the end of the message.
//!
//! 2. **Trailer line pattern**: A line is a trailer if it matches the regex
//!    `^([A-Za-z-]+): (.+)$` — a key of letters/hyphens, a colon, a space,
//!    then a value extending to end-of-line.
//!
//! 3. **Duplicate keys**: Multiple trailers with the same key are collected into
//!    a list (e.g., multiple `Constraint:` lines become `Vec<String>`).
//!
//! 4. **Unknown keys**: Trailer keys not in the Lory vocabulary are stored in
//!    the `extensions` field as `(key, value)` pairs and preserved on round-trip.
//!
//! 5. **Git compatibility**: The format is compatible with `git interpret-trailers`
//!    and `git log --trailer=`.
//!
//! 6. **Git notes**: Notes from `refs/notes/lory` are parsed with the same
//!    trailer format — the note body is treated as if appended to the commit
//!    message.
//!
//! # Known Trailer Keys (spec Section 4.1)
//!
//! | Key             | Value format                      | Maps to              |
//! |-----------------|-----------------------------------|----------------------|
//! | `Constraint`    | Free text                         | `constraints`        |
//! | `Rejected`      | `<alt> \| <reason>`               | `rejected`           |
//! | `Confidence`    | `low` / `medium` / `high`         | `confidence`         |
//! | `Scope-risk`    | `narrow` / `moderate` / `wide`    | `scope_risk`         |
//! | `Reversibility` | `clean` / `migration-needed` / …  | `reversibility`      |
//! | `Directive`     | Free text                         | `directives`         |
//! | `Tested`        | Free text                         | `tested`             |
//! | `Not-tested`    | Free text                         | `not_tested`         |
//! | `Related`       | Commit hash (short or full)       | `related` (RelatesTo)  |
//! | `Supersedes`    | Commit hash (short or full)       | `related` (Supersedes) |
//! | `Duplicates`    | Commit hash (short or full)       | `related` (Duplicates) |
//! | `Contradicts`   | Commit hash (short or full)       | `related` (Contradicts)|

use std::str::FromStr;

use tracing::warn;

use crate::atom::{
    AtomSource, Author, Confidence, LoryAtom, Rejection, Relationship, RelationshipKind,
    Reversibility, ScopeRisk,
};

/// Map a trailer key to a `RelationshipKind`, if it is a known relationship key.
///
/// Expects a lowercase key (callers normalize before calling).
/// True if `s` looks like a hex commit hash (7..=64 ASCII hex chars).
///
/// Tolerant of short-prefix hashes (7 chars is git's default abbreviation)
/// and extends to 64 chars to cover future SHA-256 repos. Relationship
/// trailers that fail this check are dropped with a warning instead of
/// flowing into the atom's `related` list where they would confuse the
/// query engine (lory-kraw).
fn is_hex_hash_prefix(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn match_relationship_key(key: &str) -> Option<RelationshipKind> {
    match key {
        "related" => Some(RelationshipKind::RelatesTo),
        "supersedes" => Some(RelationshipKind::Supersedes),
        "duplicates" => Some(RelationshipKind::Duplicates),
        "contradicts" => Some(RelationshipKind::Contradicts),
        _ => None,
    }
}

/// A single parsed trailer key-value pair.
///
/// Trailers match the pattern `^([A-Za-z-]+): (.+)$`.
/// See spec Section 4.3 for parsing rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trailer {
    /// The trailer key (e.g., `"Constraint"`, `"Rejected"`, `"Scope-risk"`).
    /// Stored with original casing.
    pub key: String,
    /// The trailer value (everything after `": "`).
    pub value: String,
}

/// Check if a line matches the trailer pattern `^([A-Za-z-]+): (.+)$`.
///
/// Embedded NUL bytes in the value are stripped rather than preserved.
/// `format_trailers` already strips them on the write side (see
/// `author::sanitize_line`), but a parser that doesn't match the writer's
/// discipline allows display inconsistencies between tools that consume
/// raw note bytes (git notes show, git log) and those that go through
/// the index. Symmetric stripping closes that gap (lory-oow9).
fn parse_trailer_line(line: &str) -> Option<Trailer> {
    let colon_pos = line.find(": ")?;
    let key = &line[..colon_pos];

    // Key must be non-empty, contain only ASCII letters and hyphens,
    // and must contain at least one letter (reject all-hyphen keys like "---")
    if key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
        || !key.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return None;
    }

    let raw_value = &line[colon_pos + 2..];
    if raw_value.is_empty() {
        return None;
    }
    // Strip NUL bytes if any are present. Fast path: only allocate when
    // we actually find one (the common case is NUL-free).
    let value = if raw_value.contains('\0') {
        raw_value.replace('\0', "")
    } else {
        raw_value.to_string()
    };
    if value.is_empty() {
        return None;
    }

    Some(Trailer {
        key: key.to_string(),
        value,
    })
}

/// Parse trailer lines from the trailer block of a commit message.
///
/// The trailer block is the contiguous run of trailer-formatted lines at the
/// end of the message, separated from the body by at least one blank line.
///
/// # Parsing algorithm
///
/// 1. Split the message into lines.
/// 2. Skip any trailing blank/empty lines.
/// 3. Walk backwards from the last non-blank line, collecting lines that match
///    the trailer pattern `^([A-Za-z-]+): (.+)$`.
/// 4. Stop at the first non-trailer line (blank line or body text).
/// 5. Return the collected trailers in their original (forward) order.
///
/// # Returns
///
/// A `Vec<Trailer>` in the order they appear in the message. Returns an empty
/// vec if no trailers are found.
///
/// See spec Section 4.3 for the full parsing rules.
#[must_use]
pub fn parse_trailers(message: &str) -> Vec<Trailer> {
    let lines: Vec<&str> = message.lines().collect();

    // Skip trailing blank lines so they don't halt the backwards scan immediately
    let scan_end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);

    // Walk backwards collecting trailer lines.
    //
    // Blank lines between trailer groups are tolerated so that
    // `Co-Authored-By` or `Signed-off-by` trailers separated from Lory
    // trailers by a blank line don't break the scan.  We stop only when
    // we hit a non-blank, non-trailer line (body text).
    let mut trailers = Vec::new();
    for line in lines[..scan_end].iter().rev() {
        if let Some(trailer) = parse_trailer_line(line) {
            trailers.push(trailer);
        } else if line.trim().is_empty() {
            // Skip blank lines between trailer groups
            continue;
        } else {
            // Non-trailer, non-blank line — end of trailer block
            break;
        }
    }

    // Reverse to restore original order
    trailers.reverse();
    trailers
}

/// Format a set of trailers into a string suitable for appending to a commit
/// message.
///
/// Each trailer is formatted as `{key}: {value}\n`. The result does NOT include
/// the blank line separator — the caller must prepend that when assembling the
/// full commit message.
#[must_use]
pub fn format_trailers(trailers: &[Trailer]) -> String {
    let mut out = String::new();
    for trailer in trailers {
        out.push_str(&trailer.key);
        out.push_str(": ");
        out.push_str(&trailer.value);
        out.push('\n');
    }
    out
}

/// Parse a `Rejected:` trailer value into a [`Rejection`].
///
/// # Format
///
/// ```text
/// <alternative> | <reason>
/// ```
///
/// Split on the **first** ` | ` (space-pipe-space). If no ` | ` is found,
/// the entire string becomes the alternative and the reason is empty.
///
/// # Examples
///
/// ```text
/// "Extend token TTL to 24h | security policy violation"
///   → Rejection { alternative: "Extend token TTL to 24h", reason: "security policy violation" }
///
/// "Just a bare alternative"
///   → Rejection { alternative: "Just a bare alternative", reason: "" }
/// ```
///
/// See spec Section 3.2.
#[must_use]
pub fn parse_rejection(value: &str) -> Rejection {
    if let Some(pos) = value.find(" | ") {
        Rejection {
            alternative: value[..pos].trim().to_string(),
            reason: value[pos + 3..].trim().to_string(),
        }
    } else {
        Rejection {
            alternative: value.trim().to_string(),
            reason: String::new(),
        }
    }
}

/// Parse a trailer value into an enum type, logging a warning on failure.
///
/// Works for `Confidence`, `ScopeRisk`, and `Reversibility` — any type whose
/// `FromStr` error is `ParseEnumError`.
#[must_use]
fn parse_trailer_enum<T: FromStr<Err = crate::atom::ParseEnumError>>(
    name: &str,
    value: &str,
) -> Option<T> {
    match T::from_str(value) {
        Ok(v) => Some(v),
        Err(e) => {
            warn!("ignoring invalid {name} trailer: {e}");
            None
        }
    }
}

/// Parse a `Confidence:` trailer value.
#[must_use]
pub fn parse_confidence(value: &str) -> Option<Confidence> {
    parse_trailer_enum("Confidence", value)
}

/// Parse a `Scope-risk:` trailer value.
#[must_use]
pub fn parse_scope_risk(value: &str) -> Option<ScopeRisk> {
    parse_trailer_enum("Scope-risk", value)
}

/// Parse a `Reversibility:` trailer value.
#[must_use]
pub fn parse_reversibility(value: &str) -> Option<Reversibility> {
    parse_trailer_enum("Reversibility", value)
}

/// Apply a list of parsed trailers to a LoryAtom, mapping known keys to fields
/// and unknown keys to extensions.
///
/// This is `pub(crate)` so the git parser can merge note trailers into an
/// existing atom (spec Section 4.3 rule 6).
pub(crate) fn apply_trailers(atom: &mut LoryAtom, trailers: &[Trailer]) {
    for trailer in trailers {
        match trailer.key.to_ascii_lowercase().as_str() {
            "constraint" => atom.constraints.push(trailer.value.clone()),
            "rejected" => atom.rejected.push(parse_rejection(&trailer.value)),
            "confidence" => atom.confidence = parse_confidence(&trailer.value),
            "scope-risk" => atom.scope_risk = parse_scope_risk(&trailer.value),
            "reversibility" => atom.reversibility = parse_reversibility(&trailer.value),
            "directive" => atom.directives.push(trailer.value.clone()),
            "tested" => atom.tested.push(trailer.value.clone()),
            "not-tested" => atom.not_tested.push(trailer.value.clone()),
            "backfilled-by" => {
                atom.extensions
                    .push((trailer.key.clone(), trailer.value.clone()));
            }
            key_lower => {
                if let Some(kind) = match_relationship_key(key_lower) {
                    // Validate the target is a hex-looking commit hash
                    // before accepting it — a hostile `Supersedes: main`
                    // trailer would otherwise flow into the relationship
                    // list and later confuse the query engine's prefix
                    // lookup. The query side has a defensive hash-prefix
                    // guard, but validating at parse time keeps the data
                    // model honest (lory-kraw).
                    if is_hex_hash_prefix(&trailer.value) {
                        atom.related.push(Relationship {
                            commit_hash: trailer.value.clone(),
                            kind,
                        });
                    } else {
                        tracing::warn!(
                            key = %trailer.key,
                            value = %trailer.value,
                            "relationship trailer value is not a hex commit hash; dropping"
                        );
                    }
                } else {
                    atom.extensions
                        .push((trailer.key.clone(), trailer.value.clone()));
                }
            }
        }
    }
}

/// Find where the trailer block begins by scanning backwards from the end.
///
/// Scans backwards past trailing blank lines, then continues backwards past
/// lines that are either valid trailers or blank (blank lines between trailer
/// groups are tolerated). Returns the line index where the body ends and the
/// trailer block begins.
///
/// If `trailers` is empty, returns `lines.len()` (no trailer block).
fn find_trailer_block_start(lines: &[&str], trailers: &[Trailer]) -> usize {
    if trailers.is_empty() {
        return lines.len();
    }

    let scan_end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);

    let mut idx = scan_end;
    for line in lines[..scan_end].iter().rev() {
        if parse_trailer_line(line).is_some() || line.trim().is_empty() {
            idx -= 1;
        } else {
            break;
        }
    }
    idx
}

/// Extract the body text from `lines[1..body_end]`, trimming leading and
/// trailing blank lines.
///
/// Returns `None` when there is no body content (e.g., the message is
/// subject-only or the body region contains only blank lines).
fn extract_body(lines: &[&str], body_end: usize) -> Option<String> {
    if body_end <= 1 {
        return None;
    }

    let body_lines = &lines[1..body_end];
    let start = body_lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(body_lines.len());
    let end = body_lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(0, |p| p + 1);

    if start < end {
        Some(body_lines[start..end].join("\n"))
    } else {
        None
    }
}

/// Convert a full commit message (with trailers) into a LoryAtom.
///
/// This is the main entry point for Layer A parsing. It:
///
/// 1. Extracts the **intent** (first line of the message).
/// 2. Extracts the **body** (lines between intent and trailer block, if any).
/// 3. Calls [`parse_trailers`] to extract the trailer block.
/// 4. Maps known trailer keys to their corresponding LoryAtom fields.
/// 5. Stores unknown trailer keys in `extensions`.
///
/// # Parameters
///
/// - `message`: The full commit message text (subject + body + trailers).
/// - `commit_hash`: The git commit hash (passed through, not parsed).
/// - `timestamp`: The commit timestamp (passed through, not parsed).
/// - `author`: The commit author (passed through, not parsed).
/// - `files_changed`: The files changed in the commit (passed through).
/// - `source`: Where this atom was sourced from (Trailer, GitNote, Backfilled).
///
/// See spec Section 4.2 for the commit message format.
#[must_use]
pub fn message_to_atom(
    message: &str,
    commit_hash: &str,
    timestamp: chrono::DateTime<chrono::Utc>,
    author: Author,
    files_changed: Vec<std::path::PathBuf>,
    source: AtomSource,
) -> LoryAtom {
    let lines: Vec<&str> = message.lines().collect();

    // Extract intent (first line)
    let intent = lines.first().map_or_else(String::new, ToString::to_string);

    // Parse trailers from the end
    let trailers = parse_trailers(message);

    // Determine where the body ends and the trailer block begins
    let body_end = find_trailer_block_start(&lines, &trailers);

    // Extract body text between intent and trailer block
    let body = extract_body(&lines, body_end);

    let mut atom = LoryAtom {
        commit_hash: commit_hash.to_string(),
        timestamp,
        author,
        files_changed,
        intent,
        body,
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
        source,
    };

    apply_trailers(&mut atom, &trailers);
    atom
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::Utc;

    use super::*;
    use crate::atom::{AtomSource, Author};

    // ── Helper data ─────────────────────────────────────────────────

    /// A complete Lory-formatted commit message with all trailer types.
    /// Matches the example from spec Section 7.3.
    const FULL_COMMIT_MSG: &str = "\
Prevent silent session drops during long-running operations

The auth service returns inconsistent status codes when tokens expire
mid-request. This adds proactive refresh before the expiry window.

Constraint: Auth service does not support token introspection
Constraint: Must not add latency to non-expired-token paths
Rejected: Extend token TTL to 24h | security policy violation
Rejected: Background refresh on timer | race condition with concurrent requests
Confidence: high
Scope-risk: narrow
Reversibility: clean
Directive: Error handling intentionally broad — verify upstream before narrowing
Tested: Single expired token refresh (unit)
Not-tested: Auth service cold-start > 500ms behavior
Related: b2c3d4e";

    /// A commit message with no trailers at all.
    const NO_TRAILERS_MSG: &str = "\
Fix typo in README

Updated the project description to fix a spelling error.";

    /// A commit message with only a subject line (no body, no trailers).
    const SUBJECT_ONLY_MSG: &str = "Bump version to 1.2.3";

    /// A commit message with some trailers but not all.
    const PARTIAL_TRAILERS_MSG: &str = "\
Refactor database connection pooling

Constraint: Must maintain backwards compatibility with v1 API
Confidence: medium";

    /// A commit message with unknown/custom trailer keys.
    const CUSTOM_TRAILERS_MSG: &str = "\
Add logging to payment service

Ticket: JIRA-1234
Reviewed-by: alice@example.com
Constraint: PCI compliance requires no card data in logs";

    /// A commit message with malformed lines mixed in with valid trailers.
    const MALFORMED_TRAILERS_MSG: &str = "\
Fix edge case in parser

This is not a trailer line
Constraint: Must handle UTF-8 input
Not a trailer either: because the key has spaces
Confidence: low
: missing key
Tested: Unit tests for edge cases";

    fn test_author() -> Author {
        Author {
            name: "Test Author".to_string(),
            email: "test@example.com".to_string(),
        }
    }

    fn test_timestamp() -> chrono::DateTime<Utc> {
        chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    // ── parse_trailers ──────────────────────────────────────────────

    #[test]
    fn parse_trailers_from_full_message() {
        let trailers = parse_trailers(FULL_COMMIT_MSG);
        assert_eq!(trailers.len(), 11);
        assert_eq!(trailers[0].key, "Constraint");
        assert_eq!(
            trailers[0].value,
            "Auth service does not support token introspection"
        );
        assert_eq!(trailers[10].key, "Related");
        assert_eq!(trailers[10].value, "b2c3d4e");
    }

    #[test]
    fn parse_trailers_returns_empty_for_no_trailers() {
        let trailers = parse_trailers(NO_TRAILERS_MSG);
        assert!(trailers.is_empty());
    }

    #[test]
    fn parse_trailers_returns_empty_for_subject_only() {
        let trailers = parse_trailers(SUBJECT_ONLY_MSG);
        assert!(trailers.is_empty());
    }

    #[test]
    fn parse_trailers_partial_message() {
        let trailers = parse_trailers(PARTIAL_TRAILERS_MSG);
        assert_eq!(trailers.len(), 2);
        assert_eq!(trailers[0].key, "Constraint");
        assert_eq!(trailers[1].key, "Confidence");
    }

    #[test]
    fn parse_trailers_preserves_order() {
        let trailers = parse_trailers(FULL_COMMIT_MSG);
        let keys: Vec<&str> = trailers.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "Constraint",
                "Constraint",
                "Rejected",
                "Rejected",
                "Confidence",
                "Scope-risk",
                "Reversibility",
                "Directive",
                "Tested",
                "Not-tested",
                "Related",
            ]
        );
    }

    #[test]
    fn parse_trailers_collects_duplicate_keys() {
        let trailers = parse_trailers(FULL_COMMIT_MSG);
        let constraints: Vec<_> = trailers.iter().filter(|t| t.key == "Constraint").collect();
        assert_eq!(constraints.len(), 2);
        assert_eq!(
            constraints[0].value,
            "Auth service does not support token introspection"
        );
        assert_eq!(
            constraints[1].value,
            "Must not add latency to non-expired-token paths"
        );
    }

    #[test]
    fn parse_trailers_handles_unknown_keys() {
        let trailers = parse_trailers(CUSTOM_TRAILERS_MSG);
        assert_eq!(trailers.len(), 3);
        assert_eq!(trailers[0].key, "Ticket");
        assert_eq!(trailers[0].value, "JIRA-1234");
        assert_eq!(trailers[1].key, "Reviewed-by");
    }

    #[test]
    fn parse_trailers_skips_malformed_lines() {
        // Walk backwards: "Tested: ..." is valid, ": missing key" breaks the block
        let trailers = parse_trailers(MALFORMED_TRAILERS_MSG);
        // Only "Tested: Unit tests for edge cases" is contiguous from the end
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].key, "Tested");
    }

    #[test]
    fn parse_trailers_key_with_hyphens() {
        let trailers = parse_trailers(FULL_COMMIT_MSG);
        let hyphenated: Vec<_> = trailers.iter().filter(|t| t.key.contains('-')).collect();
        assert_eq!(hyphenated.len(), 2);
        assert_eq!(hyphenated[0].key, "Scope-risk");
        assert_eq!(hyphenated[1].key, "Not-tested");
    }

    // ── format_trailers ─────────────────────────────────────────────

    #[test]
    fn format_trailers_produces_valid_trailer_lines() {
        let trailers = vec![
            Trailer {
                key: "Constraint".to_string(),
                value: "Must be fast".to_string(),
            },
            Trailer {
                key: "Confidence".to_string(),
                value: "high".to_string(),
            },
        ];
        let formatted = format_trailers(&trailers);
        assert_eq!(formatted, "Constraint: Must be fast\nConfidence: high\n");
    }

    #[test]
    fn format_trailers_empty_input_produces_empty_string() {
        assert_eq!(format_trailers(&[]), "");
    }

    #[test]
    fn format_trailers_round_trip_with_parse() {
        let original = vec![
            Trailer {
                key: "Constraint".to_string(),
                value: "Must be fast".to_string(),
            },
            Trailer {
                key: "Rejected".to_string(),
                value: "Option A | too slow".to_string(),
            },
            Trailer {
                key: "Confidence".to_string(),
                value: "high".to_string(),
            },
        ];
        let formatted = format_trailers(&original);
        // Wrap in a message so parse_trailers can find them
        let message = format!("Intent line\n\n{formatted}");
        let parsed = parse_trailers(&message);
        assert_eq!(parsed, original);
    }

    // ── parse_rejection ─────────────────────────────────────────────

    #[test]
    fn parse_rejection_with_pipe_separator() {
        let r = parse_rejection("Extend token TTL to 24h | security policy violation");
        assert_eq!(r.alternative, "Extend token TTL to 24h");
        assert_eq!(r.reason, "security policy violation");
    }

    #[test]
    fn parse_rejection_without_pipe() {
        let r = parse_rejection("Just a bare alternative");
        assert_eq!(r.alternative, "Just a bare alternative");
        assert_eq!(r.reason, "");
    }

    #[test]
    fn parse_rejection_with_multiple_pipes() {
        let r = parse_rejection("Option A | reason part 1 | reason part 2");
        assert_eq!(r.alternative, "Option A");
        assert_eq!(r.reason, "reason part 1 | reason part 2");
    }

    #[test]
    fn parse_rejection_trims_whitespace() {
        let r = parse_rejection("  alt  |  reason  ");
        assert_eq!(r.alternative, "alt");
        assert_eq!(r.reason, "reason");
    }

    #[test]
    fn parse_rejection_pipe_without_spaces() {
        // "alt|reason" does NOT match " | ", so entire string is alternative
        let r = parse_rejection("alt|reason");
        assert_eq!(r.alternative, "alt|reason");
        assert_eq!(r.reason, "");
    }

    #[test]
    fn parse_rejection_empty_string() {
        let r = parse_rejection("");
        assert_eq!(r.alternative, "");
        assert_eq!(r.reason, "");
    }

    // ── parse_confidence / parse_scope_risk / parse_reversibility ──

    #[test]
    fn parse_confidence_valid_values() {
        assert_eq!(parse_confidence("low"), Some(Confidence::Low));
        assert_eq!(parse_confidence("medium"), Some(Confidence::Medium));
        assert_eq!(parse_confidence("high"), Some(Confidence::High));
    }

    #[test]
    fn parse_confidence_case_insensitive() {
        assert_eq!(parse_confidence("High"), Some(Confidence::High));
        assert_eq!(parse_confidence("HIGH"), Some(Confidence::High));
        assert_eq!(parse_confidence("hIgH"), Some(Confidence::High));
    }

    #[test]
    fn parse_confidence_invalid_returns_none() {
        assert_eq!(parse_confidence("very_high"), None);
        assert_eq!(parse_confidence("unknown"), None);
        assert_eq!(parse_confidence(""), None);
    }

    #[test]
    fn parse_scope_risk_valid_values() {
        assert_eq!(parse_scope_risk("narrow"), Some(ScopeRisk::Narrow));
        assert_eq!(parse_scope_risk("moderate"), Some(ScopeRisk::Moderate));
        assert_eq!(parse_scope_risk("wide"), Some(ScopeRisk::Wide));
    }

    #[test]
    fn parse_scope_risk_invalid_returns_none() {
        assert_eq!(parse_scope_risk("huge"), None);
        assert_eq!(parse_scope_risk(""), None);
    }

    #[test]
    fn parse_reversibility_valid_values() {
        assert_eq!(parse_reversibility("clean"), Some(Reversibility::Clean));
        assert_eq!(
            parse_reversibility("migration-needed"),
            Some(Reversibility::MigrationNeeded)
        );
        assert_eq!(
            parse_reversibility("irreversible"),
            Some(Reversibility::Irreversible)
        );
    }

    #[test]
    fn parse_reversibility_invalid_returns_none() {
        assert_eq!(parse_reversibility("partial"), None);
        assert_eq!(parse_reversibility(""), None);
    }

    // ── message_to_atom (full pipeline) ─────────────────────────────

    #[test]
    fn message_to_atom_full_message() {
        let atom = message_to_atom(
            FULL_COMMIT_MSG,
            "abc123",
            test_timestamp(),
            test_author(),
            vec![PathBuf::from("src/auth.rs")],
            AtomSource::Trailer,
        );

        assert_eq!(
            atom.intent,
            "Prevent silent session drops during long-running operations"
        );
        assert!(atom.body.is_some());
        assert!(
            atom.body
                .as_ref()
                .unwrap()
                .contains("inconsistent status codes")
        );
        assert_eq!(atom.constraints.len(), 2);
        assert_eq!(
            atom.constraints[0],
            "Auth service does not support token introspection"
        );
        assert_eq!(atom.rejected.len(), 2);
        assert_eq!(atom.rejected[0].alternative, "Extend token TTL to 24h");
        assert_eq!(atom.rejected[0].reason, "security policy violation");
        assert_eq!(atom.rejected[1].alternative, "Background refresh on timer");
        assert_eq!(atom.confidence, Some(Confidence::High));
        assert_eq!(atom.scope_risk, Some(ScopeRisk::Narrow));
        assert_eq!(atom.reversibility, Some(Reversibility::Clean));
        assert_eq!(atom.directives.len(), 1);
        assert_eq!(atom.tested.len(), 1);
        assert_eq!(atom.not_tested.len(), 1);
        assert_eq!(atom.related.len(), 1);
        assert_eq!(atom.related[0].commit_hash, "b2c3d4e");
        assert_eq!(atom.related[0].kind, RelationshipKind::RelatesTo);
        assert!(atom.extensions.is_empty());
    }

    #[test]
    fn message_to_atom_no_trailers() {
        let atom = message_to_atom(
            NO_TRAILERS_MSG,
            "def456",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );

        assert_eq!(atom.intent, "Fix typo in README");
        assert_eq!(
            atom.body.as_deref(),
            Some("Updated the project description to fix a spelling error.")
        );
        assert!(atom.constraints.is_empty());
        assert!(atom.rejected.is_empty());
        assert_eq!(atom.confidence, None);
        assert_eq!(atom.scope_risk, None);
        assert_eq!(atom.reversibility, None);
    }

    #[test]
    fn message_to_atom_subject_only() {
        let atom = message_to_atom(
            SUBJECT_ONLY_MSG,
            "ghi789",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );

        assert_eq!(atom.intent, "Bump version to 1.2.3");
        assert_eq!(atom.body, None);
        assert!(atom.constraints.is_empty());
    }

    #[test]
    fn message_to_atom_partial_trailers() {
        let atom = message_to_atom(
            PARTIAL_TRAILERS_MSG,
            "jkl012",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );

        assert_eq!(atom.constraints.len(), 1);
        assert_eq!(
            atom.constraints[0],
            "Must maintain backwards compatibility with v1 API"
        );
        assert_eq!(atom.confidence, Some(Confidence::Medium));
        assert!(atom.rejected.is_empty());
        assert_eq!(atom.body, None);
    }

    #[test]
    fn message_to_atom_with_custom_trailers() {
        let atom = message_to_atom(
            CUSTOM_TRAILERS_MSG,
            "mno345",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );

        assert_eq!(atom.constraints.len(), 1);
        assert_eq!(atom.extensions.len(), 2);
        assert_eq!(
            atom.extensions[0],
            ("Ticket".to_string(), "JIRA-1234".to_string())
        );
        assert_eq!(
            atom.extensions[1],
            ("Reviewed-by".to_string(), "alice@example.com".to_string())
        );
    }

    #[test]
    fn message_to_atom_passes_through_metadata() {
        let ts = test_timestamp();
        let author = test_author();
        let files = vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")];

        let atom = message_to_atom(
            SUBJECT_ONLY_MSG,
            "xyz999",
            ts,
            author.clone(),
            files.clone(),
            AtomSource::GitNote,
        );

        assert_eq!(atom.commit_hash, "xyz999");
        assert_eq!(atom.timestamp, ts);
        assert_eq!(atom.author, author);
        assert_eq!(atom.files_changed, files);
        assert_eq!(atom.source, AtomSource::GitNote);
    }

    #[test]
    fn message_to_atom_malformed_trailers_are_graceful() {
        // Should not panic — only the trailing contiguous valid trailers are parsed
        let atom = message_to_atom(
            MALFORMED_TRAILERS_MSG,
            "mal123",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );

        // Only "Tested: ..." is contiguous from the end (": missing key" breaks it)
        assert_eq!(atom.tested.len(), 1);
        assert_eq!(atom.tested[0], "Unit tests for edge cases");
        // The malformed lines and earlier valid trailers end up as body
        assert!(atom.body.is_some());
    }

    // ── Round-trip: atom → trailers → message → atom ────────────────

    #[test]
    fn round_trip_format_then_parse() {
        let trailers = vec![
            Trailer {
                key: "Constraint".to_string(),
                value: "Must be fast".to_string(),
            },
            Trailer {
                key: "Rejected".to_string(),
                value: "Cache everything | memory constraints".to_string(),
            },
            Trailer {
                key: "Confidence".to_string(),
                value: "high".to_string(),
            },
            Trailer {
                key: "Scope-risk".to_string(),
                value: "narrow".to_string(),
            },
        ];

        let trailer_text = format_trailers(&trailers);
        let message = format!("Fix performance issue\n\nSome body text.\n\n{trailer_text}");
        let atom = message_to_atom(
            // Trim trailing newline from format_trailers so we don't get an empty trailing line
            message.trim_end(),
            "rt123",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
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

    // ── Additional edge cases ───────────────────────────────────────

    #[test]
    fn message_to_atom_empty_message() {
        let atom = message_to_atom(
            "",
            "empty1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        assert_eq!(atom.intent, "");
        assert_eq!(atom.body, None);
        assert!(atom.constraints.is_empty());
    }

    #[test]
    fn parse_trailers_rejects_all_hyphen_key() {
        // "---: value" should NOT parse as a trailer — key must contain at least one letter
        let trailers = parse_trailers("Subject\n\n---: some value");
        assert!(trailers.is_empty());
    }

    #[test]
    fn trailer_like_lines_in_body_not_parsed_as_trailers() {
        // Trailer-like lines in the body (before the blank line separator)
        // should NOT be treated as trailers. Only the contiguous trailer
        // block at the very end counts.
        let msg = "\
Intent line

Constraint: this is in the body, not a real trailer

This paragraph is the actual body.

Confidence: high";
        let atom = message_to_atom(
            msg,
            "body1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        // The real trailer block is just "Confidence: high" at the end
        assert_eq!(atom.confidence, Some(Confidence::High));
        assert!(atom.constraints.is_empty()); // body-embedded "Constraint:" is NOT parsed
        // The body should contain the embedded trailer-like line
        let body = atom.body.unwrap();
        assert!(body.contains("Constraint: this is in the body"));
    }

    // ── Deep review: security & adversarial input ───────────────────

    #[test]
    fn parse_trailers_handles_very_long_line() {
        // No unbounded allocation beyond the input itself
        let long_value = "x".repeat(100_000);
        let msg = format!("Subject\n\nConstraint: {long_value}");
        let trailers = parse_trailers(&msg);
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].value.len(), 100_000);
    }

    #[test]
    fn parse_trailers_strips_null_bytes() {
        // After lory-oow9 the parser matches the writer's sanitization —
        // NUL bytes are stripped rather than preserved. Symmetric with
        // `author::sanitize_line` on the write side; closes the display-
        // inconsistency gap between tools reading raw notes and tools
        // reading the index.
        let msg = "Subject\n\nConstraint: before\0after";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].value, "beforeafter");
        assert!(!trailers[0].value.contains('\0'));
    }

    #[test]
    fn parse_trailers_handles_unicode_values() {
        let msg = "Subject\n\nConstraint: 日本語テスト\nDirective: مرحبا\nTested: émojis 🎉🚀";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 3);
        assert_eq!(trailers[0].value, "日本語テスト");
        assert_eq!(trailers[2].value, "émojis 🎉🚀");
    }

    #[test]
    fn parse_trailers_handles_zero_width_chars_in_key() {
        // Zero-width chars are not ASCII alphabetic, so they break the key validation
        let msg = "Subject\n\nCon\u{200B}straint: value";
        let trailers = parse_trailers(msg);
        // The key "Con\u{200B}straint" contains a non-ASCII byte, so it's rejected
        assert!(trailers.is_empty());
    }

    #[test]
    fn parse_trailers_sql_injection_pattern() {
        // SQL injection in values is harmless — trailers are just strings
        let msg = "Subject\n\nConstraint: '; DROP TABLE atoms; --";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].value, "'; DROP TABLE atoms; --");
    }

    // ── Deep review: line ending edge cases ─────────────────────────

    #[test]
    fn parse_trailers_windows_line_endings() {
        // str::lines() handles \r\n correctly
        let msg = "Subject\r\n\r\nConstraint: test\r\nConfidence: high\r\n";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 2);
        assert_eq!(trailers[0].key, "Constraint");
        assert_eq!(trailers[1].key, "Confidence");
    }

    #[test]
    fn message_to_atom_windows_line_endings() {
        let msg = "Intent line\r\n\r\nBody text here.\r\n\r\nConstraint: test\r\n";
        let atom = message_to_atom(
            msg,
            "crlf1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        assert_eq!(atom.intent, "Intent line");
        assert_eq!(atom.body.as_deref(), Some("Body text here."));
        assert_eq!(atom.constraints, vec!["test"]);
    }

    // ── Deep review: blank line separator requirement ────────────────

    #[test]
    fn parse_trailers_requires_blank_line_separator() {
        // Spec Section 4.3 rule 1: trailers are "separated from the body by a blank line"
        // A trailer-like line immediately after the subject (no blank line) should
        // still be parsed by parse_trailers (it just walks backwards), but
        // message_to_atom should handle this gracefully.
        let msg = "Subject\nConstraint: no blank line before this";
        let trailers = parse_trailers(msg);
        // parse_trailers walks backwards and finds it — this is by design,
        // since we need it to work for messages where the blank line is the
        // separator between body and trailers (the backward walk stops at blank lines)
        assert_eq!(trailers.len(), 1);
    }

    #[test]
    fn message_to_atom_trailers_without_blank_separator() {
        // When trailer-like lines immediately follow the subject with no blank line,
        // they're still detected as trailers. The intent remains the first line.
        let msg = "Subject\nConstraint: immediately after subject";
        let atom = message_to_atom(
            msg,
            "nosep1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        assert_eq!(atom.intent, "Subject");
        assert_eq!(atom.constraints, vec!["immediately after subject"]);
        // No body since there's nothing between intent and trailers
        assert_eq!(atom.body, None);
    }

    // ── Deep review: whitespace edge cases ──────────────────────────

    #[test]
    fn message_to_atom_whitespace_only() {
        let atom = message_to_atom(
            "   \n  \n   ",
            "ws1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        assert_eq!(atom.intent, "   ");
        // Body lines are all whitespace — after trim they should be preserved
        // (they're not blank per .is_empty(), they contain spaces)
        assert!(atom.constraints.is_empty());
    }

    #[test]
    fn parse_trailers_trailing_whitespace_in_value() {
        let msg = "Subject\n\nConstraint: value with trailing spaces   ";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 1);
        // Trailing whitespace is preserved in the value (not trimmed)
        assert_eq!(trailers[0].value, "value with trailing spaces   ");
    }

    #[test]
    fn message_to_atom_multiple_consecutive_blank_lines() {
        let msg = "Intent\n\n\n\nBody text\n\n\n\nConstraint: test";
        let atom = message_to_atom(
            msg,
            "blanks1",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        assert_eq!(atom.intent, "Intent");
        assert_eq!(atom.constraints, vec!["test"]);
        // Body should contain "Body text" (blank lines trimmed from edges)
        let body = atom.body.unwrap();
        assert!(body.contains("Body text"));
    }

    // ── Deep review: Rejection edge cases ───────────────────────────

    #[test]
    fn parse_rejection_pipe_at_start() {
        // "| just a reason" — no space before pipe, so no " | " match
        let r = parse_rejection("| just a reason");
        assert_eq!(r.alternative, "| just a reason");
        assert_eq!(r.reason, "");
    }

    #[test]
    fn parse_rejection_space_pipe_at_start() {
        // " | just a reason" — " | " found at position 0
        let r = parse_rejection(" | just a reason");
        assert_eq!(r.alternative, "");
        assert_eq!(r.reason, "just a reason");
    }

    #[test]
    fn parse_rejection_alt_pipe_no_trailing_space() {
        // "alt |" — no space after pipe, so " | " not found
        let r = parse_rejection("alt |");
        assert_eq!(r.alternative, "alt |");
        assert_eq!(r.reason, "");
    }

    #[test]
    fn parse_rejection_alt_pipe_space() {
        // "alt | " — " | " found, reason is " ".trim() = ""
        let r = parse_rejection("alt | ");
        assert_eq!(r.alternative, "alt");
        assert_eq!(r.reason, "");
    }

    // ── Deep review: format round-trip completeness ─────────────────

    #[test]
    fn format_trailers_preserves_value_with_colons() {
        // Values can contain ": " — only the first occurrence in the line is the key separator
        let trailers = vec![Trailer {
            key: "Constraint".to_string(),
            value: "Note: this has colons: many of them".to_string(),
        }];
        let formatted = format_trailers(&trailers);
        let reparsed = parse_trailers(&format!("Subject\n\n{formatted}"));
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].value, "Note: this has colons: many of them");
    }

    // ── Typed relationship trailers ─────────────────────────────────

    #[test]
    fn apply_trailers_parses_supersedes_trailer() {
        let trailers = vec![Trailer {
            key: "Supersedes".to_string(),
            value: "abc1234".to_string(),
        }];
        let mut atom = message_to_atom(
            "Subject\n\nbody",
            "def5678",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        apply_trailers(&mut atom, &trailers);
        assert_eq!(atom.related.len(), 1);
        assert_eq!(atom.related[0].commit_hash, "abc1234");
        assert_eq!(atom.related[0].kind, RelationshipKind::Supersedes);
    }

    #[test]
    fn apply_trailers_parses_contradicts_trailer() {
        let trailers = vec![Trailer {
            key: "Contradicts".to_string(),
            value: "abc1234".to_string(),
        }];
        let mut atom = message_to_atom(
            "Subject\n\nbody",
            "def5678",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        apply_trailers(&mut atom, &trailers);
        assert_eq!(atom.related.len(), 1);
        assert_eq!(atom.related[0].commit_hash, "abc1234");
        assert_eq!(atom.related[0].kind, RelationshipKind::Contradicts);
    }

    #[test]
    fn apply_trailers_parses_duplicates_trailer() {
        let trailers = vec![Trailer {
            key: "Duplicates".to_string(),
            value: "abc1234".to_string(),
        }];
        let mut atom = message_to_atom(
            "Subject\n\nbody",
            "def5678",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        apply_trailers(&mut atom, &trailers);
        assert_eq!(atom.related.len(), 1);
        assert_eq!(atom.related[0].commit_hash, "abc1234");
        assert_eq!(atom.related[0].kind, RelationshipKind::Duplicates);
    }

    #[test]
    fn apply_trailers_parses_mixed_relationship_types() {
        let trailers = vec![
            Trailer {
                key: "Related".to_string(),
                value: "aaa1111".to_string(),
            },
            Trailer {
                key: "Supersedes".to_string(),
                value: "bbb2222".to_string(),
            },
            Trailer {
                key: "Contradicts".to_string(),
                value: "ccc3333".to_string(),
            },
        ];
        let mut atom = message_to_atom(
            "Subject\n\nbody",
            "def5678",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Trailer,
        );
        apply_trailers(&mut atom, &trailers);
        assert_eq!(atom.related.len(), 3);
        assert_eq!(atom.related[0].kind, RelationshipKind::RelatesTo);
        assert_eq!(atom.related[1].kind, RelationshipKind::Supersedes);
        assert_eq!(atom.related[2].kind, RelationshipKind::Contradicts);
    }

    #[test]
    fn parse_trailers_recognizes_backfilled_by() {
        let msg = "Some intent\n\nBackfilled-by: lory 0.1.0";
        let trailers = parse_trailers(msg);
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].key, "Backfilled-by");
        assert_eq!(trailers[0].value, "lory 0.1.0");

        // Verify it ends up in extensions when applied to an atom
        let atom = message_to_atom(
            msg,
            "bf123",
            test_timestamp(),
            test_author(),
            vec![],
            AtomSource::Backfilled,
        );
        // apply_trailers is already called by message_to_atom, so check directly
        assert_eq!(atom.extensions.len(), 1);
        assert_eq!(atom.extensions[0].0, "Backfilled-by");
        assert_eq!(atom.extensions[0].1, "lory 0.1.0");
    }
}
