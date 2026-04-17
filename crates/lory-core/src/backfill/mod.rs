//! Backfill engine — Layer C of the Lory protocol.
//!
//! Analyzes existing commits using LLM assistance to extract implicit decision
//! context and attach it as git notes (non-destructive).
//! See spec Section 6 (Layer C: Backfill Engine).

pub mod engine;
pub mod llm;
pub mod prompt;

/// Errors that can occur during backfill operations.
#[derive(Debug, thiserror::Error)]
pub enum BackfillError {
    #[error("git error: {0}")]
    Git(#[from] crate::git::GitError),

    #[error("index error: {0}")]
    Index(#[from] crate::index::IndexError),

    #[error("LLM API error (provider: {provider}, status: {status}): {message}")]
    Llm {
        provider: String,
        status: u16,
        message: String,
        retryable: bool,
    },

    #[error("rate limit exceeded")]
    RateLimited,

    #[error("failed to parse LLM response for {context}: {message}")]
    Parse { context: String, message: String },

    /// A `tokio::spawn_blocking` task failed to join. Storing the
    /// `JoinError` directly (rather than `.to_string()`-ing it) preserves
    /// the `is_panic()` / `is_cancelled()` distinction so operators can
    /// tell a backfill bug (panic in the spawned closure) from a normal
    /// task cancellation.
    #[error("background task failed ({context}): {source}")]
    TaskJoin {
        context: &'static str,
        #[source]
        source: tokio::task::JoinError,
    },

    /// Failure creating or driving the async runtime used by the CLI
    /// `backfill` command. Previously routed through `Parse { context:
    /// "runtime", … }` so the Display output read "failed to parse LLM
    /// response for runtime: …" — misleading log output and
    /// impossible to distinguish from real LLM-response parse errors
    /// for operators (lory-7ozq).
    #[error("async runtime error ({context}): {source}")]
    Runtime {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },
}
