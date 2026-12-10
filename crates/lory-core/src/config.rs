//! Configuration loading and defaults.
//!
//! Reads `.lory/config.toml` for repository-level settings and merges with
//! global defaults. Handles LLM provider config, scoring weights, etc.
//! See spec Section 12 (Configuration).

use std::fmt;
use std::path::Path;

use serde::Deserialize;

/// Errors that can occur during configuration loading.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to parse config TOML: {0}")]
    Parse(#[from] toml::de::Error),

    #[error("invalid config: {0}")]
    Validation(String),
}

/// Default model identifier used for backfill.
pub const DEFAULT_MODEL: &str = "claude-sonnet-4-6";

/// Top-level Lory configuration. See spec Section 12.
///
/// Note: Only `Deserialize` is derived (not `Serialize`) to prevent
/// accidental serialization of sensitive config into output.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoryConfig {
    /// Index settings
    #[serde(default)]
    pub index: IndexConfig,

    /// Query defaults
    #[serde(default)]
    pub query: QueryConfig,

    /// Stale detection thresholds
    #[serde(default)]
    pub stale: StaleConfig,

    /// Relevance scoring weights
    #[serde(default)]
    pub scoring: ScoringWeights,

    /// Backfill / LLM settings
    #[serde(default)]
    pub llm: LlmConfig,

    /// MCP server settings (rate limiting, etc.)
    #[serde(default)]
    pub mcp: McpConfig,
}

/// MCP server configuration.
///
/// Only surfaces settings that belong to the MCP transport layer itself.
/// Query defaults live in [`QueryConfig`]; LLM credentials live in
/// [`LlmConfig`]. This struct is read by `lory-mcp` at server startup.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    /// Maximum number of `lory_commit` calls an MCP session may perform
    /// per rolling 60-second window. Requests beyond the limit are
    /// rejected with an MCP error carrying a retry-after hint; the tool
    /// does not queue or delay.
    ///
    /// Per-session means "per lory-mcp process", since each MCP session
    /// today maps to one child process. State is not shared across
    /// sessions. Set to `0` to disable rate limiting entirely.
    ///
    /// Default: 20 commits/minute. Closes lory-7c6.14.
    #[serde(default = "default_commit_rate_limit_per_minute")]
    pub commit_rate_limit_per_minute: u32,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            commit_rate_limit_per_minute: default_commit_rate_limit_per_minute(),
        }
    }
}

/// Index behavior settings. See spec Section 12.2.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexConfig {
    /// Build the index on first use. When `false`, commands that read the
    /// index fail with [`IndexError::NotBuilt`](crate::index::IndexError::NotBuilt)
    /// until `lory init` has completed a scan, and create nothing
    /// (lory-0bs3).
    #[serde(default = "default_true")]
    pub auto_init: bool,
    /// Bring the index up to date with HEAD and lory notes before every
    /// command that reads it. When `false`, the index is still built on
    /// first use (if `auto_init` allows), but is otherwise only refreshed
    /// by `lory init` (lory-1o7v).
    #[serde(default = "default_true")]
    pub auto_sync: bool,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            auto_init: true,
            auto_sync: true,
        }
    }
}

/// Query default settings. See spec Section 12.2.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryConfig {
    /// Default maximum token budget
    #[serde(default = "default_max_tokens")]
    pub default_max_tokens: u32,
}

impl Default for QueryConfig {
    fn default() -> Self {
        Self {
            default_max_tokens: default_max_tokens(),
        }
    }
}

/// Stale detection config. See spec Section 10.1.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
pub struct StaleConfig {
    /// Days after which a constraint is considered potentially stale.
    /// Default: 180.
    #[serde(default = "default_staleness_days")]
    pub staleness_threshold_days: u64,

    /// Fraction of lines changed before code drift triggers.
    /// Default: 0.7 (70%).
    #[serde(default = "default_drift_threshold")]
    pub drift_threshold: f64,
}

impl Default for StaleConfig {
    fn default() -> Self {
        Self {
            staleness_threshold_days: default_staleness_days(),
            drift_threshold: default_drift_threshold(),
        }
    }
}

/// Relevance scoring weights. See spec Section 11.1.
///
/// Weights must sum to 1.0 (validated at config load time).
///
/// Default weights (from spec Section 12.2):
/// - recency: `0.30`
/// - `scope_risk`: `0.20`
/// - confidence: `0.10`
/// - `path_distance`: `0.25`
/// - `staleness_penalty`: `0.15`
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
pub struct ScoringWeights {
    /// Weight for recency (newer atoms score higher)
    #[serde(default = "default_recency_weight")]
    pub recency_weight: f64,
    /// Weight for scope risk (wider scope = more relevant when browsing)
    #[serde(default = "default_scope_risk_weight")]
    pub scope_risk_weight: f64,
    /// Weight for confidence (higher confidence = more relevant)
    #[serde(default = "default_confidence_weight")]
    pub confidence_weight: f64,
    /// Weight for path distance (closer files = more relevant)
    #[serde(default = "default_path_distance_weight")]
    pub path_distance_weight: f64,
    /// Weight for staleness penalty (staler atoms penalized)
    #[serde(default = "default_staleness_penalty_weight")]
    pub staleness_penalty_weight: f64,
}

impl Default for ScoringWeights {
    fn default() -> Self {
        Self {
            recency_weight: default_recency_weight(),
            scope_risk_weight: default_scope_risk_weight(),
            confidence_weight: default_confidence_weight(),
            path_distance_weight: default_path_distance_weight(),
            staleness_penalty_weight: default_staleness_penalty_weight(),
        }
    }
}

/// LLM provider configuration for the backfill engine.
///
/// API keys are loaded exclusively from environment variables
/// (e.g., `ANTHROPIC_API_KEY`) and are never stored in config files.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    /// LLM model identifier
    #[serde(default = "default_model")]
    pub model: String,
    /// Default batch size for backfill
    #[serde(default = "default_batch_size")]
    pub batch_size: u32,
    /// Anthropic API version header override (lory-c400).
    /// If None, falls back to the built-in ANTHROPIC_API_VERSION constant.
    #[serde(default)]
    pub api_version: Option<String>,
    /// Base URL override for LLM API requests (lory-6rlf).
    /// If None, falls back to provider-specific defaults.
    #[serde(default)]
    pub base_url: Option<String>,
}

// Manual Debug impl to prevent future API key leakage
impl fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmConfig")
            .field("model", &self.model)
            .field("batch_size", &self.batch_size)
            .field("api_version", &self.api_version)
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: default_model(),
            batch_size: default_batch_size(),
            api_version: None,
            base_url: None,
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_max_tokens() -> u32 {
    4000
}
fn default_staleness_days() -> u64 {
    180
}
fn default_drift_threshold() -> f64 {
    0.7
}
fn default_recency_weight() -> f64 {
    0.30
}
fn default_scope_risk_weight() -> f64 {
    0.20
}
fn default_confidence_weight() -> f64 {
    0.10
}
fn default_path_distance_weight() -> f64 {
    0.25
}
fn default_staleness_penalty_weight() -> f64 {
    0.15
}
fn default_model() -> String {
    DEFAULT_MODEL.to_string()
}
fn default_batch_size() -> u32 {
    10
}
fn default_commit_rate_limit_per_minute() -> u32 {
    20
}

/// Load configuration from `.lory/config.toml`, falling back to defaults.
///
/// If the config file does not exist, returns defaults.
/// If the file exists but is malformed, returns an error.
pub fn load_config(lory_dir: &Path) -> Result<LoryConfig, ConfigError> {
    let config_path = lory_dir.join("config.toml");
    let content = match std::fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoryConfig::default());
        }
        Err(e) => return Err(e.into()),
    };
    let config: LoryConfig = toml::from_str(&content)?;
    validate_config(&config)?;
    Ok(config)
}

/// Validate an LLM `base_url` against SSRF / credential-theft patterns.
///
/// Accepts `https://...` URLs unconditionally, and `http://...` only when
/// the host is `localhost` or `127.0.0.1` (loopback). Rejects any URL whose
/// authority section contains userinfo (`user@host` form) because an LLM
/// endpoint never needs userinfo and allowing it lets an attacker set
/// `http://localhost:8080@evil.com` — a form that the old prefix check
/// accepted but which actually resolves to host `evil.com`.
pub(crate) fn validate_llm_base_url(url: &str) -> Result<(), ConfigError> {
    const MSG: &str = "llm.base_url must start with https:// \
        (or http://localhost / http://127.0.0.1 for local dev) \
        and must not contain userinfo";

    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(ConfigError::Validation(MSG.to_string()));
    };

    // Authority = everything up to the first '/', '?', or '#'.
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];

    // Reject userinfo outright.
    if authority.contains('@') {
        return Err(ConfigError::Validation(MSG.to_string()));
    }

    // Host = authority minus optional :port. Note: bracketed IPv6 would
    // contain ':' inside [], but an LLM endpoint is never IPv6-literal in
    // practice, so a rightmost-':' split is sufficient here.
    let host = match authority.rsplit_once(':') {
        Some((h, _port)) => h,
        None => authority,
    };

    match scheme {
        "https" => {
            if host.is_empty() {
                return Err(ConfigError::Validation(MSG.to_string()));
            }
            Ok(())
        }
        "http" => {
            if host == "localhost" || host == "127.0.0.1" {
                Ok(())
            } else {
                Err(ConfigError::Validation(MSG.to_string()))
            }
        }
        _ => Err(ConfigError::Validation(MSG.to_string())),
    }
}

/// Validate configuration values are within acceptable ranges.
fn validate_config(config: &LoryConfig) -> Result<(), ConfigError> {
    let w = &config.scoring;

    // Guard against NaN/Infinity/negative in float fields
    for (name, val) in [
        ("recency_weight", w.recency_weight),
        ("scope_risk_weight", w.scope_risk_weight),
        ("confidence_weight", w.confidence_weight),
        ("path_distance_weight", w.path_distance_weight),
        ("staleness_penalty_weight", w.staleness_penalty_weight),
    ] {
        if !val.is_finite() || val < 0.0 {
            return Err(ConfigError::Validation(format!(
                "scoring weight {name} must be finite and non-negative, got {val}"
            )));
        }
    }

    let sum = w.recency_weight
        + w.scope_risk_weight
        + w.confidence_weight
        + w.path_distance_weight
        + w.staleness_penalty_weight;
    if (sum - 1.0).abs() > 0.01 {
        return Err(ConfigError::Validation(format!(
            "scoring weights must sum to 1.0 (±0.01 tolerance), got {sum:.4}"
        )));
    }

    if !config.stale.drift_threshold.is_finite()
        || config.stale.drift_threshold <= 0.0
        || config.stale.drift_threshold > 1.0
    {
        return Err(ConfigError::Validation(format!(
            "drift_threshold must be in (0.0, 1.0], got {}",
            config.stale.drift_threshold
        )));
    }

    const MAX_STALENESS_THRESHOLD_DAYS: u64 = 3650;
    if config.stale.staleness_threshold_days > MAX_STALENESS_THRESHOLD_DAYS {
        return Err(ConfigError::Validation(format!(
            "staleness_threshold_days must be <= {MAX_STALENESS_THRESHOLD_DAYS}"
        )));
    }

    const MAX_SINGLE_WEIGHT: f64 = 0.6;
    for (name, val) in [
        ("recency_weight", w.recency_weight),
        ("scope_risk_weight", w.scope_risk_weight),
        ("confidence_weight", w.confidence_weight),
        ("path_distance_weight", w.path_distance_weight),
        ("staleness_penalty_weight", w.staleness_penalty_weight),
    ] {
        if val > MAX_SINGLE_WEIGHT {
            return Err(ConfigError::Validation(format!(
                "scoring weight {name} must be <= {MAX_SINGLE_WEIGHT}, got {val}"
            )));
        }
    }

    if config.query.default_max_tokens == 0 {
        return Err(ConfigError::Validation(
            "default_max_tokens must be > 0".to_string(),
        ));
    }

    if config.llm.batch_size == 0 {
        return Err(ConfigError::Validation(
            "batch_size must be > 0".to_string(),
        ));
    }

    const MAX_BATCH_SIZE: u32 = 500;
    if config.llm.batch_size > MAX_BATCH_SIZE {
        return Err(ConfigError::Validation(format!(
            "batch_size must be <= {MAX_BATCH_SIZE}, got {}",
            config.llm.batch_size
        )));
    }

    const MAX_TOKEN_BUDGET: u32 = 128_000;
    if config.query.default_max_tokens > MAX_TOKEN_BUDGET {
        return Err(ConfigError::Validation(format!(
            "default_max_tokens must be <= {MAX_TOKEN_BUDGET}, got {}",
            config.query.default_max_tokens
        )));
    }

    // Validate base_url to prevent SSRF / credential theft via config.
    //
    // The previous implementation used a pure string prefix match, which
    // `http://localhost:8080@evil.com` slipped past: the url-crate parse
    // sees host=evil.com with userinfo=localhost:8080, so reqwest would
    // connect to evil.com and send the API key there.  We don't depend on
    // the url crate in lory-core, so parse the authority by hand, reject
    // anything containing '@' (userinfo is not a valid shape for an LLM
    // endpoint anyway), and check the host component directly.
    if let Some(ref url) = config.llm.base_url {
        validate_llm_base_url(url)?;
    }

    // Validate api_version contains only safe header characters.
    if let Some(ref ver) = config.llm.api_version
        && !ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(ConfigError::Validation(
            "llm.api_version must contain only alphanumeric characters, hyphens, and dots"
                .to_string(),
        ));
    }

    // Validate model string for control characters (fail-fast instead of at request time).
    if config.llm.model.is_empty()
        || config.llm.model.len() > 256
        || config.llm.model.chars().any(|c| c.is_control())
    {
        return Err(ConfigError::Validation(
            "llm.model must be 1-256 characters with no control characters".to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let config = LoryConfig::default();
        validate_config(&config).unwrap();
    }

    #[test]
    fn default_scoring_weights_sum_to_one() {
        let w = ScoringWeights::default();
        let sum = w.recency_weight
            + w.scope_risk_weight
            + w.confidence_weight
            + w.path_distance_weight
            + w.staleness_penalty_weight;
        assert!((sum - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn config_from_empty_toml_uses_defaults() {
        let config: LoryConfig = toml::from_str("").unwrap();
        assert_eq!(config.llm.model, DEFAULT_MODEL);
        assert_eq!(config.llm.batch_size, 10);
        assert_eq!(config.stale.staleness_threshold_days, 180);
    }

    #[test]
    fn config_from_partial_toml() {
        let toml = r#"
[llm]
model = "gpt-4"
batch_size = 5

[stale]
staleness_threshold_days = 90
"#;
        let config: LoryConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.llm.model, "gpt-4");
        assert_eq!(config.llm.batch_size, 5);
        assert_eq!(config.stale.staleness_threshold_days, 90);
        // Defaults for unspecified fields
        assert_eq!(config.stale.drift_threshold, 0.7);
    }

    #[test]
    fn config_validation_rejects_bad_weights() {
        let mut config = LoryConfig::default();
        config.scoring.recency_weight = 0.5;
        config.scoring.scope_risk_weight = 0.5;
        // Sum is now > 1.0
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_zero_batch_size() {
        let mut config = LoryConfig::default();
        config.llm.batch_size = 0;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_excessive_batch_size() {
        let mut config = LoryConfig::default();
        config.llm.batch_size = 501;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_accepts_max_batch_size() {
        let mut config = LoryConfig::default();
        config.llm.batch_size = 500;
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn config_validation_rejects_bad_drift_threshold() {
        let mut config = LoryConfig::default();
        config.stale.drift_threshold = 0.0;
        assert!(validate_config(&config).is_err());

        config.stale.drift_threshold = 1.5;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_negative_scoring_weight() {
        let mut config = LoryConfig::default();
        config.scoring.recency_weight = -0.1;
        // Rebalance so sum is still 1.0 — negative should still be rejected
        config.scoring.scope_risk_weight = 0.4;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_nan_scoring_weight() {
        let mut config = LoryConfig::default();
        config.scoring.recency_weight = f64::NAN;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_infinity_scoring_weight() {
        let mut config = LoryConfig::default();
        config.scoring.scope_risk_weight = f64::INFINITY;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_validation_rejects_nan_drift_threshold() {
        let mut config = LoryConfig::default();
        config.stale.drift_threshold = f64::NAN;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn load_config_returns_defaults_when_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = load_config(dir.path()).unwrap();
        assert_eq!(config.llm.model, DEFAULT_MODEL);
    }

    #[test]
    fn llm_config_debug_does_not_leak() {
        let config = LlmConfig::default();
        let debug = format!("{config:?}");
        assert!(debug.contains("model"));
        assert!(debug.contains("batch_size"));
    }

    #[test]
    fn stale_config_serde_roundtrip() {
        let config = StaleConfig {
            staleness_threshold_days: 90,
            drift_threshold: 0.5,
        };
        let json = serde_json::to_string(&config).unwrap();
        let parsed: StaleConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.staleness_threshold_days, 90);
        assert!((parsed.drift_threshold - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn scoring_weights_serde_roundtrip() {
        let weights = ScoringWeights::default();
        let json = serde_json::to_string(&weights).unwrap();
        let parsed: ScoringWeights = serde_json::from_str(&json).unwrap();
        assert!((parsed.recency_weight - 0.3).abs() < f64::EPSILON);
    }

    // ── base_url validation ──────────────────────────────────────────

    #[test]
    fn base_url_rejects_http_non_localhost() {
        let mut config = LoryConfig::default();
        config.llm.base_url = Some("http://evil.com".to_string());
        let err = validate_config(&config).unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation(_)),
            "expected Validation error, got: {err:?}"
        );
    }

    #[test]
    fn base_url_accepts_https() {
        let mut config = LoryConfig::default();
        config.llm.base_url = Some("https://api.example.com".to_string());
        assert!(
            validate_config(&config).is_ok(),
            "https base_url should be accepted"
        );
    }

    #[test]
    fn base_url_accepts_http_localhost_with_port() {
        let mut config = LoryConfig::default();
        config.llm.base_url = Some("http://localhost:8080".to_string());
        assert!(
            validate_config(&config).is_ok(),
            "http://localhost with port should be accepted"
        );
    }

    #[test]
    fn base_url_rejects_userinfo_pointing_at_external_host() {
        // Regression for AUD-SECURITY-U1NSRiB2: `http://localhost:8080@evil.com`
        // used to slip past the `starts_with("http://localhost:")` check, but
        // actually resolves (in reqwest / the url crate) to host=evil.com
        // with userinfo=localhost:8080 — sending the x-api-key header to
        // an attacker-controlled server.
        let err = validate_llm_base_url("http://localhost:8080@evil.com").unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation(_)),
            "userinfo URL must be rejected, got: {err:?}"
        );
    }

    #[test]
    fn base_url_rejects_userinfo_on_https_too() {
        let err = validate_llm_base_url("https://user:pass@api.example.com").unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)));
    }

    #[test]
    fn base_url_accepts_loopback_ipv4() {
        assert!(validate_llm_base_url("http://127.0.0.1:8080").is_ok());
    }

    #[test]
    fn base_url_rejects_missing_scheme() {
        assert!(validate_llm_base_url("api.example.com").is_err());
    }

    // ── model string validation ──────────────────────────────────────

    #[test]
    fn empty_model_string_rejected() {
        let mut config = LoryConfig::default();
        config.llm.model = String::new();
        let err = validate_config(&config).unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation(_)),
            "expected Validation error for empty model, got: {err:?}"
        );
    }
}
