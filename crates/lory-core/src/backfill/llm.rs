//! LLM API abstraction for the backfill engine.
//!
//! Provides a trait-based interface for calling LLM APIs to analyze commits
//! and extract decision context. Supports multiple providers.
//! See spec Section 6 (Layer C: Backfill Engine).

use std::fmt;
use std::time::Duration;

use crate::atom::LoryAtom;

use super::prompt;

/// Anthropic API version header value.
const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Trait for LLM providers used by the backfill engine.
///
/// Implementations handle API authentication, request formatting,
/// and response parsing for a specific LLM provider.
#[trait_variant::make(Send)]
pub trait LlmProvider: Sync {
    /// Analyze a commit and extract structured decision context.
    ///
    /// Takes the commit metadata and diff, sends it to the LLM,
    /// and returns a parsed LoryAtom. See spec Section 6.3 for the prompt.
    async fn analyze_commit(
        &self,
        commit_hash: &str,
        message: &str,
        diff: &str,
        timestamp: &str,
        author: &str,
    ) -> Result<LoryAtom, super::BackfillError>;
}

/// Build the shared `reqwest::Client` used by all LLM providers.
///
/// Configures identical timeouts and TLS settings regardless of provider.
fn build_llm_client(provider: &str) -> Result<reqwest::Client, super::BackfillError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .build()
        .map_err(|e| super::BackfillError::Llm {
            provider: provider.to_string(),
            status: 0,
            message: format!("failed to build HTTP client: {e}"),
            retryable: false,
        })
}

/// Map a `reqwest` send error to `BackfillError`, marking transient
/// network failures as retryable.
///
/// Timeouts, TCP connect failures (refused / DNS / TLS handshake), and
/// in-flight request errors all fall into the same bucket as 429s from
/// the retry-policy's point of view: the next attempt may well succeed.
/// Previously only `is_timeout` was marked retryable, so a transient
/// DNS blip during backfill gave up on the first commit (lory-mk1i).
fn map_send_error(e: reqwest::Error, provider: &str) -> super::BackfillError {
    let retryable = e.is_timeout() || e.is_connect() || e.is_request();
    let message = if e.is_timeout() {
        "request timed out".to_string()
    } else {
        format!("request failed: {e}")
    };
    super::BackfillError::Llm {
        provider: provider.to_string(),
        status: 0,
        message,
        retryable,
    }
}

/// Handle an LLM HTTP response: check for rate limiting, error status, and parse JSON.
///
/// Returns the parsed JSON body on success.
async fn handle_llm_response(
    response: reqwest::Response,
    provider: &str,
) -> Result<serde_json::Value, super::BackfillError> {
    let status = response.status().as_u16();
    if status == 429 {
        return Err(super::BackfillError::RateLimited);
    }
    if !response.status().is_success() {
        let bytes = response.bytes().await.unwrap_or_default();
        let limited = &bytes[..bytes.len().min(512)];
        let error_text = sanitize_error_body(&String::from_utf8_lossy(limited));
        return Err(super::BackfillError::Llm {
            provider: provider.to_string(),
            status,
            message: error_text,
            retryable: status >= 500,
        });
    }

    response
        .json()
        .await
        .map_err(|e| super::BackfillError::Llm {
            provider: provider.to_string(),
            status: 0,
            message: format!("failed to parse response JSON: {e}"),
            retryable: false,
        })
}

/// Validate a model identifier: non-empty, max 256 chars, no control characters.
fn validate_model(model: &str, provider: &str) -> Result<(), super::BackfillError> {
    if model.is_empty() || model.len() > 256 || model.chars().any(|c| c.is_control()) {
        return Err(super::BackfillError::Llm {
            provider: provider.to_string(),
            status: 0,
            message: "invalid model identifier: must be at most 256 characters with no control characters".to_string(),
            retryable: false,
        });
    }
    Ok(())
}

/// Validate an LLM base URL at the client construction boundary.
///
/// The SSRF check in `config::validate_llm_base_url` only runs when the
/// URL comes from `config.toml`. Code paths that construct an LLM client
/// directly (other internal callers, and future library consumers)
/// otherwise bypass that validation entirely. Defense-in-depth means
/// running the same validator here too.
fn validate_base_url(url: &str, provider: &str) -> Result<(), super::BackfillError> {
    crate::config::validate_llm_base_url(url).map_err(|e| super::BackfillError::Llm {
        provider: provider.to_string(),
        status: 0,
        message: format!("invalid base_url: {e}"),
        retryable: false,
    })
}

/// Anthropic Messages API client (primary provider).
///
/// Uses the `https://api.anthropic.com/v1/messages` endpoint.
/// API key is loaded from the `ANTHROPIC_API_KEY` environment variable.
pub struct AnthropicClient {
    client: reqwest::Client,
    model: String,
    api_key: String,
    api_version: String,
    base_url: String,
}

/// Default Anthropic API base URL.
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

impl fmt::Debug for AnthropicClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicClient")
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .field("api_version", &self.api_version)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl AnthropicClient {
    /// Create a new client reading `ANTHROPIC_API_KEY` from the environment.
    ///
    /// `api_version` overrides the Anthropic API version header (lory-c400).
    /// `base_url` overrides the default API base URL (lory-6rlf).
    pub fn from_env(
        model: &str,
        api_version: Option<&str>,
        base_url: Option<&str>,
    ) -> Result<Self, super::BackfillError> {
        validate_model(model, "anthropic")?;
        if let Some(u) = base_url {
            validate_base_url(u, "anthropic")?;
        }

        let api_key =
            std::env::var("ANTHROPIC_API_KEY").map_err(|_| super::BackfillError::Llm {
                provider: "anthropic".to_string(),
                status: 0,
                message: "ANTHROPIC_API_KEY environment variable not set".to_string(),
                retryable: false,
            })?;

        let client = build_llm_client("anthropic")?;

        Ok(Self {
            client,
            model: model.to_string(),
            api_key,
            api_version: api_version.unwrap_or(ANTHROPIC_API_VERSION).to_string(),
            base_url: base_url.unwrap_or(ANTHROPIC_BASE_URL).to_string(),
        })
    }
}

impl LlmProvider for AnthropicClient {
    async fn analyze_commit(
        &self,
        commit_hash: &str,
        message: &str,
        diff: &str,
        timestamp: &str,
        author: &str,
    ) -> Result<LoryAtom, super::BackfillError> {
        let user_message =
            prompt::format_user_message(commit_hash, timestamp, author, message, diff);

        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": 2048,
            "system": prompt::BACKFILL_SYSTEM_PROMPT,
            "messages": [{"role": "user", "content": user_message}]
        });

        let url = format!("{}/v1/messages", self.base_url);
        let response = self
            .client
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", &self.api_version)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| map_send_error(e, "anthropic"))?;

        let json = handle_llm_response(response, "anthropic").await?;

        let text =
            json["content"][0]["text"]
                .as_str()
                .ok_or_else(|| super::BackfillError::Parse {
                    context: commit_hash.to_string(),
                    message: "missing content[0].text in Anthropic response".to_string(),
                })?;

        parse_response_to_atom(commit_hash, message, timestamp, author, text)
    }
}

/// `OpenAI` Chat Completions API client (secondary provider).
///
/// Uses the `https://api.openai.com/v1/chat/completions` endpoint.
/// API key is loaded from the `OPENAI_API_KEY` environment variable.
/// Default OpenAI API base URL.
const OPENAI_BASE_URL: &str = "https://api.openai.com";

pub struct OpenAIClient {
    client: reqwest::Client,
    model: String,
    api_key: String,
    base_url: String,
}

impl fmt::Debug for OpenAIClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAIClient")
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl OpenAIClient {
    /// Create a new client reading `OPENAI_API_KEY` from the environment.
    ///
    /// `base_url` overrides the default API base URL (lory-6rlf).
    pub fn from_env(model: &str, base_url: Option<&str>) -> Result<Self, super::BackfillError> {
        validate_model(model, "openai")?;
        if let Some(u) = base_url {
            validate_base_url(u, "openai")?;
        }

        let api_key = std::env::var("OPENAI_API_KEY").map_err(|_| super::BackfillError::Llm {
            provider: "openai".to_string(),
            status: 0,
            message: "OPENAI_API_KEY environment variable not set".to_string(),
            retryable: false,
        })?;

        let client = build_llm_client("openai")?;

        Ok(Self {
            client,
            model: model.to_string(),
            api_key,
            base_url: base_url.unwrap_or(OPENAI_BASE_URL).to_string(),
        })
    }
}

impl LlmProvider for OpenAIClient {
    async fn analyze_commit(
        &self,
        commit_hash: &str,
        message: &str,
        diff: &str,
        timestamp: &str,
        author: &str,
    ) -> Result<LoryAtom, super::BackfillError> {
        let user_message =
            prompt::format_user_message(commit_hash, timestamp, author, message, diff);

        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": 2048,
            "messages": [
                {"role": "system", "content": prompt::BACKFILL_SYSTEM_PROMPT},
                {"role": "user", "content": user_message},
            ]
        });

        let url = format!("{}/v1/chat/completions", self.base_url);
        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| map_send_error(e, "openai"))?;

        let json = handle_llm_response(response, "openai").await?;

        let text = json["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| super::BackfillError::Parse {
                context: commit_hash.to_string(),
                message: "missing choices[0].message.content in OpenAI response".to_string(),
            })?;

        parse_response_to_atom(commit_hash, message, timestamp, author, text)
    }
}

/// Sanitize API error response bodies to prevent information leakage.
///
/// Truncates to a reasonable length and removes anything that looks like
/// it could contain credentials or internal details.
fn sanitize_error_body(body: &str) -> String {
    const MAX_ERROR_LEN: usize = 200;

    // Redact common credential patterns that may be echoed back in error
    // responses. The substring list covers the canonical Anthropic /
    // OpenAI / generic forms plus the underscore variant `sk_` (some
    // self-hosted providers rewrite the prefix) and a lowercase
    // `x-api-key` header fragment. lory-ivm1 widened the original set
    // (`sk-`, `Bearer `, `api_key`) to catch more defensive patterns.
    // We deliberately stay conservative — false positives only cost a
    // redacted error string; false negatives could leak credentials.
    let lower_body = body.to_ascii_lowercase();
    let credential_markers = [
        "sk-",
        "sk_",
        "bearer ",
        "api_key",
        "api-key",
        "x-api-key",
    ];
    if credential_markers.iter().any(|m| lower_body.contains(m)) {
        return "[error details redacted — may contain credentials]".to_string();
    }

    if body.len() <= MAX_ERROR_LEN {
        body.to_string()
    } else {
        // Find a char boundary at or before MAX_ERROR_LEN to avoid slicing mid-character
        let mut boundary = MAX_ERROR_LEN;
        while boundary > 0 && !body.is_char_boundary(boundary) {
            boundary -= 1;
        }
        format!("{}... [truncated]", &body[..boundary])
    }
}

/// Shared helper: parse raw LLM response text into a LoryAtom.
fn parse_response_to_atom(
    commit_hash: &str,
    message: &str,
    timestamp: &str,
    author: &str,
    response_text: &str,
) -> Result<LoryAtom, super::BackfillError> {
    let trailers = prompt::parse_llm_response(response_text);

    // Returning BackfillError::Parse here is the loud fix for the UNIX_EPOCH /
    // Utc::now() fallback: Utc::now() looks plausible for fresh commits but
    // is silently wrong for historical backfill runs — the atom would get
    // today's timestamp instead of the commit's, permanently corrupting
    // recency scoring and stale detection for every backfilled commit.
    // Fail the candidate instead of writing a plausible-but-wrong git note.
    let ts = chrono::DateTime::parse_from_rfc3339(timestamp)
        .map_err(|e| {
            tracing::warn!(
                commit = %commit_hash,
                timestamp = %timestamp,
                error = %e,
                "backfill: commit timestamp is not valid RFC 3339; skipping candidate",
            );
            super::BackfillError::Parse {
                context: commit_hash.to_string(),
                message: format!("invalid RFC 3339 timestamp {timestamp:?}: {e}"),
            }
        })?
        .with_timezone(&chrono::Utc);

    let author_parts: Vec<&str> = author.splitn(2, " <").collect();
    let author_struct = crate::atom::Author {
        name: author_parts.first().unwrap_or(&"").to_string(),
        email: author_parts
            .get(1)
            .map_or("", |e| e.trim_end_matches('>'))
            .to_string(),
    };

    prompt::trailers_to_atom(commit_hash, ts, author_struct, vec![], message, &trailers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_client_from_env_missing_key() {
        // Only assert error when we know the env var is absent.
        // Skip if the env var happens to be set (e.g. in CI).
        if std::env::var("ANTHROPIC_API_KEY").is_ok() {
            return; // Cannot test missing-key path when key is present
        }
        let result = AnthropicClient::from_env("claude-sonnet-4-6", None, None);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn openai_client_from_env_missing_key() {
        if std::env::var("OPENAI_API_KEY").is_ok() {
            return;
        }
        let result = OpenAIClient::from_env("gpt-5.4", None);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn anthropic_client_debug_redacts_key() {
        // Construct directly to avoid env var races between parallel tests.
        let client = AnthropicClient {
            client: reqwest::Client::new(),
            model: "test-model".to_string(),
            api_key: "sk-secret-key-12345".to_string(),
            api_version: "2023-06-01".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
        };
        let debug = format!("{client:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("sk-secret-key-12345"));
    }

    #[test]
    fn openai_client_debug_redacts_key() {
        let client = OpenAIClient {
            client: reqwest::Client::new(),
            model: "test-model".to_string(),
            api_key: "sk-openai-secret-99999".to_string(),
            base_url: "https://api.openai.com".to_string(),
        };
        let debug = format!("{client:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("sk-openai-secret-99999"));
    }

    #[test]
    fn sanitize_error_body_short_unchanged() {
        let short = "Bad request: invalid model";
        let result = sanitize_error_body(short);
        assert_eq!(result, short);
    }

    #[test]
    fn sanitize_error_body_long_truncated() {
        let long = "x".repeat(300);
        let result = sanitize_error_body(&long);
        assert!(result.ends_with("... [truncated]"));
        // The prefix before the suffix should be exactly 200 chars
        let prefix = result.strip_suffix("... [truncated]").unwrap();
        assert_eq!(prefix.len(), 200);
    }

    #[test]
    fn sanitize_error_body_multibyte_boundary() {
        // Build a string where the 200-byte boundary falls inside a multibyte char.
        // 'é' is 2 bytes in UTF-8. Fill 199 ASCII bytes then add 'é' (bytes 199..201).
        let mut input = "a".repeat(199);
        input.push('é');
        input.push_str(&"b".repeat(50));
        assert!(input.len() > 200);

        let result = sanitize_error_body(&input);
        // Must not panic and must be valid UTF-8 (String guarantees that).
        assert!(result.ends_with("... [truncated]"));
        let prefix = result.strip_suffix("... [truncated]").unwrap();
        // Boundary should back up to 199 (before the multibyte char)
        assert_eq!(prefix.len(), 199);
    }

    #[test]
    fn sanitize_error_body_redacts_credentials() {
        let with_sk = "Invalid key: sk-ant-12345 is expired";
        assert_eq!(
            sanitize_error_body(with_sk),
            "[error details redacted — may contain credentials]"
        );
        let with_bearer = "Unauthorized: Bearer eyJhbGci... is invalid";
        assert_eq!(
            sanitize_error_body(with_bearer),
            "[error details redacted — may contain credentials]"
        );
        let with_api_key = "Error: api_key is required";
        assert_eq!(
            sanitize_error_body(with_api_key),
            "[error details redacted — may contain credentials]"
        );
    }

    #[test]
    fn test_validate_model_accepts_valid_model() {
        assert!(validate_model("claude-3-opus-20240229", "anthropic").is_ok());
        assert!(validate_model("gpt-4", "openai").is_ok());
    }

    #[test]
    fn test_validate_model_rejects_control_chars() {
        let result = validate_model("claude\x00-3", "anthropic");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("invalid model identifier"));
    }

    #[test]
    fn test_validate_model_rejects_too_long() {
        let long_model = "a".repeat(257);
        let result = validate_model(&long_model, "openai");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("invalid model identifier"));
    }
}
