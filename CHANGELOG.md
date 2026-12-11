# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

## [v0.2.0] — 2026-12-11

### Changed
- MSRV raised from 1.88 to 1.89 (required by rusqlite 0.41+, which carries the SQLite fix below)
- `lory-mcp` upgraded from rmcp 1.3 to rmcp 3.13
- `lory-mcp` now reports malformed tool arguments (e.g. an unknown `confidence` value) as an in-band tool error (`isError: true`) instead of a JSON-RPC error, so the calling model can see and correct them
- Dates and timestamps use jiff instead of chrono. `lory-core` public types that carried `chrono::DateTime<Utc>` / `chrono::NaiveDate` (e.g. `LoryAtom::timestamp`, `QueryOpts::since`, `date::parse_since`, `date::parse_date`) now carry `jiff::Timestamp` / `jiff::civil::Date`, re-exported from the new `lory_core::time` module. Every timestamp string lory writes (`index.db`, JSON/JSONL, text output) is unchanged, and existing index databases are read as before
- `lory constraints`, `rejected` and `directives` with `--format json` print `{"path": "...", "<list>": []}` when nothing matches, instead of a bare `[]`. With results they always printed that object, so `jq .constraints` and similar consumers failed exactly on the empty case. Human and compact output are unchanged, and `lory context` and `lory stale` still print an array
- `--since` no longer accepts ISO 8601 expanded years with a sign and more than four digits (e.g. `+002024-03-15`). `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS` and the natural-language forms are unchanged

### Fixed
- `[index] auto_init = false` in `.lory/config.toml` had no effect: the first command still created `.lory/index.db` and scanned the whole history. Now commands that read the index exit with code 2 and an error saying to run `lory init` until it has completed a scan, and create nothing. The MCP server does not start then either. `--no-index` is unaffected. `lory backfill` no longer creates the index, and it now leaves an existing one alone with `auto_sync = false`, as queries do
- `lory review`, the review step of `lory preflight` and the MCP `lory_review` tool checked a branch's diff against the decisions recorded in that same branch. A commit's own `Rejected:` alternative or `Constraint:` showed up as a violation whenever its diff repeated the words, for example in a TODO naming the deferred approach, and its own directives showed up as warnings. Records from the commits being reviewed are now skipped. On this repository's last nine commits, violations dropped from 150 to 65. `--staged` reviews are unchanged
- The MCP server synced the index only when it started. Commits made during a session, including those created through `lory_commit`, as well as amends, rebases and lory notes, stayed invisible to `lory_context`, `lory_constraints` and the other query tools until the server restarted. It now syncs before every tool call that reads the index, like the CLI does before every command. When nothing changed this adds well under a millisecond per call
- `[index] auto_sync = false` in `.lory/config.toml` had no effect: every command synced the index anyway. With it set, commands now read the index as of the last `lory init` and no longer sync it. The index is still built on first use, and an interrupted scan is still redone. The MCP server honours the setting too
- Git notes written after the persistent index was built never reached it. `lory backfill` writes its results as notes in `refs/notes/lory` without moving HEAD, so the sync it runs afterwards saw nothing to do: `lory context`, `constraints`, `rejected`, `review` and the other index-backed commands did not show backfilled decisions until `lory init --rebuild`, and changed or removed notes kept their old content. The index now records where `refs/notes/lory` points and, when the ref moves, reads the commits whose note was added, changed or removed again. Existing indexes are rebuilt once on first use. An older lory that syncs the same index afterwards makes the next sync rebuild it again, so mixing versions no longer leaves stale atoms behind
- The persistent index (`.lory/index.db`) kept atoms of commits that HEAD no longer reaches. After `git commit --amend`, a rebase, a reset or a branch switch, `lory context`, `constraints`, `rejected`, `directives`, `review` and `stale` kept reporting decisions from the replaced commits until the index was deleted by hand. Incremental sync now also deletes the atoms of commits that left HEAD's history, so the index matches `--no-index`. Existing indexes are rebuilt once on first use, which takes about a second on a repository of a few hundred annotated commits
- `lory review`, the review step of `lory preflight` and the MCP `lory_review` tool listed at most 50 findings without saying that more existed, and `violation_count` / `warning_count` counted only the listed ones. The counts now cover every finding, the report has a new `total_findings` field, human output says `Review: 50 of N findings shown` and ends with `... M more findings not shown`, compact output (and so MCP) appends `(showing 50 of N)`, and JSON adds `"truncated": {"findings": {"shown": 50, "total": N}}`. Exit codes are unchanged: violations sort first, so a review with any violation always listed at least one
- `--format json` output of `lory constraints`, `rejected`, `directives`, `coverage` and `review` became invalid JSON once it exceeded the token budget (default 4000 tokens): the text was cut mid-document and a notice appended. JSON now drops trailing list entries instead and reports each cut in a `truncated` field (`{"<list>": {"shown": n, "total": m}}`); output within budget is unchanged. MCP tools were not affected
- `lory review`, the review step of `lory preflight` and the MCP `lory_review` tool returned a random subset of findings once a diff produced more than 50. The cap was applied while files were visited in hash order, before sorting, so warnings from early files could crowd out violations from later ones. The same diff could pass preflight on one run and fail it on the next. Findings are now sorted first and capped afterwards, so violations always come first and the output is byte-identical across runs
- `lory stale --older-than-days` with a very large value (e.g. `4000000000`) panicked with a date overflow; it now reports no findings, since no commit is older than the earliest representable date

### Security
- Bundled SQLite updated via rusqlite 0.43 / libsqlite3-sys 0.40 (RUSTSEC-2026-0459, uninitialized page-cache read with crafted `-wal` files)
- rmcp 3.13 fixes RUSTSEC-2026-0189 and RUSTSEC-2026-0462 (`lory-mcp` uses stdio only and was not exposed to the HTTP-client issue)
- Lockfile refresh resolves 21 further advisories in transitive dependencies (quinn-proto, quinn-udp, rustls, rustls-webpki, serde_json, url, libz-sys, webpki-root-certs)
- git2 upgraded to 0.21, clearing RUSTSEC-2026-0183 and RUSTSEC-2026-0184 (unsound `Remote::list` and buffer-blame signatures; lory calls neither API)
- chrono removed from the dependency tree (RUSTSEC-2026-0543, unmaintained), including rmcp's optional `chrono` feature; the temporary `deny.toml` ignore is gone

## [v0.1.1] — 2026-04-17

### Added
- Global `--quiet` flag on the `lory` CLI
- `lory-mcp` honors `RUST_LOG` alongside `LORY_LOG`; `tracing` subscriber installed at startup
- Backfill detects TTY for richer interactive output
- `Cargo.toml` workspace `version` is the single source of truth (bumped from 0.1.0)
- `CONTRIBUTING.md` documents the rebase-only merge strategy and per-commit lory-trailer requirement

### Changed
- Interactive `lory commit` prompts now write to stderr; the resulting commit SHA is the only thing on stdout (script-friendly)
- CI workflow is gated on `doctor`, `stale`, and `preflight` findings with consistent exit codes
- `tested` and `not_tested` trailer values are now deduplicated alongside `constraints`, `rejected`, and `directives`
- `lory export --format compact` is now respected (previously fell through silently)
- Review findings have a deterministic tiebreak sort for byte-stable output
- `format_human_atom` renamed for clarity; trailer-emission paths unified on a shared builder/`apply_trailers`
- Empty-repo walks return `Ok(empty)` rather than either-or behavior
- `NO_COLOR` scaffolding added across terminal output

### Fixed
- CI `rustfmt` drift and `clippy::unnecessary_sort_by` lint in stale detector
- Midnight-UTC race in date-parsing tests (now uses an injected `today` anchor)
- `doctor` no longer swallows `.gitignore` read failures
- Backfill retry preserves the original error and widens the transient-error classification
- `git2` error source is preserved across ten commit-lookup sites instead of collapsing to `CommitNotFound`
- `lory commit --from-json` rejects unknown fields
- Several CLI tests pinned to fixture repos to complete the CWD-hygiene audit

### Security
- Tightened trailer sanitization, SQL guard, MCP field caps, and credential redaction patterns
- u64 cast hardening; saturating arithmetic in stale-warn context

### Removed
- `LoryError::Io` escape-hatch variant (absorbed into `ExportFormatError`)
- Unused `impl From<()> for CommandOutcome`

## [v0.1.0] — 2026-04-10

### Added
- `since` parameter on `lory_constraints`, `lory_rejected`, and `lory_directives` MCP tools for time-scoped queries
- `lory_preflight` and `lory_export` MCP tools (11 tools total)

### Fixed
- Supersession detection now uses prefix matching for short commit hashes
- `PreflightReport::passed()` no longer returns true when all checks error
- Preflight stale check uses user config instead of defaults
- `is_gitignore_covered` now recognizes all patterns from `covers_lory_index_db`
- `drop_and_rebuild` recreates `content_hash` indices that were missing from schema
- Contradiction detection threshold lowered from 8 to 3 keywords

### Changed
- Release workflow now runs CI quality gates before building
- CI now tests against declared MSRV 1.88
- `cross` installation pinned to v0.2.5 in release workflow
- AGENTS.md corrected: CLI uses LoryError, not anyhow
- SECURITY.md updated: email contact references GitHub profile
- AGENT_GUIDE.md updated: CLAUDE.md uses self-contained instructions

## [v0.0.1] — 2026-04-08

### Added
- `lory init` generates `CLAUDE.md` with self-contained lory instructions for Claude Code
- `lory init --cursorrules` uses `# lory:begin`/`# lory:end` markers for idempotent re-init
- `max_tokens=0` validation in MCP `lory_context` tool
- Credential redaction in LLM error sanitization (`sk-`, `Bearer`, `api_key` patterns)
- Composite index on `atom_files` for faster queries
- Structured decision records from git commit trailers
- CLI commands: context, constraints, rejected, directives, coverage, stale, review, commit, validate, backfill, doctor, export, preflight, completions
- MCP server (lory-mcp) with 11 tools for AI agent integration
- SQLite index for fast querying with `record_query_methods!` macro
- LLM-powered backfill engine (Anthropic + OpenAI)
- Git notes support for non-destructive annotation
- Relationship trailers: `Related`, `Supersedes`, `Contradicts`, `Duplicates`
- Shared compact formatters in lory-core for stale findings and coverage reports
- Pre-PR preflight command combining validate, stale, coverage, and review
- Export command for JSONL/human-readable decision context output

### Changed
- CLI exit codes standardized: 0=success, 1=validation/review found issues, 2=unexpected error
- `--older-than` renamed to `--older-than-days` (backward-compatible alias retained)
- Batch atom loading (8 queries total instead of 8N) for improved performance
- `StaleFinding` uses borrowed references instead of cloning atoms
- Single-path query methods (`constraints`, `rejected`, `directives`) now delegate to batch variants
- Backfill skips commits with unavailable diffs instead of substituting empty string
- `message_to_atom` refactored into helper functions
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

[Unreleased]: https://github.com/jankowskim/lory/compare/v0.2.0...HEAD
[v0.2.0]: https://github.com/jankowskim/lory/compare/v0.1.1...v0.2.0
[v0.1.1]: https://github.com/jankowskim/lory/compare/v0.1.0...v0.1.1
[v0.1.0]: https://github.com/jankowskim/lory/compare/v0.0.1...v0.1.0
[v0.0.1]: https://github.com/jankowskim/lory/releases/tag/v0.0.1
