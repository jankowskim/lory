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

/// A validated git commit hash (7-40 hex characters).
///
/// Prevents accidental misuse of raw strings as commit hashes and
/// enforces basic format validation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommitHash(String);

/// Error returned when a commit hash string is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid commit hash {0:?}: must be 7-40 hex characters")]
pub struct InvalidCommitHash(pub String);

impl CommitHash {
    /// Create a new `CommitHash` from a string, validating format.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidCommitHash`] if the string is not 7-40 lowercase hex characters.
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidCommitHash> {
        let s = s.into();
        if s.len() >= 7
            && s.len() <= 40
            && s.bytes().all(|b| b.is_ascii_hexdigit())
            && s.bytes().all(|b| !b.is_ascii_uppercase())
        {
            Ok(Self(s))
        } else {
            Err(InvalidCommitHash(s))
        }
    }

    /// Create a `CommitHash` without validation (for internal/test use).
    #[must_use]
    pub fn from_unchecked(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// Get the hash as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl TryFrom<String> for CommitHash {
    type Error = InvalidCommitHash;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<CommitHash> for String {
    fn from(h: CommitHash) -> Self {
        h.0
    }
}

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
    /// Full git commit hash (40 hex characters).
    ///
    /// `String` is used deliberately rather than a newtype wrapper to maintain
    /// flexibility across different hash formats (SHA-1, SHA-256) and sources
    /// (git OIDs, synthetic hashes from backfill). A newtype would add
    /// conversion boilerplate at every serialization boundary with marginal
    /// type-safety benefit, since the hash is opaque outside of git lookups.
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

    /// Related commit hashes
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,

    /// Custom/extension trailers (key-value pairs)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<(String, String)>,

    /// Where this atom was sourced from
    pub source: AtomSource,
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
            related: vec!["b2c3d4e".to_string()],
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

    // ── CommitHash ────────────────────────────────────────────────

    #[test]
    fn commit_hash_valid() {
        assert!(CommitHash::new("abcdef1").is_ok());
        assert!(CommitHash::new("a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2").is_ok());
    }

    #[test]
    fn commit_hash_rejects_short() {
        assert!(CommitHash::new("abc123").is_err());
    }

    #[test]
    fn commit_hash_rejects_uppercase() {
        assert!(CommitHash::new("ABCDEF1").is_err());
    }

    #[test]
    fn commit_hash_rejects_non_hex() {
        assert!(CommitHash::new("ghijklm").is_err());
    }

    #[test]
    fn commit_hash_display() {
        let h = CommitHash::new("abcdef1").unwrap();
        assert_eq!(h.to_string(), "abcdef1");
        assert_eq!(h.as_str(), "abcdef1");
    }

    #[test]
    fn commit_hash_serde_roundtrip() {
        let h = CommitHash::new("abcdef1234567").unwrap();
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(json, "\"abcdef1234567\"");
        let parsed: CommitHash = serde_json::from_str(&json).unwrap();
        assert_eq!(h, parsed);
    }

    #[test]
    fn commit_hash_serde_rejects_invalid() {
        let result: Result<CommitHash, _> = serde_json::from_str("\"INVALID\"");
        assert!(result.is_err());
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
}
