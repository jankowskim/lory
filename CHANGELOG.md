# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

### Added
- Structured decision records from git commit trailers
- CLI commands: context, constraints, rejected, directives, coverage, stale, review, commit, validate, backfill, doctor, export, preflight, completions
- MCP server (lory-mcp) with 9 tools for AI agent integration
- SQLite index for fast querying with `record_query_methods!` macro
- LLM-powered backfill engine (Anthropic + OpenAI)
- Git notes support for non-destructive annotation
- Relationship trailers: `Related`, `Supersedes`, `Contradicts`, `Duplicates`
- Shared compact formatters in lory-core for stale findings and coverage reports
- Pre-PR preflight command combining validate, stale, coverage, and review
- Export command for JSONL/human-readable decision context output

### Changed
- Stale detection skips atoms without decision content (constraints, rejections, or directives) to eliminate false positives from pre-trailer commits
- Stale CLI output now labels findings by record kind (Constraint/Rejection/Directive/Decision) instead of always saying "Constraint"
- Trailer parser tolerates blank lines between trailer groups, fixing parsing of commits where Lory trailers are separated from `Co-Authored-By` by a blank line
- Stale scoring functions (`time_based_score`, `contradiction_score`) narrowed from `pub` to `pub(crate)`; `code_drift_score` moved to `#[cfg(test)]`
- `code_drift_ratio` decomposed into `resolve_commit_tree` and `count_lines_in_tree` helpers
- Query builder duplication in `index/store.rs` eliminated via `record_query_methods!` macro (9 methods to 3 invocations)
- Stale/coverage compact formatters moved from lory-mcp to lory-core::output

### Security
- Input sanitization (ANSI, BiDi, C0/C1, null bytes, zero-width characters)
- Trailer injection prevention via blank line collapsing
- XML escape in backfill prompts
- cargo-deny policy enforcement
- SSRF prevention: config `base_url` must be HTTPS or localhost
- Header injection prevention: `api_version` restricted to alphanumeric, hyphens, dots
- TLS 1.2 minimum enforced on LLM API clients
- Path traversal and absolute path rejection in commit operations
- Git ref validation against injection patterns (`@{`, `:/`)
