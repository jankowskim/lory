//! Shared export formatting — format atoms for `lory export` / `lory_export`.
//!
//! Both the CLI `lory export` command and the MCP `lory_export` tool need
//! to format the same atoms in the same way, applying the same trailer-type
//! filter and dispatching on the same format enum. Keeping the logic in
//! lory-core lets both adapters be thin passthroughs and prevents
//! per-format or per-filter behavior from drifting between them.

use std::fmt::Write as _;

use crate::atom::LoryAtom;
use crate::output::{format_compact_atom, format_human_atom};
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

/// Error shape returned by [`format_atom`]. Keeping this local to the
/// module avoids a new LoryError variant for a JSON-serialization failure
/// that callers can format however they like.
#[derive(Debug, thiserror::Error)]
#[error("JSON serialization failed for commit {commit_hash}: {source}")]
pub struct ExportFormatError {
    pub commit_hash: String,
    #[source]
    pub source: serde_json::Error,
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
            let json = serde_json::to_string(atom).map_err(|e| ExportFormatError {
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
            format_human_atom(out, atom);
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
