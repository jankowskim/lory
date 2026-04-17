//! Shared export formatting — format atoms for `lory export` / `lory_export`.
//!
//! Both the CLI `lory export` command and the MCP `lory_export` tool need
//! to format the same atoms in the same way, applying the same trailer-type
//! filter and dispatching on the same format enum. Keeping the logic in
//! lory-core lets both adapters be thin passthroughs and prevents
//! per-format or per-filter behavior from drifting between them.

use std::fmt::Write as _;

use crate::atom::LoryAtom;
use crate::output::{format_compact_atom, format_export_atom_human};
use crate::query::engine::ScoredAtom;

/// The soft cap on the number of atoms an export run will emit before
/// signalling truncation to the caller. Shared between CLI and MCP
/// adapters so both enforce the same policy.
pub const MAX_EXPORT_ATOMS: usize = 5000;

/// Output format requested by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// One JSON object per line (JSONL). Default.
    Json,
    /// Human-readable prose form.
    Human,
    /// Token-compact form for agent consumption.
    Compact,
}

/// Which trailer kind must be present on an atom for it to be exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailerTypeFilter {
    Constraint,
    Rejection,
    Directive,
}

impl TrailerTypeFilter {
    /// Does `atom` carry at least one entry of the filtered kind?
    #[must_use]
    pub fn atom_matches(self, atom: &LoryAtom) -> bool {
        match self {
            Self::Constraint => !atom.constraints.is_empty(),
            Self::Rejection => !atom.rejected.is_empty(),
            Self::Directive => !atom.directives.is_empty(),
        }
    }
}

/// Errors from the export path: JSON-serialization failures while
/// formatting an atom, and I/O failures while writing the formatted
/// output to the caller's sink (typically stdout, which hits `BrokenPipe`
/// when a downstream pager or `| head` closes early).
///
/// Keeping this local to the module rather than pushing I/O up to the
/// LoryError catchall was the motivation for removing `LoryError::Io`
/// entirely (lory-q315) — the one call site was here, and this error
/// shape absorbs it cleanly.
#[derive(Debug, thiserror::Error)]
pub enum ExportFormatError {
    /// A JSON-serialization failure while formatting an atom.
    #[error("JSON serialization failed for commit {commit_hash}: {source}")]
    Serialize {
        commit_hash: String,
        #[source]
        source: serde_json::Error,
    },

    /// An I/O failure while writing the formatted output to the sink.
    /// `context` is a short static label describing the operation
    /// ("write export output") so operators can grep the log.
    #[error("export I/O error ({context}): {source}")]
    Io {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// Apply the trailer-type filter and format one atom into `out`.
///
/// Returns `Ok(true)` if the atom was formatted, `Ok(false)` if the
/// trailer filter rejected it (caller should treat it as skipped, not
/// counted against the export cap), or `Err` if JSON serialization
/// failed in `Json` mode.
pub fn format_atom(
    out: &mut String,
    sa: &ScoredAtom,
    format: ExportFormat,
    trailer_filter: Option<TrailerTypeFilter>,
) -> Result<bool, ExportFormatError> {
    let atom = &sa.atom;

    if let Some(filter) = trailer_filter
        && !filter.atom_matches(atom)
    {
        return Ok(false);
    }

    match format {
        ExportFormat::Json => {
            let json = serde_json::to_string(atom).map_err(|e| ExportFormatError::Serialize {
                commit_hash: atom.commit_hash.clone(),
                source: e,
            })?;
            out.push_str(&json);
            out.push('\n');
        }
        ExportFormat::Compact => {
            format_compact_atom(out, atom, sa.compacted);
        }
        ExportFormat::Human => {
            format_export_atom_human(out, atom);
        }
    }

    Ok(true)
}

/// Suggestion-text shown after a truncated export. Centralized so the CLI
/// and MCP adapters emit the same prompt.
#[must_use]
pub fn truncation_notice() -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "Note: Export truncated to {MAX_EXPORT_ATOMS} atoms. \
         Use --since or paths to narrow scope."
    );
    s
}
