//! # lory-core
//!
//! Core library for the Lory project. Contains all business logic for reading,
//! indexing, querying, and authoring structured decision records from git commits.
//!
//! See `docs/lory-spec.md` for the full specification.
//!
//! ## Modules
//!
//! - [`atom`] — LoryAtom data model (the fundamental unit of decision knowledge)
//! - [`trailer`] — Git trailer parsing and formatting (Layer A: Git Trailer Protocol)
//! - [`git`] — Git repository access: reading commits/trailers/notes and writing commits
//! - [`index`] — SQLite-backed local index (Layer B: Local Index)
//! - [`query`] — Path-scoped queries, relevance scoring, and token budget management
//! - [`author`] — Commit message builder for Lory-enriched commits
//! - [`review`] — Diff review engine for constraint enforcement
//! - [`stale`] — Stale detection heuristics (Section 10 of spec)
//! - [`backfill`] — LLM-powered backfill engine (Layer C: Backfill Engine)
//! - [`config`] — Configuration loading and defaults
//! - [`output`] — Output formatting and sanitization
//! - [`date`] — Date parsing for `--since` and `--older-than-days` flags
//! - [`export`] — JSONL and human-readable export formatting
//! - [`init`] — Repository initialization (manifest, AGENTS.md, CLAUDE.md)
//! - [`preflight`] — Combined pre-PR quality gate

#![allow(clippy::missing_errors_doc)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::module_name_repetitions)]

pub mod atom;
pub mod author;
#[cfg(feature = "backfill")]
pub mod backfill;
pub mod config;
pub mod date;
pub mod export;
pub mod git;
pub mod index;
pub mod init;
pub mod output;
pub mod preflight;
pub mod query;
pub mod review;
pub mod stale;
#[cfg(test)]
pub(crate) mod test_fixtures;
pub(crate) mod text;
pub mod trailer;

/// Re-export the core data types for convenience.
pub use atom::{
    AtomSource, Author, Confidence, LoryAtom, Rejection, Relationship, RelationshipKind,
    Reversibility, ScopeRisk,
};

/// Unified error type for all lory-core operations.
///
/// Provides `#[from]` conversions from all sub-error types so CLI/MCP
/// callers can use `?` without manual mapping.
#[derive(Debug, thiserror::Error)]
pub enum LoryError {
    #[error(transparent)]
    Git(#[from] git::GitError),

    #[error(transparent)]
    Index(#[from] index::IndexError),

    #[error(transparent)]
    CommitBuilder(#[from] author::builder::CommitBuilderError),

    #[error(transparent)]
    Commit(#[from] author::commit::CommitError),

    #[error(transparent)]
    Config(#[from] config::ConfigError),

    #[cfg(feature = "backfill")]
    #[error(transparent)]
    Backfill(#[from] backfill::BackfillError),

    #[error(transparent)]
    Date(#[from] date::DateError),

    /// Initialization-time failures (custom trailer parsing, reading
    /// CLAUDE.md / AGENTS.md / .cursorrules / .gitignore during `lory
    /// init`). Carries a structured [`init::InitError`] so callers can
    /// match on the specific failure mode.
    #[error(transparent)]
    Init(#[from] init::InitError),

    /// Export-time failures — currently a JSON serialization error
    /// while formatting an atom for the JSONL output. Preserves the
    /// offending commit hash via [`export::ExportFormatError`].
    #[error(transparent)]
    Export(#[from] export::ExportFormatError),

    /// Ad-hoc I/O failure at the CLI/adapter boundary that isn't
    /// covered by a richer sub-error type (e.g. writing to stdout for
    /// the export command). `context` is a short static label
    /// describing the operation; `source` is the underlying
    /// `std::io::Error`. Prefer extending a sub-error type before
    /// adding a new call site here.
    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },
}
