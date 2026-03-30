//! MCP tool definitions — maps MCP tool calls to lory-core operations.
//!
//! The `LoryServer` struct holds shared state and implements `ServerHandler`
//! via the `#[tool_router]` and `#[tool_handler]` macros from rmcp.
//!
//! Each sub-module groups related MCP tools:
//! - `query` — `lory_context`, `lory_constraints`, `lory_rejected`, `lory_directives`
//! - `analysis` — `lory_stale`, `lory_coverage`
//! - `author` — `lory_commit`, `lory_validate`
//!
//! See spec Section 9 (MCP Server Interface).

pub mod analysis;
pub mod author;
pub mod query;
pub mod review;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, ServerCapabilities, ServerInfo, ToolsCapability,
};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use lory_core::config::load_config;
use lory_core::git::parser::GitParser;
use lory_core::index::store::IndexStore;
use lory_core::index::sync::IndexSync;
use lory_core::query::engine::QueryEngine;

/// Shared state for the MCP server.
///
/// Holds the query engine, git repo path, and tool router.
/// Uses `Mutex<QueryEngine>` because `rusqlite::Connection` is not `Sync`.
///
/// TODO(lory-ajs): Consider upgrading to `RwLock<QueryEngine>` so that
/// read-only tool calls (context, constraints, rejected, directives, stale,
/// coverage) can run concurrently. Alternatively, switch to `r2d2_sqlite`
/// connection pooling to avoid lock contention entirely. The current `Mutex`
/// serialises all tool calls, which is fine for single-client usage but may
/// become a bottleneck under concurrent MCP requests.
#[derive(Clone)]
pub struct LoryServer {
    engine: Arc<Mutex<QueryEngine>>,
    repo_root: PathBuf,
    tool_router: ToolRouter<Self>,
}

impl LoryServer {
    /// Create a new `LoryServer` from a repository path.
    pub fn new(repo_path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let parser = GitParser::open(repo_path)?;
        let repo_root = parser.workdir()?;
        let lory_dir = repo_root.join(".lory");

        if !lory_dir.exists() {
            std::fs::create_dir_all(&lory_dir)?;
        }

        let store = IndexStore::open_or_create(&lory_dir)?;
        let mut sync = IndexSync::new(parser, store);
        // Intentional synchronous sync: ensures the index is fully up-to-date
        // before the server accepts any tool calls, guaranteeing data consistency.
        // A full async refactor would allow background sync but adds significant
        // complexity for minimal benefit (sync is fast for typical repos).
        eprintln!("lory-mcp: syncing index...");
        sync.ensure_current()?;
        eprintln!("lory-mcp: index sync complete, server ready");

        let config = load_config(&lory_dir).unwrap_or_default();
        let engine = QueryEngine::new(sync.into_store(), config);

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
}

// ── Parameter structs for each tool ─────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Maximum output tokens (default: 4000)
    pub max_tokens: Option<u32>,
    /// Only include atoms after this ISO date (e.g. 2024-01-15)
    pub since: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConstraintsParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Include stale constraints (default: false)
    pub include_stale: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectedParams {
    /// File or directory path relative to repo root
    pub path: String,
    /// Filter rejections by keyword
    pub keyword: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DirectivesParams {
    /// File or directory path relative to repo root
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaleParams {
    /// File or directory path relative to repo root (optional, scans all if omitted)
    pub path: Option<String>,
    /// Only report items older than this many days (default: 180)
    pub older_than_days: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverageParams {
    /// File or directory path relative to repo root (optional, scans all if omitted)
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectedInput {
    /// The alternative that was considered
    pub alternative: String,
    /// Why it was rejected
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitParams {
    /// WHY this change was made (commit subject line)
    pub intent: String,
    /// Extended description
    pub body: Option<String>,
    /// Active constraints that influenced this decision
    pub constraints: Option<Vec<String>>,
    /// Alternatives considered and rejected
    pub rejected: Option<Vec<RejectedInput>>,
    /// Confidence level: low, medium, or high
    pub confidence: Option<String>,
    /// Scope risk: narrow, moderate, or wide
    pub scope_risk: Option<String>,
    /// Reversibility: clean, migration-needed, or irreversible
    pub reversibility: Option<String>,
    /// Forward-looking warnings for future maintainers
    pub directives: Option<Vec<String>>,
    /// What was tested
    pub tested: Option<Vec<String>>,
    /// What was NOT tested
    pub not_tested: Option<Vec<String>>,
    /// Specific files to commit (default: all staged files)
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidateParams {
    /// Number of recent commits to validate (default: 5)
    pub count: Option<usize>,
    /// Enable strict mode with quality checks (default: false)
    pub strict: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewParams {
    /// Base ref to compare against (default: auto-detect merge base)
    pub base: Option<String>,
    /// Review staged changes only (default: false)
    pub staged: Option<bool>,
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
        let since_dt = query::parse_since(params.since.as_deref())?;
        // Cap max_tokens to prevent unbounded output (lory-3ua8).
        let max_tokens = params.max_tokens.map(|t| t.min(32_000));
        // Hold lock only for DB query, release before formatting
        let (result, max_tokens) = {
            let engine = self.lock_engine()?;
            let opts = lory_core::query::engine::QueryOpts {
                max_tokens,
                since: since_dt,
                format: lory_core::query::OutputFormat::Compact,
            };
            let r = engine
                .context(&params.path, &opts)
                .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;
            (r, max_tokens)
        }; // lock drops here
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
        let results = {
            let engine = self.lock_engine()?;
            engine
                .constraints(&params.path, params.include_stale.unwrap_or(false))
                .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?
        }; // lock drops here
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
        let results = {
            let engine = self.lock_engine()?;
            engine
                .rejected(&params.path, params.keyword.as_deref())
                .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?
        }; // lock drops here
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
        let results = {
            let engine = self.lock_engine()?;
            engine
                .directives(&params.path)
                .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?
        }; // lock drops here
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
        // Hold the lock only for DB reads, release before CPU-intensive stale detection
        let (atoms, stale_config) = {
            let engine = self.lock_engine()?;
            let atoms = match params.path.as_deref() {
                Some(p) => engine.store().query_by_path(p),
                None => engine.store().all_atoms(),
            }
            .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?;
            let mut sc = engine.config().stale.clone();
            if let Some(days) = params.older_than_days {
                if days == 0 {
                    return Err(McpError::invalid_params(
                        "older_than_days must be >= 1",
                        None,
                    ));
                }
                if days > 3650 {
                    return Err(McpError::invalid_params(
                        "older_than_days must be <= 3650",
                        None,
                    ));
                }
                sc.staleness_threshold_days = days;
            }
            (atoms, sc)
        }; // lock released here

        // Limit atom count when scanning the whole repository to avoid
        // unbounded memory/CPU usage (see beads issue lory-ajj).
        const MAX_STALE_ATOMS: usize = 1000;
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
        let report = {
            let engine = self.lock_engine()?;
            engine
                .coverage(params.path.as_deref().unwrap_or(""))
                .map_err(|e| McpError::internal_error(format!("query error: {e}"), None))?
        }; // lock drops here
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
        let result = {
            let engine = self.lock_engine()?;
            review::lory_review(
                &engine,
                &self.repo_root,
                params.base.as_deref(),
                params.staged.unwrap_or(false),
            )
        }; // lock drops here
        result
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
