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

use super::Format;

/// Format the "no results" message for a given path.
///
/// When `query_type` is `None`, uses the generic "lory context" label.
pub fn format_no_results(paths: &str, format: Format) -> String {
    format_no_results_named("lory context", paths, format)
}

/// Format the "no results" message for a named query type.
///
/// JSON is an empty array, which matches `lory context`'s array output.
/// `constraints`, `rejected` and `directives` print objects, so they render
/// their JSON through their own formatter instead (lory-lu9z).
pub fn format_no_results_named(query_type: &str, paths: &str, format: Format) -> String {
    match format {
        Format::Json => "[]".to_string(),
        Format::Human | Format::Compact => {
            format!("No {query_type} found for {paths}")
        }
    }
}
