//! Output formatters for lory CLI commands.
//!
//! Implements the three output formats from spec Section 7.3:
//! - **Human**: Rich, readable text with unicode decorators
//! - **JSON**: Serialized `Vec<LoryAtom>` via `serde_json`
//! - **Compact**: Minimal high-density text for agent context windows
//!
//! # Security
//!
//! Human and compact formatters strip ASCII control characters (0x00–0x1F
//! except newline/tab) from commit messages to prevent terminal escape
//! sequence injection. JSON output is safe because `serde_json` escapes
//! control characters to `\uXXXX` sequences.

mod atoms;
mod constraints;
mod coverage;
mod directives;
mod rejections;
mod review;
#[cfg(test)]
mod tests;

pub use atoms::format_atoms_scored;
pub use constraints::format_constraints;
pub use coverage::format_coverage;
pub use directives::format_directives;
pub use rejections::format_rejections;
pub use review::format_review_report;

// Re-exports from lory-core::output
pub use lory_core::output::apply_token_budget;

use super::Format;

/// Format the "no results" message for a given path.
pub fn format_no_results(paths: &str, format: Format) -> String {
    match format {
        Format::Json => "[]".to_string(),
        Format::Human | Format::Compact => {
            format!("No lory context found for {paths}")
        }
    }
}

/// Format the "no results" message for a named query type.
pub fn format_no_results_named(query_type: &str, paths: &str, format: Format) -> String {
    match format {
        Format::Json => "[]".to_string(),
        Format::Human | Format::Compact => {
            format!("No {query_type} found for {paths}")
        }
    }
}
