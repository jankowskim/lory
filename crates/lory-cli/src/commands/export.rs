//! `lory export` — export decision context as JSONL or human-readable text.
//!
//! Useful for sharing decision context between repos, archiving, or piping into
//! external tools. Default format is JSONL (one JSON object per line).

use std::collections::HashSet;

use super::Format;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// File paths to export context for (default: entire repo)
    #[arg(default_value = ".")]
    pub paths: Vec<String>,

    /// Only include atoms after this date (e.g. 2024-01-01, yesterday, '2 weeks ago')
    #[arg(long)]
    pub since: Option<String>,

    /// Filter by trailer type: constraint, rejection, directive (default: all)
    #[arg(long)]
    pub trailer_type: Option<TrailerFilter>,

    /// Output format (default: json for JSONL)
    #[arg(long, value_enum, default_value_t = Format::Json)]
    pub format: Format,
}

/// Supported trailer type filters for export.
#[derive(Debug, Clone, clap::ValueEnum)]
pub enum TrailerFilter {
    Constraint,
    Rejection,
    Directive,
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    use lory_core::export::{ExportFormat, MAX_EXPORT_ATOMS, TrailerTypeFilter, format_atom};
    use std::io::Write as _;

    let since_dt = super::parse_since(&args.since)?;

    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root)?;

    let opts = lory_core::query::engine::QueryOpts {
        max_tokens: Some(128_000), // large but bounded; MAX_EXPORT_ATOMS caps output
        since: since_dt,
    };

    // Map CLI-local enums to the lory-core shared export types.
    // The CLI Format enum covers more than just export (Json/Human), so we
    // translate rather than consume it directly. Exhaustive match so a new
    // `Format` variant forces a compile error here instead of silently
    // falling through to Human (lory-jj2f).
    let export_format = match args.format {
        Format::Json => ExportFormat::Json,
        Format::Human => ExportFormat::Human,
        Format::Compact => ExportFormat::Compact,
    };
    let trailer_filter = args.trailer_type.as_ref().map(|tt| match tt {
        TrailerFilter::Constraint => TrailerTypeFilter::Constraint,
        TrailerFilter::Rejection => TrailerTypeFilter::Rejection,
        TrailerFilter::Directive => TrailerTypeFilter::Directive,
    });

    // Deduplicate atoms across query paths by commit hash. The MCP adapter
    // doesn't need this because it takes a single path; the CLI does
    // because it accepts multiple paths that may overlap.
    let mut seen = HashSet::new();
    let mut atom_count: usize = 0;
    let mut truncated = false;
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();

    'outer: for qp in &query_paths {
        let result = engine.context(qp, &opts)?;
        for sa in &result.atoms {
            if !seen.insert(sa.atom.commit_hash.clone()) {
                continue;
            }

            let mut buf = String::new();
            let emitted = format_atom(&mut buf, sa, export_format, trailer_filter)?;
            if !emitted {
                continue;
            }

            atom_count += 1;
            if atom_count > MAX_EXPORT_ATOMS {
                truncated = true;
                break 'outer;
            }

            // Json format always ends in a newline; human format does too.
            // Use write! to avoid println adding a second newline after Json.
            write!(stdout, "{buf}").map_err(|source| {
                lory_core::LoryError::Export(lory_core::export::ExportFormatError::Io {
                    context: "write export output",
                    source,
                })
            })?;
        }
    }

    if truncated {
        eprintln!("{}", lory_core::export::truncation_notice());
    }

    Ok(())
}
