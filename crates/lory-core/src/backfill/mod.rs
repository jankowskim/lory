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

    #[error("background task failed ({context}): {message}")]
    TaskJoin { context: String, message: String },
}
