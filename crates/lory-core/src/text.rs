//! Shared text utilities used across modules.

use std::collections::HashSet;
use std::sync::OnceLock;

/// Stop words excluded from keyword extraction.
const STOP_WORDS_LIST: &[&str] = &[
    "the", "that", "with", "from", "this", "will", "have", "been", "were", "they", "their",
    "there", "what", "when", "where", "which", "about", "into", "more", "some", "than", "them",
    "then", "these", "would", "could", "should", "does", "each", "other", "also", "just", "only",
    "very", "after", "before",
];

/// Returns the stop-words set, initialised once on first access.
fn stop_words() -> &'static HashSet<&'static str> {
    static STOP_WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    STOP_WORDS.get_or_init(|| STOP_WORDS_LIST.iter().copied().collect())
}

/// Extract significant keywords from a string for matching.
///
/// Filters out words < 4 chars and stop words. Normalizes hyphens to
/// underscores for consistent comparison.
pub(crate) fn extract_keywords(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(str::to_lowercase)
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .map(|w| w.replace('-', "_"))
        .filter(|w| w.len() >= 4)
        .filter(|w| !stop_words().contains(w.as_str()))
        .collect()
}
