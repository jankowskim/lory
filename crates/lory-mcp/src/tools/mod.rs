//! MCP tool definitions — maps MCP tool calls to lory-core operations.
//!
//! The `LoryServer` struct holds shared state and implements `ServerHandler`
//! via the `#[tool_router]` and `#[tool_handler]` macros from rmcp.
//!
//! 11 tools across 4 sub-modules plus inline definitions:
//! - `query` — `lory_context`, `lory_constraints`, `lory_rejected`, `lory_directives`
//! - `analysis` — `lory_stale`, `lory_coverage`
//! - `author` — `lory_commit`, `lory_validate`
//! - `review` — `lory_review`
//! - inline — `lory_preflight`, `lory_export`
//!
//! See spec Section 9 (MCP Server Interface).
//!
//! # Production deployment notes
//!
//! - **Error messages**: Git errors are forwarded to MCP clients via
//!   `format!("git error: {e}")`. For public-facing deployments, consider
//!   sanitizing these to prevent leaking internal paths.
//! - **Rate limiting**: `lory_commit` has a per-session sliding-window
//!   rate limit (default 20 commits/minute, configured via
//!   `mcp.commit_rate_limit_per_minute` in `.lory/config.toml`). Other
//!   tools are read-only and unlimited. For public deployments, apply
//!   additional limits at the transport/proxy layer as defense in depth.
//! - **TOCTOU**: Database initialization has a minor TOCTOU between
//!   `create_dir_all` and `Connection::open` (acceptable for single-user).
//! - **Error semantics**: `lory_preflight` returns `CallToolResult::error()`
//!   (tool-level error) rather than `McpError` (protocol-level error). This
//!   is intentional per rmcp semantics — the tool ran successfully but found
//!   issues, vs the server itself failing.
//! - **Return type semantics**: `head_commit_hash` returns `Result<Option<>>`
//!   (empty repo is Ok(None)), while `walk_all` returns empty Vec. Both are
//!   valid patterns — the distinction reflects whether emptiness is expected.

pub mod analysis;
pub mod author;
pub mod params;
pub mod query;
pub mod rate_limit;
pub mod review;

pub(crate) use params::*;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig, ToolsCapability,
};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};

use lory_core::query::engine::QueryEngine;

/// Validate that a path parameter is relative, free of traversal components,
/// and safe for C FFI boundaries (rusqlite/git2 pass paths through C strings,
/// which truncate at the first null byte — a path like "safe\0/../etc/passwd"
/// would otherwise pass the `..` check but be seen as "safe" by the C layer).
///
/// # What this function does NOT reject
///
/// Empty string (`""`) and dot (`"."`) are intentionally **accepted**.
/// Three tools (`lory_stale`, `lory_coverage`, `lory_export`) use an
/// `Option<String>` path and treat `Some("")`/`Some(".")` as "whole
/// repo" — both forms expand to a match-everything LIKE pattern
/// downstream (see `store::escape_like_path`). The four required-path
/// tools (`lory_context`, `lory_constraints`, `lory_rejected`,
/// `lory_directives`) layer empty-string rejection on top via
/// `validate_query_prelude` rather than baking it into this low-level
/// validator — keeping this permissive is what lets the two policies
/// coexist in one codebase (lory-wvjh).
///
/// Callers that accept the match-all semantics are responsible for
/// gating the resulting query with an appropriate cap — see
/// `DEFAULT_MAX_STALE_ATOMS`, `MAX_EXPORT_ATOMS`, and the SQL `LIMIT`
/// plumbed through `query_by_path` (lory-un3).
fn validate_path(path: &str) -> Result<(), McpError> {
    if path.contains("..") || path.starts_with('/') {
        return Err(McpError::invalid_params(
            "path must be relative and must not contain '..'",
            None,
        ));
    }
    if path.bytes().any(|b| b == 0) {
        return Err(McpError::invalid_params(
            "path must not contain null bytes",
            None,
        ));
    }
    Ok(())
}

/// Reject vector parameters that exceed a length cap with a uniform
/// `invalid_params` error. Previously each `lory_commit` field had an
/// identical hand-written length check; consolidating them here ensures
/// that adding a new `Vec<_>` parameter is a one-liner rather than a
/// copy-pasted block the compiler cannot audit.
fn validate_vec_len<T>(
    field: Option<&[T]>,
    name: &'static str,
    max: usize,
) -> Result<(), McpError> {
    if let Some(v) = field
        && v.len() > max
    {
        return Err(McpError::invalid_params(
            format!("{name} exceeds max length ({max})"),
            None,
        ));
    }
    Ok(())
}

/// Helper for wrapping internal errors without leaking underlying error
/// detail (which may contain filesystem paths, git repo metadata, or SQL
/// query fragments) to MCP clients. The full error is logged via
/// `tracing::error!` for operator visibility.
///
/// Use this variant for errors that could come from git or the index layer.
/// For errors known to be non-sensitive (mutex poisoning, JSON serialization
/// of our own structures), use [`internal_error_with_detail`] so MCP clients
/// see something actionable instead of a static label.
fn internal_error(context: &'static str, err: impl std::fmt::Display) -> McpError {
    tracing::error!(error = %err, context, "mcp tool internal error");
    McpError::internal_error(context, None)
}

/// Same as [`internal_error`] but includes the error's `Display` output as
/// JSON-RPC `data`. Only use this when the error surface is provably free of
/// filesystem paths or SQL fragments — e.g. `serde_json::Error` on our own
/// structs, or `PoisonError` from an internal mutex.
fn internal_error_with_detail(context: &'static str, err: impl std::fmt::Display) -> McpError {
    tracing::error!(error = %err, context, "mcp tool internal error");
    McpError::internal_error(
        context,
        Some(serde_json::json!({ "detail": err.to_string() })),
    )
}

/// Shared prelude for the four required-path query tools
/// (`lory_context`, `lory_constraints`, `lory_rejected`, `lory_directives`).
///
/// Each of those tools started with the same 4-line ritual: `validate_path`,
/// reject empty-path, `validate_max_tokens`, then `parse_since`. The checks
/// are not interchangeable with the optional-path tools (`lory_stale`,
/// `lory_coverage`, `lory_export`), which deliberately accept `Some("")`
/// (and `None`) to mean "whole repo" — so `validate_path` intentionally
/// allows the empty string and the empty-path rejection lives HERE, gated
/// to the required-path callers, rather than being folded into
/// `validate_path` where it would break those other three tools
/// (lory-0mkc, option A: helper-only extraction, no `validate_path`
/// semantic change).
///
/// Returns the parsed `since` datetime on success so the caller can feed
/// it straight into `QueryOpts` without redoing the parse.
fn validate_query_prelude(
    path: &str,
    max_tokens: Option<u32>,
    since: Option<&str>,
) -> Result<Option<lory_core::time::Timestamp>, McpError> {
    validate_path(path)?;
    if path.trim().is_empty() {
        return Err(McpError::invalid_params("path must not be empty", None));
    }
    validate_max_tokens(max_tokens)?;
    query::parse_since(since)
}

/// Reject `max_tokens == 0` and `max_tokens > 32_000` with a consistent
/// error message. `lory_context` used to be the only tool that validated
/// the bound, while `lory_constraints`, `lory_rejected`, and `lory_directives`
/// silently passed the raw value to `apply_token_budget`, where `0` produced
/// only a truncation notice instead of a proper error.
fn validate_max_tokens(max_tokens: Option<u32>) -> Result<(), McpError> {
    match max_tokens {
        Some(0) => Err(McpError::invalid_params("max_tokens must be >= 1", None)),
        Some(t) if t > 32_000 => Err(McpError::invalid_params(
            format!("max_tokens must be <= 32000, got {t}"),
            None,
        )),
        _ => Ok(()),
    }
}

/// Apply a token budget to a `CallToolResult` by truncating its text content.
fn apply_max_tokens(mut result: CallToolResult, max_tokens: u32) -> CallToolResult {
    for c in &mut result.content {
        // Truncate in place so the block's `annotations` and `_meta` survive,
        // matching the pre-rmcp-3 behaviour where only the raw text was swapped.
        if let ContentBlock::Text(text_content) = c {
            let original = std::mem::take(&mut text_content.text);
            text_content.text = lory_core::output::apply_token_budget(original, max_tokens);
        }
    }
    result
}

/// Shared state for the MCP server.
///
/// Holds the query engine, git repo path, and tool router.
/// Uses `Mutex<QueryEngine>` because `rusqlite::Connection` is `Send` but
/// not `Sync` — `RwLock<T>` requires `T: Send + Sync`, so a direct swap
/// to `RwLock` won't compile.
///
/// Tool calls only read the index, apart from the sync
/// [`lock_engine`](Self::lock_engine) runs first, so the serialisation is
/// mostly a Rust type-system constraint, not a logical one. If concurrency
/// becomes a bottleneck, the upgrade path is `r2d2_sqlite` connection
/// pooling: each reader gets its own `Connection`, and SQLite WAL mode
/// already supports concurrent reads at the database level.
#[derive(Clone)]
pub struct LoryServer {
    engine: Arc<Mutex<QueryEngine>>,
    repo_root: PathBuf,
    tool_router: ToolRouter<Self>,
    /// Per-session `lory_commit` rate limiter. See
    /// [`rate_limit::CommitRateLimiter`] and `McpConfig`. One server
    /// instance == one MCP session (each session spawns its own
    /// lory-mcp child process), so this limiter is effectively
    /// per-session without needing session-id keying.
    commit_rate_limiter: Arc<Mutex<rate_limit::CommitRateLimiter>>,
}

impl LoryServer {
    /// Create a new `LoryServer` from a repository path.
    pub fn new(repo_path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        tracing::info!("syncing index...");
        let (engine, repo_root) = QueryEngine::from_repo(repo_path, false)?;
        tracing::info!("index sync complete, server ready");

        let commit_rate_limit = engine.config().mcp.commit_rate_limit_per_minute;
        let commit_rate_limiter = Arc::new(Mutex::new(rate_limit::CommitRateLimiter::new(
            commit_rate_limit,
        )));

        Ok(Self {
            engine: Arc::new(Mutex::new(engine)),
            repo_root,
            tool_router: Self::tool_router(),
            commit_rate_limiter,
        })
    }

    /// Lock the engine mutex and bring its index up to date, as the CLI
    /// does before every command.
    ///
    /// The server lives for a whole session. Without this, commits made
    /// during the session (including through `lory_commit`), amends,
    /// rebases and lory notes stayed invisible to the query tools until a
    /// restart (lory-2m0u). When nothing moved, the sync costs a
    /// sync-state read and two ref lookups.
    fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, QueryEngine>, McpError> {
        let mut engine = self
            .engine
            .lock()
            .map_err(|e| internal_error_with_detail("engine lock poisoned", e))?;
        let parser = lory_core::git::parser::GitParser::open(&self.repo_root)
            .map_err(|e| internal_error("git error", e))?;
        engine
            .sync(parser)
            .map_err(|e| internal_error("index sync error", e))?;
        Ok(engine)
    }

    /// Acquire the engine lock and run a query, mapping errors to MCP errors.
    fn with_engine<T>(
        &self,
        f: impl FnOnce(&QueryEngine) -> Result<T, lory_core::index::IndexError>,
    ) -> Result<T, McpError> {
        let engine = self.lock_engine()?;
        f(&engine).map_err(|e| internal_error("query error", e))
    }
}

// ── Tool implementations ────────────────────────────────────────────

#[tool_router]
impl LoryServer {
    #[tool(
        name = "lory_context",
        description = "Get the full decision context (constraints, rejected alternatives, directives) for a code path. Call this BEFORE modifying any file to understand why the code looks the way it does."
    )]
    async fn lory_context(
        &self,
        Parameters(params): Parameters<ContextParams>,
    ) -> Result<CallToolResult, McpError> {
        let since_dt =
            validate_query_prelude(&params.path, params.max_tokens, params.since.as_deref())?;
        let max_tokens = params.max_tokens;
        let opts = lory_core::query::engine::QueryOpts {
            max_tokens,
            since: since_dt,
        };
        let result = self.with_engine(|e| e.context(&params.path, &opts))?;
        query::format_context_result(result, &params.path, max_tokens)
    }

    #[tool(
        name = "lory_constraints",
        description = "Get only active constraints for a path. Use before planning changes to understand what rules apply."
    )]
    async fn lory_constraints(
        &self,
        Parameters(params): Parameters<ConstraintsParams>,
    ) -> Result<CallToolResult, McpError> {
        let since_dt =
            validate_query_prelude(&params.path, params.max_tokens, params.since.as_deref())?;
        let results = self.with_engine(|e| {
            e.constraints(
                &params.path,
                params.include_stale.unwrap_or(false),
                since_dt,
            )
        })?;
        let mut result = query::format_constraints_result(results, &params.path)?;
        if let Some(max_tokens) = params.max_tokens {
            result = apply_max_tokens(result, max_tokens);
        }
        Ok(result)
    }

    #[tool(
        name = "lory_rejected",
        description = "Get previously rejected alternatives for a path with reasons. Use to avoid re-exploring dead ends."
    )]
    async fn lory_rejected(
        &self,
        Parameters(params): Parameters<RejectedParams>,
    ) -> Result<CallToolResult, McpError> {
        let since_dt =
            validate_query_prelude(&params.path, params.max_tokens, params.since.as_deref())?;
        const MAX_KEYWORD_LEN: usize = 256;
        if let Some(ref kw) = params.keyword
            && kw.len() > MAX_KEYWORD_LEN
        {
            return Err(McpError::invalid_params(
                format!("keyword exceeds maximum length ({MAX_KEYWORD_LEN} chars)"),
                None,
            ));
        }
        let results =
            self.with_engine(|e| e.rejected(&params.path, params.keyword.as_deref(), since_dt))?;
        let mut result =
            query::format_rejected_result(results, &params.path, params.keyword.as_deref())?;
        if let Some(max_tokens) = params.max_tokens {
            result = apply_max_tokens(result, max_tokens);
        }
        Ok(result)
    }

    #[tool(
        name = "lory_directives",
        description = "Get forward-looking warnings and instructions left by previous authors for anyone modifying this code."
    )]
    async fn lory_directives(
        &self,
        Parameters(params): Parameters<DirectivesParams>,
    ) -> Result<CallToolResult, McpError> {
        let since_dt =
            validate_query_prelude(&params.path, params.max_tokens, params.since.as_deref())?;
        let results = self.with_engine(|e| e.directives(&params.path, since_dt))?;
        let mut result = query::format_directives_result(results, &params.path)?;
        if let Some(max_tokens) = params.max_tokens {
            result = apply_max_tokens(result, max_tokens);
        }
        Ok(result)
    }

    #[tool(
        name = "lory_stale",
        description = "Find constraints and assumptions that may be outdated. Use for knowledge hygiene."
    )]
    async fn lory_stale(
        &self,
        Parameters(params): Parameters<StaleParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(ref p) = params.path {
            validate_path(p)?;
        }
        // Validate older_than_days up-front before acquiring the lock.
        if let Some(days) = params.older_than_days {
            if days == 0 {
                return Err(McpError::invalid_params(
                    format!("older_than_days must be >= 1, got {days}"),
                    None,
                ));
            }
            if days > 3650 {
                return Err(McpError::invalid_params(
                    format!("older_than_days must be <= 3650, got {days}"),
                    None,
                ));
            }
        }
        let threshold = params.threshold.unwrap_or(0.5);
        if !(0.0..=1.0).contains(&threshold) {
            return Err(McpError::invalid_params(
                format!("threshold must be between 0.0 and 1.0, got {threshold}"),
                None,
            ));
        }

        let max_atoms = lory_core::stale::DEFAULT_MAX_STALE_ATOMS;

        // Hold the lock only for DB reads, release before CPU-intensive stale detection
        let (stale_set, stale_config) = {
            let engine = self.lock_engine()?;
            let stale_set = lory_core::stale::load_atoms_for_stale(
                engine.store(),
                params.path.as_deref(),
                params.older_than_days,
                max_atoms,
            )
            .map_err(|e| internal_error("query error", e))?;
            let sc = engine.config().stale.clone();
            (stale_set, sc)
        }; // lock released here

        let mut result = analysis::lory_stale_from_atoms(
            &stale_set.atoms,
            &stale_config,
            &self.repo_root,
            params.path.as_deref(),
            threshold,
        )?;

        if stale_set.truncated {
            result.content.push(ContentBlock::text(format!(
                "\n[Note: Results truncated to first {max_atoms} atoms. \
                 Specify a path to narrow the scope.]"
            )));
        }

        Ok(result)
    }

    #[tool(
        name = "lory_coverage",
        description = "Show which files/directories have rich decision context and where knowledge gaps exist."
    )]
    async fn lory_coverage(
        &self,
        Parameters(params): Parameters<CoverageParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(ref p) = params.path {
            validate_path(p)?;
        }
        let query_path = params.path.as_deref().unwrap_or("");
        let report = self.with_engine(|e| e.coverage_multi(&[query_path]))?;
        analysis::format_coverage_result(report, params.path.as_deref())
    }

    #[tool(
        name = "lory_commit",
        description = "Create a lory-enriched git commit. Pass the structured decision context; the tool formats it into proper git trailers and creates the commit. Rate-limited to 20 commits per minute per session by default (configurable via `mcp.commit_rate_limit_per_minute` in `.lory/config.toml`). Batch multiple logical changes into one commit rather than committing after every edit."
    )]
    async fn lory_commit(
        &self,
        Parameters(params): Parameters<CommitParams>,
    ) -> Result<CallToolResult, McpError> {
        // Per-session rate limit. A compromised or buggy MCP client
        // could otherwise pollute git history with thousands of commits
        // before the operator notices; the cap is configured via
        // `mcp.commit_rate_limit_per_minute` in `.lory/config.toml`
        // (default 20, set to 0 to disable). Rejection surfaces as a
        // protocol-level error with `retry_after_seconds` in the data
        // field so a well-behaved client can back off precisely.
        {
            let mut limiter = self
                .commit_rate_limiter
                .lock()
                .map_err(|e| internal_error_with_detail("commit rate limiter lock poisoned", e))?;
            if let Err(info) = limiter.check_and_record() {
                return Err(McpError::invalid_request(
                    format!(
                        "lory_commit rate limit exceeded: max {} commits/minute per session, retry after {}s",
                        info.limit_per_minute, info.retry_after_seconds
                    ),
                    Some(serde_json::json!({
                        "error": "rate_limited",
                        "limit_per_minute": info.limit_per_minute,
                        "retry_after_seconds": info.retry_after_seconds,
                    })),
                ));
            }
        } // drop limiter lock before the potentially slow commit path

        const MAX_COMMIT_ENTRIES: usize = 100;

        validate_vec_len(
            params.constraints.as_deref(),
            "constraints",
            MAX_COMMIT_ENTRIES,
        )?;
        validate_vec_len(
            params.directives.as_deref(),
            "directives",
            MAX_COMMIT_ENTRIES,
        )?;
        validate_vec_len(params.tested.as_deref(), "tested", MAX_COMMIT_ENTRIES)?;
        validate_vec_len(
            params.not_tested.as_deref(),
            "not_tested",
            MAX_COMMIT_ENTRIES,
        )?;
        validate_vec_len(params.rejected.as_deref(), "rejected", MAX_COMMIT_ENTRIES)?;
        validate_vec_len(params.files.as_deref(), "files", MAX_COMMIT_ENTRIES)?;

        let request = lory_core::author::CommitRequest {
            intent: params.intent,
            body: params.body,
            constraints: params.constraints.unwrap_or_default(),
            rejected: params
                .rejected
                .unwrap_or_default()
                .into_iter()
                .map(|r| lory_core::author::RejectedAlternative {
                    alternative: r.alternative,
                    reason: r.reason,
                })
                .collect(),
            confidence: params.confidence.map(|c| c.0),
            scope_risk: params.scope_risk.map(|s| s.0),
            reversibility: params.reversibility.map(|r| r.0),
            directives: params.directives.unwrap_or_default(),
            tested: params.tested.unwrap_or_default(),
            not_tested: params.not_tested.unwrap_or_default(),
            files: params.files.unwrap_or_default(),
        };
        author::lory_commit(&self.repo_root, request)
    }

    #[tool(
        name = "lory_validate",
        description = "Check recent commits for proper lory format and quality. Reports missing fields and formatting issues."
    )]
    async fn lory_validate(
        &self,
        Parameters(params): Parameters<ValidateParams>,
    ) -> Result<CallToolResult, McpError> {
        author::lory_validate(
            &self.repo_root,
            params.count.unwrap_or(5),
            params.strict.unwrap_or(false),
        )
    }

    #[tool(
        name = "lory_review",
        description = "Check current changes against decision context. Reports constraint violations, re-implemented rejections, and relevant directives. Call AFTER making changes to verify you haven't violated known decisions."
    )]
    async fn lory_review(
        &self,
        Parameters(params): Parameters<ReviewParams>,
    ) -> Result<CallToolResult, McpError> {
        let strict = params.strict.unwrap_or(false);
        let engine = self.lock_engine()?;
        review::lory_review(
            &engine,
            &self.repo_root,
            params.base.as_deref(),
            params.staged.unwrap_or(false),
            strict,
        )
    }

    #[tool(
        name = "lory_preflight",
        description = "Run the combined pre-PR quality gate: validate, stale, coverage, and review. Returns a structured pass/fail report. This is a heavyweight check (seconds on a large repo) — call at most once before opening a pull request, not after every edit. Use `lory_review` for lighter incremental checks."
    )]
    async fn lory_preflight(
        &self,
        Parameters(params): Parameters<PreflightParams>,
    ) -> Result<CallToolResult, McpError> {
        let parser = lory_core::git::parser::GitParser::open(&self.repo_root)
            .map_err(|e| internal_error("git error", e))?;

        let report = {
            let engine = self.lock_engine()?;
            lory_core::preflight::run_preflight(&engine, &parser)
        }; // lock drops here

        // In strict mode, if preflight did not pass, return a tool-level error
        // (is_error: true) rather than an MCP protocol error, so the client
        // still receives the structured report.
        if params.strict.unwrap_or(false) && !report.passed() {
            let json = serde_json::to_string_pretty(&report)
                .map_err(|e| internal_error_with_detail("serialization error", e))?;
            return Ok(CallToolResult::error(vec![ContentBlock::text(json)]));
        }

        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| internal_error_with_detail("serialization error", e))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "lory_export",
        description = "Export decision context as JSONL (one JSON object per line) or human-readable text. Useful for sharing context, archiving, or piping into external tools."
    )]
    async fn lory_export(
        &self,
        Parameters(params): Parameters<ExportParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(ref p) = params.path {
            validate_path(p)?;
        }
        let query_path = params.path.as_deref().unwrap_or(".");
        let since_dt = query::parse_since(params.since.as_deref())?;

        let format = match params.format.as_deref().unwrap_or("json") {
            "json" => lory_core::export::ExportFormat::Json,
            "human" => lory_core::export::ExportFormat::Human,
            "compact" => lory_core::export::ExportFormat::Compact,
            other => {
                return Err(McpError::invalid_params(
                    format!("invalid format '{other}': expected 'json', 'human', or 'compact'"),
                    None,
                ));
            }
        };

        let trailer_filter = match params.trailer_type.as_deref() {
            None => None,
            Some("constraint") => Some(lory_core::export::TrailerTypeFilter::Constraint),
            Some("rejection") => Some(lory_core::export::TrailerTypeFilter::Rejection),
            Some("directive") => Some(lory_core::export::TrailerTypeFilter::Directive),
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!(
                        "invalid trailer_type '{other}': expected 'constraint', 'rejection', or 'directive'"
                    ),
                    None,
                ));
            }
        };

        let opts = lory_core::query::engine::QueryOpts {
            max_tokens: Some(128_000), // large but bounded; MAX_EXPORT_ATOMS caps output
            since: since_dt,
        };
        let result = self.with_engine(|e| e.context(query_path, &opts))?;

        if result.atoms.is_empty() {
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "No decision context found for '{query_path}'."
            ))]));
        }

        let truncated = result.atoms.len() > lory_core::export::MAX_EXPORT_ATOMS;
        let atoms = if truncated {
            &result.atoms[..lory_core::export::MAX_EXPORT_ATOMS]
        } else {
            &result.atoms
        };

        let mut output = String::new();
        for sa in atoms {
            lory_core::export::format_atom(&mut output, sa, format, trailer_filter)
                .map_err(|e| internal_error_with_detail("JSON serialization failed", e))?;
        }

        let mut content = vec![ContentBlock::text(output.trim_end().to_string())];
        if truncated {
            content.push(ContentBlock::text(format!(
                "\n[{}]",
                lory_core::export::truncation_notice()
            )));
        }
        Ok(CallToolResult::success(content))
    }
}

// rmcp >= 1.8 defaults the router to `Self::tool_router()`, which would rebuild
// the router on every list_tools/call_tool request and leave the cached field
// unread. Point the macro at the field so the router is still built once.
#[tool_handler(router = self.tool_router)]
impl ServerHandler for LoryServer {
    fn get_info(&self) -> ServerConfig {
        let mut builder = ServerCapabilities::builder();
        builder.tools = Some(ToolsCapability::default());
        let capabilities = builder.build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new("lory-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Lory serves structured decision records from git commits. \
                 Call lory_context BEFORE modifying files to understand why code \
                 looks the way it does.",
            )
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the MCP helper functions (lory-b382). Previously
    //! `validate_path`, `validate_vec_len`, and friends were only
    //! exercised via the mcp_tests.rs integration suite, which spawns
    //! a subprocess and communicates via JSON-RPC — so any regression
    //! surfaced as an opaque rmcp error string rather than a focused
    //! failure on the helper under test.
    use super::*;

    // ── validate_path ─────────────────────────────────────────────────

    #[test]
    fn validate_path_accepts_relative_paths() {
        assert!(validate_path("src/auth.rs").is_ok());
        assert!(validate_path("src/").is_ok());
        assert!(validate_path("deeply/nested/path/file.rs").is_ok());
        assert!(validate_path("a").is_ok());
    }

    #[test]
    fn validate_path_accepts_empty_and_dot_for_whole_repo_semantics() {
        // `lory_stale`, `lory_coverage`, `lory_export` accept `Some("")`
        // and `Some(".")` to mean "whole repo". The four required-path
        // tools (lory_context etc.) layer empty-string rejection on top
        // via `validate_query_prelude` (lory-0mkc). Keep the low-level
        // validator permissive so both policies can coexist.
        assert!(validate_path("").is_ok());
        assert!(validate_path(".").is_ok());
    }

    #[test]
    fn validate_path_rejects_parent_traversal() {
        assert!(validate_path("..").is_err());
        assert!(validate_path("../etc/passwd").is_err());
        assert!(validate_path("src/../../etc").is_err());
    }

    #[test]
    fn validate_path_rejects_absolute_paths() {
        assert!(validate_path("/etc/passwd").is_err());
        assert!(validate_path("/").is_err());
    }

    #[test]
    fn validate_path_rejects_null_bytes() {
        // The NUL-byte rejection guards against C-FFI truncation —
        // rusqlite and git2 pass paths through C strings which cut off
        // at the first \0, so a path like "safe\0/../etc/passwd" would
        // otherwise pass the `..` check while the C layer sees "safe".
        assert!(validate_path("safe\0/../etc").is_err());
        assert!(validate_path("file\0name").is_err());
    }

    // ── validate_vec_len ──────────────────────────────────────────────

    #[test]
    fn validate_vec_len_accepts_none() {
        let empty: Option<&[String]> = None;
        assert!(validate_vec_len(empty, "constraints", 100).is_ok());
    }

    #[test]
    fn validate_vec_len_accepts_empty_vec() {
        let v: Vec<String> = vec![];
        assert!(validate_vec_len(Some(&v[..]), "constraints", 100).is_ok());
    }

    #[test]
    fn validate_vec_len_accepts_at_max() {
        let v: Vec<String> = (0..100).map(|i| i.to_string()).collect();
        assert!(
            validate_vec_len(Some(&v[..]), "constraints", 100).is_ok(),
            "len == max must be accepted (boundary inclusive)"
        );
    }

    #[test]
    fn validate_vec_len_rejects_over_max() {
        let v: Vec<String> = (0..101).map(|i| i.to_string()).collect();
        let result = validate_vec_len(Some(&v[..]), "constraints", 100);
        assert!(
            result.is_err(),
            "len == max + 1 must be rejected (boundary exclusive on max+1)"
        );
    }

    // ── validate_max_tokens ───────────────────────────────────────────

    #[test]
    fn validate_max_tokens_accepts_valid_range() {
        assert!(validate_max_tokens(None).is_ok());
        assert!(validate_max_tokens(Some(1)).is_ok());
        assert!(validate_max_tokens(Some(4000)).is_ok());
        assert!(validate_max_tokens(Some(32_000)).is_ok());
    }

    #[test]
    fn validate_max_tokens_rejects_zero() {
        assert!(validate_max_tokens(Some(0)).is_err());
    }

    #[test]
    fn validate_max_tokens_rejects_over_cap() {
        assert!(validate_max_tokens(Some(32_001)).is_err());
        assert!(validate_max_tokens(Some(u32::MAX)).is_err());
    }
}
