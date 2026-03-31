//! Query engine — path-scoped queries with relevance scoring and token budgets.
//!
//! Implements the core query logic that powers both the CLI and MCP server.
//! See spec Section 7 (Layer D: Agent Adapter) and Section 11 (Relevance Scoring).
//!
//! # Architecture
//!
//! ```text
//! QueryEngine (engine.rs)
//!   ├── IndexStore::query_by_path()       — retrieve matching atoms
//!   ├── scoring::score_atom()             — rank by relevance (§11)
//!   └── budget::trim_to_budget()          — fit within token budget (§7.2)
//! ```
//!
//! # Submodules
//!
//! - [`engine`] — [`QueryEngine`](engine::QueryEngine) struct and query result types
//! - [`scoring`] — Relevance scoring formula and component calculations
//! - [`budget`] — Token estimation and budget trimming

pub mod budget;
pub mod compact;
pub mod engine;
pub mod scoring;

/// Output format for query results. See spec Section 7.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable text (default)
    Human,
    /// Structured JSON
    Json,
    /// Minimal, high-density text optimized for agent context windows
    Compact,
}
