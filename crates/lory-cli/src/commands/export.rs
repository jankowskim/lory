//! `lory export` — export decision context as JSONL or human-readable text.
//!
//! Useful for sharing decision context between repos, archiving, or piping into
//! external tools. Default format is JSONL (one JSON object per line).

use std::collections::HashSet;

use lory_core::output::{sanitize, short_hash};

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
    let since_dt = super::parse_since(&args.since)?;

    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;
    let query_paths = super::normalize_query_paths(&args.paths, &repo_root)?;

    let opts = lory_core::query::engine::QueryOpts {
        max_tokens: Some(128_000), // large but bounded; MAX_EXPORT_ATOMS caps output
        since: since_dt,
    };

    // Deduplicate atoms across query paths by commit hash
    let mut seen = HashSet::new();
    const MAX_EXPORT_ATOMS: usize = 5000;
    let mut atom_count: usize = 0;
    let mut truncated = false;

    'outer: for qp in &query_paths {
        let result = engine.context(qp, &opts)?;
        for sa in &result.atoms {
            let atom = &sa.atom;

            // Skip duplicates from overlapping paths
            if !seen.insert(atom.commit_hash.clone()) {
                continue;
            }

            // Apply trailer type filter
            if let Some(ref tt) = args.trailer_type {
                let has_matching = match tt {
                    TrailerFilter::Constraint => !atom.constraints.is_empty(),
                    TrailerFilter::Rejection => !atom.rejected.is_empty(),
                    TrailerFilter::Directive => !atom.directives.is_empty(),
                };
                if !has_matching {
                    continue;
                }
            }

            atom_count += 1;
            if atom_count > MAX_EXPORT_ATOMS {
                truncated = true;
                break 'outer;
            }

            match args.format {
                Format::Json => {
                    let json = serde_json::to_string(atom).map_err(|e| {
                        lory_core::LoryError::Other(format!(
                            "JSON serialization failed for {}: {e}",
                            atom.commit_hash
                        ))
                    })?;
                    println!("{json}");
                }
                _ => {
                    let short = short_hash(&atom.commit_hash, 7);
                    let date = atom.timestamp.format("%Y-%m-%d");
                    println!("[{date} {short}] {}", sanitize(&atom.intent));
                    for c in &atom.constraints {
                        println!("  C: {}", sanitize(c));
                    }
                    for r in &atom.rejected {
                        println!(
                            "  R: {} \u{2192} {}",
                            sanitize(&r.alternative),
                            sanitize(&r.reason)
                        );
                    }
                    for d in &atom.directives {
                        println!("  D: {}", sanitize(d));
                    }
                }
            }
        }
    }

    if truncated {
        eprintln!(
            "Note: Export truncated to {MAX_EXPORT_ATOMS} atoms. Use --since or paths to narrow scope."
        );
    }

    Ok(())
}
