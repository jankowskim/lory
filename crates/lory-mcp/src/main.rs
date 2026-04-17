//! lory-mcp — MCP server that serves decision records to AI coding agents.
//!
//! This binary is a thin adapter over `lory-core`. It exposes Lory's query
//! and authoring capabilities as MCP tools over stdio transport.
//! See spec Section 9 (MCP Server Interface) for the full tool reference.

mod tools;

use std::path::PathBuf;

use clap::Parser;
use rmcp::ServiceExt;
use tracing_subscriber::EnvFilter;

use tools::LoryServer;

#[derive(Debug, Parser)]
#[command(
    name = "lory-mcp",
    about = "MCP server for lory decision records (advanced — most agents work via AGENTS.md without needing the MCP server)"
)]
struct Cli {
    /// Transport type
    #[arg(long, default_value = "stdio")]
    transport: String,

    /// Repository path
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Install the tracing subscriber FIRST so every event from lory-core
    // and the tool handlers is visible. Without this, the carefully-
    // redacted `tracing::error!` calls in internal_error_with_detail
    // silently vanish and operators have no way to see server-side
    // failures (lory-3ait). Writer must be stderr — stdout is reserved
    // for JSON-RPC frames on the stdio transport. Env filter prefers
    // LORY_LOG (project-specific) with a RUST_LOG fallback so the
    // conventional Rust env var also works (lory-4he6).
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("LORY_LOG")
                .or_else(|_| EnvFilter::try_from_env("RUST_LOG"))
                .unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .init();

    let cli = Cli::parse();

    tracing::info!(transport = %cli.transport, "starting MCP server");

    let server = LoryServer::new(&cli.repo)?;

    match cli.transport.as_str() {
        "stdio" => {
            let transport = rmcp::transport::io::stdio();
            let service = server.serve(transport).await?;
            service.waiting().await?;
        }
        other => {
            return Err(format!(
                "unsupported transport: {other} (currently only 'stdio' is supported)"
            )
            .into());
        }
    }

    Ok(())
}
