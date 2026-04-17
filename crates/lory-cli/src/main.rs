//! lory CLI — the command-line interface for querying and authoring decision records.
//!
//! This binary is a thin adapter over `lory-core`. All business logic lives in
//! the library crate; this crate handles argument parsing and output formatting.
//! See spec Section 8 (CLI Interface) for the full command reference.

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod commands;
mod output_style;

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
    ///
    /// `global = true` means the flag can appear anywhere on the command
    /// line (before or after the subcommand) rather than only in the
    /// `lory --quiet <cmd>` form (lory-h33c). Today only `init` threads
    /// it through; other subcommands inherit the flag but ignore it
    /// until they too gain quiet-mode plumbing.
    #[arg(long, short = 'q', global = true)]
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
    /// Generate shell completions for bash, zsh, fish, elvish, or powershell
    Completions(commands::completions::Args),
}

fn main() {
    // Restore SIGPIPE's default disposition on Unix so `lory ... | head`
    // or `lory ... | less` (followed by `q`) exits cleanly on
    // BrokenPipe instead of panicking with a Rust stack trace. Rust's
    // default SIGPIPE handling ignores the signal and converts writes
    // into `ErrorKind::BrokenPipe`, which `println!` then panics on —
    // the least-Unix-friendly default possible (lory-04gu). Must run
    // BEFORE any I/O or the signal may already have been delivered.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    // Initialize tracing subscriber so warnings from lory-core are visible.
    // Default to WARN level. LORY_LOG (project-specific) takes precedence
    // over RUST_LOG (conventional Rust env var) so users who set either
    // get the expected behaviour; previously only LORY_LOG was honored
    // and `RUST_LOG=debug lory ...` silently did nothing (lory-4he6).
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("LORY_LOG")
                .or_else(|_| EnvFilter::try_from_env("RUST_LOG"))
                .unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .without_time()
        .init();

    let cli = Cli::parse();

    match run(&cli) {
        Ok(commands::CommandOutcome::Success) => {}
        Ok(commands::CommandOutcome::Findings) => std::process::exit(1),
        Err(e) => {
            eprintln!("error: {e}");
            let mut source = std::error::Error::source(&e);
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            std::process::exit(2);
        }
    }
}

fn run(cli: &Cli) -> Result<commands::CommandOutcome, lory_core::LoryError> {
    use commands::CommandOutcome;
    match cli.command {
        Commands::Context(ref args) => {
            commands::context::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Constraints(ref args) => {
            commands::constraints::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Rejected(ref args) => {
            commands::rejected::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Directives(ref args) => {
            commands::directives::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Coverage(ref args) => {
            commands::coverage::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Stale(ref args) => commands::stale::run(args, cli.no_index),
        Commands::Review(ref args) => commands::review::run(args, cli.no_index),
        Commands::Commit(ref args) => commands::commit::run(args).map(|()| CommandOutcome::Success),
        Commands::Validate(ref args) => commands::validate::run(args),
        Commands::Backfill(ref args) => {
            commands::backfill::run(args).map(|()| CommandOutcome::Success)
        }
        Commands::Export(ref args) => {
            commands::export::run(args, cli.no_index).map(|()| CommandOutcome::Success)
        }
        Commands::Preflight(ref args) => commands::preflight::run(args, cli.no_index),
        Commands::Init(ref args) => {
            commands::init::run(args, cli.quiet).map(|()| CommandOutcome::Success)
        }
        Commands::Doctor(ref args) => commands::doctor::run(args),
        Commands::Completions(ref args) => {
            commands::completions::run(args);
            Ok(CommandOutcome::Success)
        }
    }
}
