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
//! - **Rate limiting**: No per-session rate limits exist on commit creation.
//!   Apply rate limiting at the transport/proxy layer for public deployments.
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
pub mod review;

pub(crate) use params::*;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, ServerCapabilities, ServerInfo, ToolsCapability,
};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};

use lory_core::query::engine::QueryEngine;

/// Validate that a path parameter is relative and free of traversal components.
fn validate_path(path: &str) -> Result<(), McpError> {
    if path.contains("..") || path.starts_with('/') {
        return Err(McpError::invalid_params(
            "path must be relative and must not contain '..'",
            None,
        ));
    }
    Ok(())
}

/// Shared state for the MCP server.
///
/// Holds the query engine, git repo path, and tool router.
/// Uses `Mutex<QueryEngine>` because `rusqlite::Connection` is `Send` but
/// not `Sync` — `RwLock<T>` requires `T: Send + Sync`, so a direct swap
/// to `RwLock` won't compile.
///
/// All current tool calls are read-only, so the serialisation is purely a
/// Rust type-system constraint, not a logical one. If concurrency becomes
/// a bottleneck, the upgrade path is `r2d2_sqlite` connection pooling: each
/// reader gets its own `Connection`, and SQLite WAL mode already supports
/// concurrent reads at the database level.
#[derive(Clone)]
pub struct LoryServer {
    engine: Arc<Mutex<QueryEngine>>,
    repo_root: PathBuf,
    tool_router: ToolRouter<Self>,
}

impl LoryServer {
    /// Create a new `LoryServer` from a repository path.
    pub fn new(repo_path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        eprintln!("lory-mcp: syncing index...");
        let (engine, repo_root) = QueryEngine::from_repo(repo_path, false)?;
        eprintln!("lory-mcp: index sync complete, server ready");

        Ok(Self {
            engine: Arc::new(Mutex::new(engine)),
            repo_root,
            tool_router: Self::tool_router(),
        })
    }

    /// Lock the engine mutex. Convenience wrapper.
    fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, QueryEngine>, McpError> {
        self.engine
            .lock()
            .map_err(|e| McpError::internal_error(format!("engine lock poisoned: {e}"), None))
    }

    /// Acquire the engine lock and run a query, mapping errors to MCP errors.
    fn with_engine<T>(
        &self,
        f: impl FnOnce(&QueryEngine) -> Result<T, lory_core::index::IndexError>,
    ) -> Result<T, McpError> {
        let engine = self.lock_engine()?;
        f(&engine).map_err(|e| McpError::internal_error(format!("query error: {e}"), None))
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
        validate_path(&params.path)?;
        let since_dt = query::parse_since(params.since.as_deref())?;
        if let Some(0) = params.max_tokens {
            return Err(McpError::invalid_params("max_tokens must be >= 1", None));
        }
        // Cap max_tokens to prevent unbounded output (lory-3ua8).
        let max_tokens = params.max_tokens.map(|t| t.min(32_000));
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
        validate_path(&params.path)?;
        let since_dt = query::parse_since(params.since.as_deref())?;
        let mut results = self
            .with_engine(|e| e.constraints(&params.path, params.include_stale.unwrap_or(false)))?;
        if let Some(since) = since_dt {
            results.retain(|r| {
                chrono::DateTime::parse_from_rfc3339(&r.record.timestamp)
                    .map(|t| t >= since)
                    .unwrap_or(true)
            });
        }
        query::format_constraints_result(results, &params.path)
    }

    #[tool(
        name = "lory_rejected",
        description = "Get previously rejected alternatives for a path with reasons. Use to avoid re-exploring dead ends."
    )]
    async fn lory_rejected(
        &self,
        Parameters(params): Parameters<RejectedParams>,
    ) -> Result<CallToolResult, McpError> {
        validate_path(&params.path)?;
        const MAX_KEYWORD_LEN: usize = 256;
        if let Some(ref kw) = params.keyword
            && kw.len() > MAX_KEYWORD_LEN
        {
            return Err(McpError::invalid_params(
                format!("keyword exceeds maximum length ({MAX_KEYWORD_LEN} chars)"),
                None,
            ));
        }
        let since_dt = query::parse_since(params.since.as_deref())?;
        let mut results =
            self.with_engine(|e| e.rejected(&params.path, params.keyword.as_deref()))?;
        if let Some(since) = since_dt {
            results.retain(|r| {
                chrono::DateTime::parse_from_rfc3339(&r.record.timestamp)
                    .map(|t| t >= since)
                    .unwrap_or(true)
            });
        }
        query::format_rejected_result(results, &params.path, params.keyword.as_deref())
    }

    #[tool(
        name = "lory_directives",
        description = "Get forward-looking warnings and instructions left by previous authors for anyone modifying this code."
    )]
    async fn lory_directives(
        &self,
        Parameters(params): Parameters<DirectivesParams>,
    ) -> Result<CallToolResult, McpError> {
        validate_path(&params.path)?;
        let since_dt = query::parse_since(params.since.as_deref())?;
        let mut results = self.with_engine(|e| e.directives(&params.path))?;
        if let Some(since) = since_dt {
            results.retain(|r| {
                chrono::DateTime::parse_from_rfc3339(&r.record.timestamp)
                    .map(|t| t >= since)
                    .unwrap_or(true)
            });
        }
        query::format_directives_result(results, &params.path)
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
        // Limit atom count when scanning the whole repository to avoid
        // unbounded memory/CPU usage (see beads issue lory-ajj).
        const MAX_STALE_ATOMS: usize = 1000;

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

        // Hold the lock only for DB reads, release before CPU-intensive stale detection
        let (atoms, stale_config) = {
            let engine = self.lock_engine()?;
            let atoms = match params.path.as_deref() {
                Some(p) => engine.store().query_by_path(p),
                None => engine.store().all_atoms(Some(MAX_STALE_ATOMS)),
            }
            .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;
            let sc = engine.config().stale.clone();
            (atoms, sc)
        }; // lock released here

        // Apply --older-than-days pre-filter: keep only atoms whose timestamp
        // is older than the cutoff, matching CLI `--older-than-days` semantics.
        let atoms = if let Some(days) = params.older_than_days {
            #[allow(clippy::cast_possible_wrap)] // days validated <= 3650 above
            let cutoff = chrono::Utc::now() - chrono::Duration::days(days as i64);
            atoms.into_iter().filter(|a| a.timestamp < cutoff).collect()
        } else {
            atoms
        };

        let (atoms, truncated) = if atoms.len() > MAX_STALE_ATOMS {
            (atoms[..MAX_STALE_ATOMS].to_vec(), true)
        } else {
            (atoms, false)
        };

        let mut result = analysis::lory_stale_from_atoms(
            &atoms,
            &stale_config,
            &self.repo_root,
            params.path.as_deref(),
        )?;

        if truncated {
            result.content.push(rmcp::model::Content::text(format!(
                "\n[Note: Results truncated to first {MAX_STALE_ATOMS} atoms. \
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
        description = "Create a lory-enriched git commit. Pass the structured decision context. The tool formats it into proper git trailers and creates the commit."
    )]
    async fn lory_commit(
        &self,
        Parameters(params): Parameters<CommitParams>,
    ) -> Result<CallToolResult, McpError> {
        const MAX_COMMIT_ENTRIES: usize = 100;

        if let Some(ref v) = params.constraints
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("constraints exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }
        if let Some(ref v) = params.directives
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("directives exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }
        if let Some(ref v) = params.tested
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("tested exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }
        if let Some(ref v) = params.not_tested
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("not_tested exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }
        if let Some(ref v) = params.rejected
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("rejected exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }
        if let Some(ref v) = params.files
            && v.len() > MAX_COMMIT_ENTRIES
        {
            return Err(McpError::invalid_params(
                format!("files exceeds max length ({MAX_COMMIT_ENTRIES})"),
                None,
            ));
        }

        author::lory_commit(
            &self.repo_root,
            &params.intent,
            params.body.as_deref(),
            params.constraints.as_deref(),
            params.rejected.as_deref(),
            params.confidence.as_deref(),
            params.scope_risk.as_deref(),
            params.reversibility.as_deref(),
            params.directives.as_deref(),
            params.tested.as_deref(),
            params.not_tested.as_deref(),
            params.files.as_deref(),
        )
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
        {
            let engine = self.lock_engine()?;
            review::lory_review(
                &engine,
                &self.repo_root,
                params.base.as_deref(),
                params.staged.unwrap_or(false),
            )
        } // lock drops here
    }

    #[tool(
        name = "lory_preflight",
        description = "Run the combined pre-PR quality gate: validate, stale, coverage, and review. Returns a structured pass/fail report. Call before opening a pull request."
    )]
    async fn lory_preflight(
        &self,
        Parameters(params): Parameters<PreflightParams>,
    ) -> Result<CallToolResult, McpError> {
        let parser = lory_core::git::parser::GitParser::open(&self.repo_root)
            .map_err(|e| McpError::internal_error(format!("git error: {e}"), None))?;

        let report = {
            let engine = self.lock_engine()?;
            lory_core::preflight::run_preflight(&engine, &parser)
        }; // lock drops here

        // In strict mode, if preflight did not pass, return a tool-level error
        // (is_error: true) rather than an MCP protocol error, so the client
        // still receives the structured report.
        if params.strict.unwrap_or(false) && !report.passed() {
            let json = serde_json::to_string_pretty(&report)
                .map_err(|e| McpError::internal_error(format!("serialization error: {e}"), None))?;
            return Ok(CallToolResult::error(vec![rmcp::model::Content::text(
                json,
            )]));
        }

        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| McpError::internal_error(format!("serialization error: {e}"), None))?;
        Ok(CallToolResult::success(vec![rmcp::model::Content::text(
            json,
        )]))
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
        let format = params.format.as_deref().unwrap_or("json");
        if !matches!(format, "json" | "human" | "compact") {
            return Err(McpError::invalid_params(
                format!("invalid format '{format}': expected 'json', 'human', or 'compact'"),
                None,
            ));
        }

        let opts = lory_core::query::engine::QueryOpts {
            max_tokens: Some(u32::MAX), // no budget limit for export
            since: since_dt,
        };
        let result = self.with_engine(|e| e.context(query_path, &opts))?;

        if result.atoms.is_empty() {
            return Ok(CallToolResult::success(vec![rmcp::model::Content::text(
                format!("No decision context found for '{query_path}'."),
            )]));
        }

        const MAX_EXPORT_ATOMS: usize = 5000;
        let truncated = result.atoms.len() > MAX_EXPORT_ATOMS;
        let atoms = if truncated {
            &result.atoms[..MAX_EXPORT_ATOMS]
        } else {
            &result.atoms
        };

        let mut output = String::new();
        for sa in atoms {
            let atom = &sa.atom;
            match format {
                "json" => {
                    let json = serde_json::to_string(atom).map_err(|e| {
                        McpError::internal_error(
                            format!("JSON serialization failed for {}: {e}", atom.commit_hash),
                            None,
                        )
                    })?;
                    output.push_str(&json);
                    output.push('\n');
                }
                "compact" => {
                    lory_core::output::format_compact_atom(&mut output, atom, sa.compacted);
                }
                // "human" (only remaining match after validation above)
                _ => {
                    let short = lory_core::output::short_hash(&atom.commit_hash, 7);
                    let date = atom.timestamp.format("%Y-%m-%d");
                    output.push_str(&format!(
                        "[{date} {short}] {}\n",
                        lory_core::output::sanitize(&atom.intent)
                    ));
                    for c in &atom.constraints {
                        output.push_str(&format!("  C: {}\n", lory_core::output::sanitize(c)));
                    }
                    for r in &atom.rejected {
                        output.push_str(&format!(
                            "  R: {} \u{2192} {}\n",
                            lory_core::output::sanitize(&r.alternative),
                            lory_core::output::sanitize(&r.reason)
                        ));
                    }
                    for d in &atom.directives {
                        output.push_str(&format!("  D: {}\n", lory_core::output::sanitize(d)));
                    }
                }
            }
        }

        let mut content = vec![rmcp::model::Content::text(output.trim_end().to_string())];
        if truncated {
            content.push(rmcp::model::Content::text(format!(
                "\n[Note: Results truncated to first {MAX_EXPORT_ATOMS} atoms. \
                 Specify a path or since filter to narrow the scope.]"
            )));
        }
        Ok(CallToolResult::success(content))
    }
}

#[tool_handler]
impl ServerHandler for LoryServer {
    fn get_info(&self) -> ServerInfo {
        let mut builder = ServerCapabilities::builder();
        builder.tools = Some(ToolsCapability::default());
        let capabilities = builder.build();
        ServerInfo::new(capabilities)
            .with_server_info(Implementation::new("lory-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Lory serves structured decision records from git commits. \
                 Call lory_context BEFORE modifying files to understand why code \
                 looks the way it does.",
            )
    }
}
