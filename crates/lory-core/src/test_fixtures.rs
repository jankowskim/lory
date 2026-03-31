//! Shared test fixtures for `lory-core`.
//!
//! Provides a `TestAtomBuilder` for fluent construction of [`LoryAtom`] values
//! with sensible defaults, eliminating duplicated factory functions across test
//! modules.

use std::path::PathBuf;

use chrono::{DateTime, Utc};

use crate::atom::{
    AtomSource, Author, Confidence, LoryAtom, Rejection, Relationship, RelationshipKind,
    Reversibility, ScopeRisk,
};

/// Fluent builder for [`LoryAtom`] test instances.
///
/// Every field has a sensible default so tests only need to set the fields they
/// care about.
///
/// ```ignore
/// use crate::test_fixtures::TestAtomBuilder;
/// let atom = TestAtomBuilder::new().intent("Fix auth").build();
/// ```
pub(crate) struct TestAtomBuilder {
    commit_hash: String,
    timestamp: DateTime<Utc>,
    author: Author,
    files_changed: Vec<PathBuf>,
    intent: String,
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
    extensions: Vec<(String, String)>,
    source: AtomSource,
}

impl Default for TestAtomBuilder {
    fn default() -> Self {
        Self {
            commit_hash: "abc123def456".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-03-15T10:30:00Z")
                .unwrap()
                .with_timezone(&Utc),
            author: Author {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            files_changed: vec![PathBuf::from("src/main.rs")],
            intent: "Test commit".to_string(),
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
}

impl TestAtomBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commit_hash(mut self, hash: &str) -> Self {
        self.commit_hash = hash.to_string();
        self
    }

    pub fn timestamp(mut self, ts: DateTime<Utc>) -> Self {
        self.timestamp = ts;
        self
    }

    pub fn days_ago(mut self, days: i64) -> Self {
        self.timestamp = Utc::now() - chrono::Duration::days(days);
        self
    }

    pub fn author(mut self, name: &str, email: &str) -> Self {
        self.author = Author {
            name: name.to_string(),
            email: email.to_string(),
        };
        self
    }

    pub fn files(mut self, files: &[&str]) -> Self {
        self.files_changed = files.iter().map(PathBuf::from).collect();
        self
    }

    pub fn intent(mut self, intent: &str) -> Self {
        self.intent = intent.to_string();
        self
    }

    pub fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_string());
        self
    }

    pub fn constraints(mut self, constraints: &[&str]) -> Self {
        self.constraints = constraints.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn rejected(mut self, pairs: &[(&str, &str)]) -> Self {
        self.rejected = pairs
            .iter()
            .map(|(alt, reason)| Rejection {
                alternative: alt.to_string(),
                reason: reason.to_string(),
            })
            .collect();
        self
    }

    pub fn confidence(mut self, c: Confidence) -> Self {
        self.confidence = Some(c);
        self
    }

    pub fn scope_risk(mut self, s: ScopeRisk) -> Self {
        self.scope_risk = Some(s);
        self
    }

    pub fn reversibility(mut self, r: Reversibility) -> Self {
        self.reversibility = Some(r);
        self
    }

    pub fn directives(mut self, directives: &[&str]) -> Self {
        self.directives = directives.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn tested(mut self, tested: &[&str]) -> Self {
        self.tested = tested.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn not_tested(mut self, not_tested: &[&str]) -> Self {
        self.not_tested = not_tested.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn related(mut self, commit_hash: &str, kind: RelationshipKind) -> Self {
        self.related.push(Relationship {
            commit_hash: commit_hash.to_string(),
            kind,
        });
        self
    }

    pub fn extensions(mut self, exts: &[(&str, &str)]) -> Self {
        self.extensions = exts
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self
    }

    pub fn source(mut self, source: AtomSource) -> Self {
        self.source = source;
        self
    }

    pub fn build(self) -> LoryAtom {
        LoryAtom {
            commit_hash: self.commit_hash,
            timestamp: self.timestamp,
            author: self.author,
            files_changed: self.files_changed,
            intent: self.intent,
            body: self.body,
            constraints: self.constraints,
            rejected: self.rejected,
            confidence: self.confidence,
            scope_risk: self.scope_risk,
            reversibility: self.reversibility,
            directives: self.directives,
            tested: self.tested,
            not_tested: self.not_tested,
            related: self.related,
            extensions: self.extensions,
            source: self.source,
        }
    }
}
