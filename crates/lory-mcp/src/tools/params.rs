//! Parameter structs for MCP tool inputs.
//!
//! Each struct maps to the JSON schema a client sends when calling the
//! corresponding tool. All structs use `#[serde(deny_unknown_fields)]` to
//! reject unexpected keys at the protocol level.

use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

use lory_core::{Confidence, Reversibility, ScopeRisk};

/// Newtype wrapper around [`Confidence`] that validates case-insensitively
/// during JSON parsing and carries a schemars schema listing allowed values.
///
/// Clients sending invalid values like `"very-high"` now fail at JSON parse
/// time (reported as `invalid params`) rather than later when the commit is
/// being built.
#[derive(Debug, Clone, Copy)]
pub struct ConfidenceParam(pub Confidence);

impl<'de> Deserialize<'de> for ConfidenceParam {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        Confidence::from_str(&s)
            .map(ConfidenceParam)
            .map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ConfidenceParam {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Confidence".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["low", "medium", "high"],
            "description": "Confidence level"
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ScopeRiskParam(pub ScopeRisk);

impl<'de> Deserialize<'de> for ScopeRiskParam {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        ScopeRisk::from_str(&s)
            .map(ScopeRiskParam)
            .map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ScopeRiskParam {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ScopeRisk".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["narrow", "moderate", "wide"],
            "description": "Blast radius of the change"
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ReversibilityParam(pub Reversibility);

impl<'de> Deserialize<'de> for ReversibilityParam {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        Reversibility::from_str(&s)
            .map(ReversibilityParam)
            .map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ReversibilityParam {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Reversibility".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["clean", "migration-needed", "irreversible"],
            "description": "How easily the change can be reversed"
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Maximum output tokens (default: 4000)
    pub max_tokens: Option<u32>,
    /// Only include atoms after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')
    pub since: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConstraintsParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Include stale constraints (default: false)
    pub include_stale: Option<bool>,
    /// Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')
    pub since: Option<String>,
    /// Maximum output tokens
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectedParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Filter rejections by keyword
    pub keyword: Option<String>,
    /// Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')
    pub since: Option<String>,
    /// Maximum output tokens
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DirectivesParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')
    pub since: Option<String>,
    /// Maximum output tokens
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaleParams {
    /// File or directory path relative to repo root (optional, scans all if omitted)
    pub path: Option<String>,
    /// Only report items older than this many days (default: 180)
    pub older_than_days: Option<u64>,
    /// Staleness score threshold (0.0 to 1.0, default: 0.5). Only report findings above this score.
    pub threshold: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverageParams {
    /// File or directory path relative to repo root (optional, scans all if omitted)
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectedInput {
    /// The alternative that was considered
    pub alternative: String,
    /// Why it was rejected
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitParams {
    /// WHY this change was made (commit subject line)
    pub intent: String,
    /// Extended description
    pub body: Option<String>,
    /// Active constraints that influenced this decision
    pub constraints: Option<Vec<String>>,
    /// Alternatives considered and rejected
    pub rejected: Option<Vec<RejectedInput>>,
    /// Confidence level: low, medium, or high
    pub confidence: Option<ConfidenceParam>,
    /// Scope risk: narrow, moderate, or wide
    pub scope_risk: Option<ScopeRiskParam>,
    /// Reversibility: clean, migration-needed, or irreversible
    pub reversibility: Option<ReversibilityParam>,
    /// Forward-looking warnings for future maintainers
    pub directives: Option<Vec<String>>,
    /// What was tested
    pub tested: Option<Vec<String>>,
    /// What was NOT tested
    pub not_tested: Option<Vec<String>>,
    /// Specific files to commit (default: all staged files)
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidateParams {
    /// Number of recent commits to validate (default: 5, max: 500)
    pub count: Option<usize>,
    /// Enable strict mode with quality checks (default: false)
    pub strict: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewParams {
    /// Base ref to compare against (default: auto-detect merge base)
    pub base: Option<String>,
    /// Review staged changes only (default: false)
    pub staged: Option<bool>,
    /// Enable strict mode — treat warnings as failures (default: false)
    pub strict: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreflightParams {
    /// Enable strict mode — treat warnings as failures (default: false)
    pub strict: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportParams {
    /// File or directory path relative to repo root (default: entire repo)
    pub path: Option<String>,
    /// Only include atoms after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')
    pub since: Option<String>,
    /// Output format: "json" for JSONL (default), "human" for readable text, "compact" for token-efficient output
    pub format: Option<String>,
    /// Filter by trailer type: "constraint", "rejection", "directive" (default: all)
    pub trailer_type: Option<String>,
}

#[cfg(test)]
mod tests {
    //! Unit tests for the parameter newtype deserializers. Previously the
    //! only coverage for these came from black-box MCP integration tests
    //! that spawned a subprocess and exercised them through JSON-RPC
    //! framing — so a regression in, say, case-insensitive parsing of
    //! `Confidence` would surface as a hard-to-read rmcp error string
    //! instead of a focused unit-test failure (lory-b382).
    use super::*;

    // ── ConfidenceParam ───────────────────────────────────────────────

    #[test]
    fn confidence_param_accepts_canonical_values() {
        let low: ConfidenceParam = serde_json::from_str("\"low\"").unwrap();
        let medium: ConfidenceParam = serde_json::from_str("\"medium\"").unwrap();
        let high: ConfidenceParam = serde_json::from_str("\"high\"").unwrap();
        assert!(matches!(low.0, Confidence::Low));
        assert!(matches!(medium.0, Confidence::Medium));
        assert!(matches!(high.0, Confidence::High));
    }

    #[test]
    fn confidence_param_is_case_insensitive() {
        let upper: ConfidenceParam = serde_json::from_str("\"HIGH\"").unwrap();
        let mixed: ConfidenceParam = serde_json::from_str("\"Medium\"").unwrap();
        assert!(matches!(upper.0, Confidence::High));
        assert!(matches!(mixed.0, Confidence::Medium));
    }

    #[test]
    fn confidence_param_rejects_unknown_values() {
        let result: Result<ConfidenceParam, _> = serde_json::from_str("\"maybe\"");
        assert!(result.is_err(), "`maybe` must be rejected");
        let result: Result<ConfidenceParam, _> = serde_json::from_str("\"very-high\"");
        assert!(result.is_err(), "`very-high` must be rejected");
    }

    #[test]
    fn confidence_param_rejects_empty_string() {
        let result: Result<ConfidenceParam, _> = serde_json::from_str("\"\"");
        assert!(result.is_err(), "empty string must be rejected");
    }

    #[test]
    fn confidence_param_rejects_non_string_types() {
        // Numeric 5 is not a valid confidence value — must fail at the
        // deserializer level before FromStr is ever called.
        let result: Result<ConfidenceParam, _> = serde_json::from_str("5");
        assert!(result.is_err(), "numeric values must be rejected");
        let result: Result<ConfidenceParam, _> = serde_json::from_str("null");
        assert!(result.is_err(), "null must be rejected");
    }

    // ── ScopeRiskParam ────────────────────────────────────────────────

    #[test]
    fn scope_risk_param_accepts_canonical_values() {
        let narrow: ScopeRiskParam = serde_json::from_str("\"narrow\"").unwrap();
        let moderate: ScopeRiskParam = serde_json::from_str("\"moderate\"").unwrap();
        let wide: ScopeRiskParam = serde_json::from_str("\"wide\"").unwrap();
        assert!(matches!(narrow.0, ScopeRisk::Narrow));
        assert!(matches!(moderate.0, ScopeRisk::Moderate));
        assert!(matches!(wide.0, ScopeRisk::Wide));
    }

    #[test]
    fn scope_risk_param_rejects_unknown_values() {
        let result: Result<ScopeRiskParam, _> = serde_json::from_str("\"small\"");
        assert!(result.is_err());
    }

    // ── ReversibilityParam ────────────────────────────────────────────

    #[test]
    fn reversibility_param_accepts_canonical_values() {
        let clean: ReversibilityParam = serde_json::from_str("\"clean\"").unwrap();
        let migration: ReversibilityParam =
            serde_json::from_str("\"migration-needed\"").unwrap();
        let irreversible: ReversibilityParam = serde_json::from_str("\"irreversible\"").unwrap();
        assert!(matches!(clean.0, Reversibility::Clean));
        assert!(matches!(migration.0, Reversibility::MigrationNeeded));
        assert!(matches!(irreversible.0, Reversibility::Irreversible));
    }

    #[test]
    fn reversibility_param_rejects_unknown_values() {
        let result: Result<ReversibilityParam, _> = serde_json::from_str("\"sort-of\"");
        assert!(result.is_err());
    }

    // ── deny_unknown_fields on parameter structs ──────────────────────

    #[test]
    fn commit_params_rejects_unknown_fields() {
        let json = r#"{"intent": "test", "unknown_field": true}"#;
        let result: Result<CommitParams, _> = serde_json::from_str(json);
        assert!(result.is_err(), "unknown fields must be rejected");
    }

    #[test]
    fn context_params_rejects_unknown_fields() {
        let json = r#"{"path": "src/", "extra": 42}"#;
        let result: Result<ContextParams, _> = serde_json::from_str(json);
        assert!(result.is_err(), "unknown fields must be rejected");
    }

    #[test]
    fn stale_params_accepts_missing_optional_fields() {
        let json = "{}";
        let parsed: StaleParams = serde_json::from_str(json).unwrap();
        assert!(parsed.path.is_none());
        assert!(parsed.older_than_days.is_none());
        assert!(parsed.threshold.is_none());
    }
}
