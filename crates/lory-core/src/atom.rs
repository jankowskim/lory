//! LoryAtom — the fundamental unit of institutional knowledge.
//!
//! Every query, index operation, and output revolves around this struct.
//! See spec Section 3.1 for the full data model definition.
//!
//! # Serialization
//!
//! All types use serde's derive macros for JSON serialization. Enum variants
//! are serialized as lowercase strings matching the trailer protocol values
//! (e.g., `Confidence::Low` serializes as `"low"`). `DateTime<Utc>` uses
//! chrono's default serde which produces RFC 3339 strings (e.g.,
//! `"2024-03-15T10:30:00Z"`).
//!
//! # Parsing from trailer values
//!
//! The enum types (`Confidence`, `ScopeRisk`, `Reversibility`) need to be
//! parsed from the lowercase, hyphenated trailer values defined in spec
//! Section 4.1. Use the `FromStr` implementations for this:
//!
//! - `Confidence`: `"low"`, `"medium"`, `"high"`
//! - `ScopeRisk`: `"narrow"`, `"moderate"`, `"wide"`
//! - `Reversibility`: `"clean"`, `"migration-needed"`, `"irreversible"`

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The fundamental unit of institutional knowledge extracted from a git commit.
///
/// Contains the structured decision context: intent, constraints, rejected
/// alternatives, directives, and metadata. See spec Section 3.1.
///
/// # Examples
///
/// ```
/// use lory_core::atom::{LoryAtom, Author, AtomSource};
/// use chrono::Utc;
///
/// let atom = LoryAtom {
///     commit_hash: "abc123def456789".to_string(),
///     timestamp: Utc::now(),
///     author: Author { name: "Alice".to_string(), email: "alice@example.com".to_string() },
///     files_changed: vec!["src/main.rs".into()],
///     intent: "Fix auth token refresh".to_string(),
///     body: None,
///     constraints: vec!["Auth service does not support token introspection".to_string()],
///     rejected: vec![],
///     confidence: None,
///     scope_risk: None,
///     reversibility: None,
///     directives: vec![],
///     tested: vec![],
///     not_tested: vec![],
///     related: vec![],
///     extensions: vec![],
///     source: AtomSource::Trailer,
/// };
///
/// assert_eq!(atom.intent, "Fix auth token refresh");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoryAtom {
    /// Full git commit hash (40 hex characters for SHA-1, 64 for SHA-256).
    ///
    /// `String` is used deliberately rather than a newtype wrapper to maintain
    /// flexibility across different hash formats (SHA-1, SHA-256) and sources
    /// (git OIDs, synthetic hashes from backfill). A newtype would add
    /// conversion boilerplate at every serialization boundary with marginal
    /// type-safety benefit, since the hash is opaque outside of git lookups.
    ///
    /// # Validation expectations
    ///
    /// Because this field is a bare `String`, validation is the
    /// responsibility of the *constructor* at the parsing boundary — not
    /// the `LoryAtom` type itself. Specifically:
    ///
    /// - `git::parser::GitParser` guarantees the value is a full git OID
    ///   (40 hex chars for SHA-1) when atoms come from real commits.
    /// - `backfill::prompt::trailers_to_atom` passes through the commit
    ///   hash it was given, which always originates from a GitParser walk.
    /// - Tests may construct atoms via [`TestAtomBuilder`](crate::test_fixtures::TestAtomBuilder)
    ///   with arbitrary strings; do not rely on test fixtures for format
    ///   assertions.
    /// - Callers that consume atoms from untrusted sources (e.g., parsing
    ///   JSONL exports) must validate hex-format and length themselves
    ///   before using the value in SQL lookups or short-hash matching.
    pub commit_hash: String,

    /// Commit timestamp (RFC 3339 / ISO 8601 when serialized)
    pub timestamp: DateTime<Utc>,

    /// Author name and email
    pub author: Author,

    /// Files changed in this commit
    pub files_changed: Vec<PathBuf>,

    /// First line of commit message — the intent (WHY, not WHAT)
    pub intent: String,

    /// Full commit message body (between subject and trailers)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,

    /// Active constraints that shaped this decision
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,

    /// Alternatives considered and rejected, with reasons
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<Rejection>,

    /// Author's confidence assessment
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,

    /// Blast radius assessment
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_risk: Option<ScopeRisk>,

    /// How easily this change can be undone
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversibility: Option<Reversibility>,

    /// Forward-looking instructions for future modifiers
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directives: Vec<String>,

    /// What was verified and how
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tested: Vec<String>,

    /// What was NOT verified and why
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_tested: Vec<String>,

    /// Typed relationships to other atoms (by commit hash)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Relationship>,

    /// Custom/extension trailers (key-value pairs)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<(String, String)>,

    /// Where this atom was sourced from
    pub source: AtomSource,
}

impl LoryAtom {
    /// True if this atom carries any Lory decision-context field — the
    /// full 8-field check: any constraint, rejection, directive, test
    /// record, confidence, scope-risk, or reversibility scalar.
    ///
    /// Used by the commit validator, backfill skip logic, and prompt
    /// post-processor to answer "is there anything Lory about this atom
    /// beyond the metadata?". Added in lory-2y01 to replace three
    /// open-coded copies that had begun to drift.
    #[must_use]
    pub fn has_any_trailer(&self) -> bool {
        !self.constraints.is_empty()
            || !self.rejected.is_empty()
            || self.confidence.is_some()
            || self.scope_risk.is_some()
            || self.reversibility.is_some()
            || !self.directives.is_empty()
            || !self.tested.is_empty()
            || !self.not_tested.is_empty()
    }

    /// True if this atom carries at least one child-record trailer
    /// (constraint, rejection, or directive) — the narrower predicate
    /// used by stale detection and preflight coverage where the scalar
    /// fields don't indicate knowledge content on their own.
    ///
    /// Deliberately distinct from [`Self::has_any_trailer`]: a commit
    /// with only `Confidence: high` is valid but carries no rule to
    /// age out. lory-2y01 names this decision explicitly instead of
    /// leaving it buried in open-coded conditionals.
    #[must_use]
    pub fn has_child_records(&self) -> bool {
        !self.constraints.is_empty() || !self.rejected.is_empty() || !self.directives.is_empty()
    }
}

/// Commit author identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub name: String,
    pub email: String,
}

/// A rejected alternative with the reason it was dismissed.
///
/// Parsed from `Rejected: <alternative> | <reason>` trailers.
/// See spec Section 3.2 for the pipe-delimited format.
///
/// Parsing rule: split on first ` | `. If no pipe found, the entire string
/// is the alternative and the reason is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    pub alternative: String,
    pub reason: String,
}

/// Author's confidence in the chosen approach.
///
/// Trailer values: `"low"`, `"medium"`, `"high"` (case-insensitive).
/// See spec Section 4.1.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// Error returned when parsing an invalid enum value from a trailer string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid value {value:?} (expected one of: {expected})")]
pub struct ParseEnumError {
    pub value: String,
    pub expected: &'static str,
}

impl FromStr for Confidence {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            _ => Err(ParseEnumError {
                value: s.to_string(),
                expected: "low, medium, high",
            }),
        }
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Low => write!(f, "low"),
            Self::Medium => write!(f, "medium"),
            Self::High => write!(f, "high"),
        }
    }
}

/// Blast radius of a change.
///
/// Trailer values: `"narrow"`, `"moderate"`, `"wide"` (case-insensitive).
/// See spec Section 4.1.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScopeRisk {
    Narrow,
    Moderate,
    Wide,
}

impl FromStr for ScopeRisk {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "narrow" => Ok(Self::Narrow),
            "moderate" => Ok(Self::Moderate),
            "wide" => Ok(Self::Wide),
            _ => Err(ParseEnumError {
                value: s.to_string(),
                expected: "narrow, moderate, wide",
            }),
        }
    }
}

impl fmt::Display for ScopeRisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Narrow => write!(f, "narrow"),
            Self::Moderate => write!(f, "moderate"),
            Self::Wide => write!(f, "wide"),
        }
    }
}

/// How easily a change can be reversed.
///
/// Trailer values: `"clean"`, `"migration-needed"`, `"irreversible"` (case-insensitive).
/// Note: the serde serialization uses `"migration-needed"` (hyphenated) to match
/// the trailer protocol. See spec Section 4.1.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Reversibility {
    #[serde(rename = "clean")]
    Clean,
    #[serde(rename = "migration-needed")]
    MigrationNeeded,
    #[serde(rename = "irreversible")]
    Irreversible,
}

impl FromStr for Reversibility {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "clean" => Ok(Self::Clean),
            "migration-needed" => Ok(Self::MigrationNeeded),
            "irreversible" => Ok(Self::Irreversible),
            _ => Err(ParseEnumError {
                value: s.to_string(),
                expected: "clean, migration-needed, irreversible",
            }),
        }
    }
}

impl fmt::Display for Reversibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clean => write!(f, "clean"),
            Self::MigrationNeeded => write!(f, "migration-needed"),
            Self::Irreversible => write!(f, "irreversible"),
        }
    }
}

/// The kind of relationship between two atoms.
///
/// Trailer values: `"supersedes"`, `"duplicates"`, `"contradicts"`, `"relates-to"`
/// (case-insensitive). See spec Section 3.1.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum RelationshipKind {
    /// This atom supersedes the related atom (the related atom is obsolete).
    #[serde(rename = "supersedes")]
    Supersedes,
    /// This atom duplicates the related atom.
    #[serde(rename = "duplicates")]
    Duplicates,
    /// This atom contradicts the related atom.
    #[serde(rename = "contradicts")]
    Contradicts,
    /// General association (default for untyped relationships).
    #[serde(rename = "relates-to")]
    RelatesTo,
}

impl FromStr for RelationshipKind {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "supersedes" => Ok(Self::Supersedes),
            "duplicates" => Ok(Self::Duplicates),
            "contradicts" => Ok(Self::Contradicts),
            "relates-to" | "relates_to" => Ok(Self::RelatesTo),
            _ => Err(ParseEnumError {
                value: s.to_string(),
                expected: "supersedes, duplicates, contradicts, relates-to",
            }),
        }
    }
}

impl RelationshipKind {
    /// Short tag for compact output (e.g., `"SUP"`, `"DUP"`, `"CON"`, `"REL"`).
    #[must_use]
    pub fn compact_tag(self) -> &'static str {
        match self {
            Self::Supersedes => "SUP",
            Self::Duplicates => "DUP",
            Self::Contradicts => "CON",
            Self::RelatesTo => "REL",
        }
    }

    /// Git trailer key used when writing this relationship kind.
    #[must_use]
    pub fn trailer_key(self) -> &'static str {
        match self {
            Self::Supersedes => "Supersedes",
            Self::Duplicates => "Duplicates",
            Self::Contradicts => "Contradicts",
            Self::RelatesTo => "Related",
        }
    }
}

impl fmt::Display for RelationshipKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Supersedes => write!(f, "supersedes"),
            Self::Duplicates => write!(f, "duplicates"),
            Self::Contradicts => write!(f, "contradicts"),
            Self::RelatesTo => write!(f, "relates-to"),
        }
    }
}

/// A typed relationship to another atom (identified by commit hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relationship {
    /// The commit hash of the related atom.
    pub commit_hash: String,
    /// The kind of relationship.
    pub kind: RelationshipKind,
}

/// Origin of a LoryAtom record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AtomSource {
    /// Parsed from git commit trailers
    Trailer,
    /// Parsed from git notes (`refs/notes/lory`)
    GitNote,
    /// Generated by the backfill engine
    Backfilled,
}

impl AtomSource {
    /// Canonical SQL-stored string for this source. The index layer
    /// previously hand-wrote this mapping twice (once for insert, once
    /// for read), so a new variant could drift silently in one place
    /// and blow up in the other. Centralised here (lory-3ssh) so the
    /// compiler's exhaustiveness check catches any omission.
    ///
    /// Stable values — never rename; a rename would break round-tripping
    /// against existing index databases.
    #[must_use]
    pub fn as_sql_str(self) -> &'static str {
        match self {
            AtomSource::Trailer => "trailer",
            AtomSource::GitNote => "git_note",
            AtomSource::Backfilled => "backfilled",
        }
    }

    /// Parse a SQL-stored source string back into the enum.
    ///
    /// Returns `None` for unknown values so callers can surface the
    /// specific bad value rather than panicking on an exhaustive match.
    #[must_use]
    pub fn from_sql_str(s: &str) -> Option<Self> {
        match s {
            "trailer" => Some(AtomSource::Trailer),
            "git_note" => Some(AtomSource::GitNote),
            "backfilled" => Some(AtomSource::Backfilled),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Helper ──────────────────────────────────────────────────────

    /// Build a minimal LoryAtom for use in tests.
    fn minimal_atom() -> LoryAtom {
        LoryAtom {
            commit_hash: "abc123def456".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
                .unwrap()
                .with_timezone(&Utc),
            author: Author {
                name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
            },
            files_changed: vec![PathBuf::from("src/auth/interceptor.rs")],
            intent: "Prevent silent session drops".to_string(),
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

    /// Build a fully-populated LoryAtom for round-trip tests.
    fn full_atom() -> LoryAtom {
        LoryAtom {
            commit_hash: "a1b2c3d4e5f6".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
                .unwrap()
                .with_timezone(&Utc),
            author: Author {
                name: "Bob".to_string(),
                email: "bob@example.com".to_string(),
            },
            files_changed: vec![
                PathBuf::from("src/auth/interceptor.rs"),
                PathBuf::from("src/auth/refresh.rs"),
            ],
            intent: "Prevent silent session drops".to_string(),
            body: Some("The auth service returns inconsistent status codes.".to_string()),
            constraints: vec![
                "Auth service does not support token introspection".to_string(),
                "Must not add latency to non-expired-token paths".to_string(),
            ],
            rejected: vec![
                Rejection {
                    alternative: "Extend token TTL to 24h".to_string(),
                    reason: "security policy violation".to_string(),
                },
                Rejection {
                    alternative: "Background refresh on timer".to_string(),
                    reason: "race condition with concurrent requests".to_string(),
                },
            ],
            confidence: Some(Confidence::High),
            scope_risk: Some(ScopeRisk::Narrow),
            reversibility: Some(Reversibility::Clean),
            directives: vec![
                "Error handling intentionally broad — verify upstream before narrowing".to_string(),
            ],
            tested: vec!["Single expired token refresh (unit)".to_string()],
            not_tested: vec!["Auth service cold-start > 500ms behavior".to_string()],
            related: vec![Relationship {
                commit_hash: "b2c3d4e".to_string(),
                kind: RelationshipKind::RelatesTo,
            }],
            extensions: vec![("Custom-Key".to_string(), "custom value".to_string())],
            source: AtomSource::Trailer,
        }
    }

    // ── Serialization round-trip ────────────────────────────────────

    #[test]
    fn serialize_deserialize_minimal_atom_roundtrip() {
        let atom = minimal_atom();
        let json = serde_json::to_string(&atom).unwrap();
        let deserialized: LoryAtom = serde_json::from_str(&json).unwrap();
        assert_eq!(atom, deserialized);
    }

    #[test]
    fn serialize_deserialize_full_atom_roundtrip() {
        let atom = full_atom();
        let json = serde_json::to_string(&atom).unwrap();
        let deserialized: LoryAtom = serde_json::from_str(&json).unwrap();
        assert_eq!(atom, deserialized);
    }

    #[test]
    fn optional_fields_absent_in_json_when_none_or_empty() {
        let atom = minimal_atom();
        let json = serde_json::to_string(&atom).unwrap();
        // These optional/empty fields should not appear in the JSON
        assert!(!json.contains("\"body\""));
        assert!(!json.contains("\"constraints\""));
        assert!(!json.contains("\"rejected\""));
        assert!(!json.contains("\"confidence\""));
        assert!(!json.contains("\"scope_risk\""));
        assert!(!json.contains("\"reversibility\""));
        assert!(!json.contains("\"directives\""));
        assert!(!json.contains("\"tested\""));
        assert!(!json.contains("\"not_tested\""));
        assert!(!json.contains("\"related\""));
        assert!(!json.contains("\"extensions\""));
    }

    #[test]
    fn deserialize_with_missing_optional_fields() {
        let json = r#"{
            "commit_hash": "abc123",
            "timestamp": "2024-03-15T10:30:00Z",
            "author": {"name": "Alice", "email": "a@b.com"},
            "files_changed": ["src/main.rs"],
            "intent": "Fix bug",
            "source": "trailer"
        }"#;
        let atom: LoryAtom = serde_json::from_str(json).unwrap();
        assert_eq!(atom.commit_hash, "abc123");
        assert_eq!(atom.intent, "Fix bug");
        assert_eq!(atom.body, None);
        assert!(atom.constraints.is_empty());
        assert!(atom.rejected.is_empty());
        assert_eq!(atom.confidence, None);
        assert_eq!(atom.scope_risk, None);
        assert_eq!(atom.reversibility, None);
        assert!(atom.directives.is_empty());
        assert!(atom.extensions.is_empty());
    }

    #[test]
    fn timestamp_serializes_as_rfc3339() {
        let atom = minimal_atom();
        let json = serde_json::to_string(&atom).unwrap();
        // Should contain an RFC 3339 string, not a unix timestamp
        assert!(json.contains("2024-03-15T10:30:00Z"));
        // Should not be a bare number
        assert!(!json.contains("\"timestamp\":1"));
    }

    // ── Enum FromStr parsing ────────────────────────────────────────

    #[test]
    fn confidence_from_str_valid_values() {
        assert_eq!(Confidence::from_str("low"), Ok(Confidence::Low));
        assert_eq!(Confidence::from_str("medium"), Ok(Confidence::Medium));
        assert_eq!(Confidence::from_str("high"), Ok(Confidence::High));
        // Case-insensitive
        assert_eq!(Confidence::from_str("Low"), Ok(Confidence::Low));
        assert_eq!(Confidence::from_str("HIGH"), Ok(Confidence::High));
    }

    #[test]
    fn confidence_from_str_trims_whitespace() {
        assert_eq!(Confidence::from_str(" high "), Ok(Confidence::High));
        assert_eq!(Confidence::from_str("\tlow\n"), Ok(Confidence::Low));
    }

    #[test]
    fn confidence_from_str_invalid_returns_error() {
        let err = Confidence::from_str("very_high").unwrap_err();
        assert_eq!(err.value, "very_high");
        assert!(err.expected.contains("low"));
        assert!(Confidence::from_str("").is_err());
        assert!(Confidence::from_str("garbage").is_err());
    }

    #[test]
    fn scope_risk_from_str_valid_values() {
        assert_eq!(ScopeRisk::from_str("narrow"), Ok(ScopeRisk::Narrow));
        assert_eq!(ScopeRisk::from_str("moderate"), Ok(ScopeRisk::Moderate));
        assert_eq!(ScopeRisk::from_str("wide"), Ok(ScopeRisk::Wide));
        assert_eq!(ScopeRisk::from_str("NARROW"), Ok(ScopeRisk::Narrow));
    }

    #[test]
    fn scope_risk_from_str_invalid_returns_error() {
        assert!(ScopeRisk::from_str("huge").is_err());
        assert!(ScopeRisk::from_str("tiny").is_err());
        assert!(ScopeRisk::from_str("").is_err());
    }

    #[test]
    fn reversibility_from_str_valid_values() {
        assert_eq!(Reversibility::from_str("clean"), Ok(Reversibility::Clean));
        assert_eq!(
            Reversibility::from_str("migration-needed"),
            Ok(Reversibility::MigrationNeeded)
        );
        assert_eq!(
            Reversibility::from_str("irreversible"),
            Ok(Reversibility::Irreversible)
        );
    }

    #[test]
    fn reversibility_from_str_hyphenated_migration_needed() {
        assert_eq!(
            Reversibility::from_str("migration-needed"),
            Ok(Reversibility::MigrationNeeded)
        );
        assert_eq!(
            Reversibility::from_str("Migration-Needed"),
            Ok(Reversibility::MigrationNeeded)
        );
    }

    #[test]
    fn reversibility_from_str_invalid_returns_error() {
        assert!(Reversibility::from_str("partial").is_err());
        assert!(Reversibility::from_str("maybe").is_err());
        assert!(Reversibility::from_str("").is_err());
    }

    // ── Enum serde serialization ────────────────────────────────────

    #[test]
    fn confidence_serializes_as_lowercase() {
        let json = serde_json::to_value(Confidence::High).unwrap();
        assert_eq!(json, "high");
        let json = serde_json::to_value(Confidence::Low).unwrap();
        assert_eq!(json, "low");
    }

    #[test]
    fn scope_risk_serializes_as_lowercase() {
        let json = serde_json::to_value(ScopeRisk::Narrow).unwrap();
        assert_eq!(json, "narrow");
        let json = serde_json::to_value(ScopeRisk::Wide).unwrap();
        assert_eq!(json, "wide");
    }

    #[test]
    fn reversibility_serializes_as_hyphenated_lowercase() {
        let json = serde_json::to_value(Reversibility::MigrationNeeded).unwrap();
        assert_eq!(json, "migration-needed");
        let json = serde_json::to_value(Reversibility::Clean).unwrap();
        assert_eq!(json, "clean");
    }

    #[test]
    fn atom_source_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_value(AtomSource::GitNote).unwrap(),
            "git_note"
        );
        assert_eq!(
            serde_json::to_value(AtomSource::Trailer).unwrap(),
            "trailer"
        );
        assert_eq!(
            serde_json::to_value(AtomSource::Backfilled).unwrap(),
            "backfilled"
        );
    }

    // ── Display implementations ─────────────────────────────────────

    #[test]
    fn confidence_display_matches_trailer_format() {
        assert_eq!(Confidence::Low.to_string(), "low");
        assert_eq!(Confidence::Medium.to_string(), "medium");
        assert_eq!(Confidence::High.to_string(), "high");
    }

    #[test]
    fn scope_risk_display_matches_trailer_format() {
        assert_eq!(ScopeRisk::Narrow.to_string(), "narrow");
        assert_eq!(ScopeRisk::Moderate.to_string(), "moderate");
        assert_eq!(ScopeRisk::Wide.to_string(), "wide");
    }

    #[test]
    fn reversibility_display_matches_trailer_format() {
        assert_eq!(Reversibility::Clean.to_string(), "clean");
        assert_eq!(
            Reversibility::MigrationNeeded.to_string(),
            "migration-needed"
        );
        assert_eq!(Reversibility::Irreversible.to_string(), "irreversible");
    }

    // ── Rejection ───────────────────────────────────────────────────

    #[test]
    fn rejection_equality() {
        let a = Rejection {
            alternative: "X".to_string(),
            reason: "Y".to_string(),
        };
        let b = Rejection {
            alternative: "X".to_string(),
            reason: "Y".to_string(),
        };
        assert_eq!(a, b);
    }

    // ── Edge cases ──────────────────────────────────────────────────

    #[test]
    fn author_with_unicode_name() {
        let author = Author {
            name: "Müller Ñoño 日本語".to_string(),
            email: "unicode@example.com".to_string(),
        };
        let json = serde_json::to_string(&author).unwrap();
        let deserialized: Author = serde_json::from_str(&json).unwrap();
        assert_eq!(author, deserialized);
    }

    #[test]
    fn files_changed_with_spaces_in_path() {
        let mut atom = minimal_atom();
        atom.files_changed = vec![PathBuf::from("path with spaces/file name.rs")];
        let json = serde_json::to_string(&atom).unwrap();
        let deserialized: LoryAtom = serde_json::from_str(&json).unwrap();
        assert_eq!(atom.files_changed, deserialized.files_changed);
    }

    #[test]
    fn empty_extensions_vec_omitted_from_json() {
        let atom = minimal_atom();
        let json = serde_json::to_string(&atom).unwrap();
        assert!(!json.contains("extensions"));
    }

    // ── RelationshipKind ────────────────────────────────────────────

    #[test]
    fn relationship_kind_from_str_valid_values() {
        assert_eq!(
            RelationshipKind::from_str("supersedes"),
            Ok(RelationshipKind::Supersedes)
        );
        assert_eq!(
            RelationshipKind::from_str("duplicates"),
            Ok(RelationshipKind::Duplicates)
        );
        assert_eq!(
            RelationshipKind::from_str("contradicts"),
            Ok(RelationshipKind::Contradicts)
        );
        assert_eq!(
            RelationshipKind::from_str("relates-to"),
            Ok(RelationshipKind::RelatesTo)
        );
        assert_eq!(
            RelationshipKind::from_str("relates_to"),
            Ok(RelationshipKind::RelatesTo)
        );
    }

    #[test]
    fn relationship_kind_from_str_case_insensitive() {
        assert_eq!(
            RelationshipKind::from_str("SUPERSEDES"),
            Ok(RelationshipKind::Supersedes)
        );
        assert_eq!(
            RelationshipKind::from_str("Contradicts"),
            Ok(RelationshipKind::Contradicts)
        );
    }

    #[test]
    fn relationship_kind_from_str_invalid_returns_error() {
        let err = RelationshipKind::from_str("blocks").unwrap_err();
        assert_eq!(err.value, "blocks");
        assert!(err.expected.contains("supersedes"));
        assert!(RelationshipKind::from_str("").is_err());
    }

    #[test]
    fn relationship_kind_display_matches_trailer_format() {
        assert_eq!(RelationshipKind::Supersedes.to_string(), "supersedes");
        assert_eq!(RelationshipKind::Duplicates.to_string(), "duplicates");
        assert_eq!(RelationshipKind::Contradicts.to_string(), "contradicts");
        assert_eq!(RelationshipKind::RelatesTo.to_string(), "relates-to");
    }

    #[test]
    fn relationship_kind_serde_roundtrip() {
        let json = serde_json::to_value(RelationshipKind::Supersedes).unwrap();
        assert_eq!(json, "supersedes");
        let json = serde_json::to_value(RelationshipKind::RelatesTo).unwrap();
        assert_eq!(json, "relates-to");
    }

    #[test]
    fn relationship_serde_roundtrip() {
        let rel = Relationship {
            commit_hash: "abc1234".to_string(),
            kind: RelationshipKind::Supersedes,
        };
        let json = serde_json::to_string(&rel).unwrap();
        let deserialized: Relationship = serde_json::from_str(&json).unwrap();
        assert_eq!(rel, deserialized);
    }
}
