//! lory CLI — the command-line interface for querying and authoring decision records.
//!
//! This binary is a thin adapter over `lory-core`. All business logic lives in
//! the library crate; this crate handles argument parsing and output formatting.
//! See spec Section 8 (CLI Interface) for the full command reference.

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod commands;

/// Lory — structured decision records from git commits
#[derive(Debug, Parser)]
#[command(name = "lory")]
#[command(version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Skip index, query git directly (slower)
    #[arg(long, global = true)]
    pub no_index: bool,

    /// Suppress non-essential output (status messages, hints).
    /// Note: currently only affects the `init` subcommand (lory-w4tz).
    #[arg(long, global = true)]
    pub quiet: bool,
}

/// Top-level CLI commands. See spec Section 8 for full descriptions.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Query decision context for given file paths
    Context(commands::context::Args),
    /// List active constraints affecting given paths
    Constraints(commands::constraints::Args),
    /// Show rejected alternatives for given paths
    Rejected(commands::rejected::Args),
    /// Show forward-looking directives for given paths
    Directives(commands::directives::Args),
    /// Report lory coverage statistics for the repository
    Coverage(commands::coverage::Args),
    /// Detect stale assumptions and outdated constraints
    Stale(commands::stale::Args),
    /// Review changes against decision context and report violations
    Review(commands::review::Args),
    /// Author a Lory-enriched commit
    Commit(commands::commit::Args),
    /// Validate a commit message against the Lory trailer protocol
    Validate(commands::validate::Args),
    /// Backfill existing commits with decision context via LLM
    Backfill(commands::backfill::Args),
    /// Initialize lory in the current repository (creates .lory/, appends to AGENTS.md)
    Init(commands::init::Args),
    /// Check the health of the Lory installation
    Doctor(commands::doctor::Args),
    /// Export decision context as JSONL (one JSON object per line)
    Export(commands::export::Args),
    /// Combined pre-PR check (validate + stale + coverage + review)
    Preflight(commands::preflight::Args),
    /// Generate shell completions for bash, zsh, or fish
    Completions(commands::completions::Args),
}

fn main() {
    // Initialize tracing subscriber so warnings from lory-core are visible.
    // Default to WARN level; override with LORY_LOG env var (e.g. LORY_LOG=debug).
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("LORY_LOG").unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .without_time()
        .init();

    let cli = Cli::parse();

    if let Err(e) = run(&cli) {
        // ReviewViolation is an expected validation outcome, not a crash —
        // print without the generic "error:" prefix.
        if matches!(e, lory_core::LoryError::ReviewViolation(_)) {
            eprintln!("{e}");
            std::process::exit(1);
        }

        eprintln!("error: {e}");
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            eprintln!("  caused by: {cause}");
            source = cause.source();
        }
        std::process::exit(2);
    }
}

fn run(cli: &Cli) -> Result<(), lory_core::LoryError> {
    match cli.command {
        Commands::Context(ref args) => commands::context::run(args, cli.no_index),
        Commands::Constraints(ref args) => commands::constraints::run(args, cli.no_index),
        Commands::Rejected(ref args) => commands::rejected::run(args, cli.no_index),
        Commands::Directives(ref args) => commands::directives::run(args, cli.no_index),
        Commands::Coverage(ref args) => commands::coverage::run(args, cli.no_index),
        Commands::Stale(ref args) => commands::stale::run(args, cli.no_index),
        Commands::Review(ref args) => commands::review::run(args, cli.no_index),
        Commands::Commit(ref args) => commands::commit::run(args),
        Commands::Validate(ref args) => commands::validate::run(args),
        Commands::Backfill(ref args) => commands::backfill::run(args),
        Commands::Export(ref args) => commands::export::run(args, cli.no_index),
        Commands::Preflight(ref args) => commands::preflight::run(args, cli.no_index),
        Commands::Init(ref args) => commands::init::run(args, cli.quiet),
        Commands::Doctor(ref args) => commands::doctor::run(args),
        Commands::Completions(ref args) => {
            commands::completions::run(args);
            Ok(())
        }
    }
}
