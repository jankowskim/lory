//! lory-mcp — MCP server that serves decision records to AI coding agents.
//!
//! This binary is a thin adapter over `lory-core`. It exposes Lory's query
//! and authoring capabilities as MCP tools over stdio transport.
//! See spec Section 9 (MCP Server Interface) for the full tool reference.

mod tools;

use std::path::PathBuf;

use clap::Parser;
use rmcp::ServiceExt;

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

    /// HTTP port (only with --transport http)
    #[arg(long, default_value = "3000")]
    port: u16,

    /// Repository path
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Log to stderr so stdout stays clean for JSON-RPC
    eprintln!(
        "lory-mcp: starting MCP server (transport: {})",
        cli.transport
    );

    let server = LoryServer::new(&cli.repo)?;

    match cli.transport.as_str() {
        "stdio" => {
            let transport = rmcp::transport::io::stdio();
            let service = server.serve(transport).await?;
            service.waiting().await?;
        }
        other => {
            eprintln!("lory-mcp: unsupported transport: {other}");
            eprintln!("Currently only 'stdio' is supported.");
            std::process::exit(1);
        }
    }

    Ok(())
}
