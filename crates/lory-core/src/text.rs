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
    let mut seen = HashSet::new();
    text.split_whitespace()
        .filter_map(|word| {
            let lower = word.to_lowercase();
            let trimmed = lower.trim_matches(|c: char| !c.is_alphanumeric());
            if trimmed.len() < 4 {
                return None;
            }
            let normalized = trimmed.replace('-', "_");
            if stop_words().contains(normalized.as_str()) {
                return None;
            }
            if !seen.insert(normalized.clone()) {
                return None;
            }
            Some(normalized)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input() {
        assert!(extract_keywords("").is_empty());
    }

    #[test]
    fn only_stop_words() {
        assert!(extract_keywords("the with from this will have been").is_empty());
    }

    #[test]
    fn short_words_filtered() {
        // Words < 4 chars are dropped
        assert!(extract_keywords("if at on to do go is am be").is_empty());
    }

    #[test]
    fn hyphen_to_underscore() {
        let kw = extract_keywords("rate-limit");
        assert_eq!(kw, vec!["rate_limit"]);
    }

    #[test]
    fn mixed_content() {
        let kw = extract_keywords("the quick database migration failed silently");
        assert!(kw.contains(&"quick".to_string()));
        assert!(kw.contains(&"database".to_string()));
        assert!(kw.contains(&"migration".to_string()));
        assert!(kw.contains(&"failed".to_string()));
        assert!(kw.contains(&"silently".to_string()));
        // "the" is a stop word
        assert!(!kw.contains(&"the".to_string()));
    }

    #[test]
    fn punctuation_stripped() {
        let kw = extract_keywords("(timeout) [retry] {config}");
        assert_eq!(kw, vec!["timeout", "retry", "config"]);
    }

    #[test]
    fn case_normalized() {
        let kw = extract_keywords("DATABASE Connection POOL");
        assert!(kw.contains(&"database".to_string()));
        assert!(kw.contains(&"connection".to_string()));
        assert!(kw.contains(&"pool".to_string()));
    }

    #[test]
    fn unicode_preserved() {
        let kw = extract_keywords("über configuration");
        assert!(kw.contains(&"über".to_string()));
        assert!(kw.contains(&"configuration".to_string()));
    }

    #[test]
    fn whitespace_variations() {
        let kw = extract_keywords("  timeout\t\tretry  \n  config  ");
        assert_eq!(kw, vec!["timeout", "retry", "config"]);
    }
}
