//! Shared text utilities used across modules.

use std::collections::HashSet;
use std::sync::OnceLock;

/// Stop words excluded from keyword extraction.
const STOP_WORDS_LIST: &[&str] = &[
    "the", "that", "with", "from", "this", "will", "have", "been", "were", "they", "their",
    "there", "what", "when", "where", "which", "about", "into", "more", "some", "than", "them",
    "then", "these", "would", "could", "should", "does", "each", "other", "also", "just", "only",
    "very", "after", "before",
    // 3-letter stop words (added when minimum keyword length was lowered to 3)
    "are", "was", "has", "had", "not", "but", "can", "all", "her", "his", "its", "our", "who",
    "how", "any", "may", "use", "way", "own", "too", "new", "old", "get", "set", "put", "let",
    "run", "try", "add", "yet", "now", "say", "got", "did", "few", "big", "one", "two", "per",
    "via", "due", "etc", "see", "and", "the", "for",
];

/// Returns the stop-words set, initialised once on first access.
fn stop_words() -> &'static HashSet<&'static str> {
    static STOP_WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    STOP_WORDS.get_or_init(|| STOP_WORDS_LIST.iter().copied().collect())
}

/// Check whether a keyword matches a set of corpus tokens.
///
/// Keywords are pre-normalized by [`extract_keywords`] (hyphens → underscores),
/// and corpus tokens are typically produced by splitting on non-alphanumeric
/// characters, so both sides use a consistent representation.  For a plain
/// keyword the check is a single set lookup.  For a compound keyword like
/// `rate_limit`, we also check whether **all** sub-parts appear individually
/// in the corpus (e.g. `rate` and `limit`).
pub(crate) fn keyword_matches(kw: &str, corpus_words: &HashSet<&str>) -> bool {
    // Direct hit (covers the common case — single-word keywords).
    if corpus_words.contains(kw) {
        return true;
    }
    // Compound keyword: check whether every sub-part appears in the corpus.
    if kw.contains('_')
        && kw
            .split('_')
            .all(|part| part.len() > 2 && corpus_words.contains(part))
    {
        return true;
    }
    false
}

/// Extract significant keywords from a string for matching.
///
/// Filters out words < 3 chars and stop words. Normalizes hyphens to
/// underscores for consistent comparison.
pub(crate) fn extract_keywords(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split_whitespace()
        .filter_map(|word| {
            let lower = word.to_lowercase();
            let trimmed = lower.trim_matches(|c: char| !c.is_alphanumeric());
            if trimmed.len() < 3 {
                return None;
            }
            // Normalize hyphens to underscores so compound words like "pre-commit"
            // match stop-word entries like "pre_commit" regardless of separator.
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
        // Words < 3 chars are dropped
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

    #[test]
    fn extract_keywords_deduplicates() {
        let kw = extract_keywords("database database migration migration");
        assert_eq!(kw, vec!["database", "migration"]);
    }

    // ── keyword_matches ─────────────────────────────────────────────

    #[test]
    fn keyword_matches_direct_hit() {
        let corpus: HashSet<&str> = ["rate", "limit", "timeout"].into_iter().collect();
        assert!(keyword_matches("rate", &corpus));
        assert!(keyword_matches("timeout", &corpus));
        assert!(!keyword_matches("missing", &corpus));
    }

    #[test]
    fn keyword_matches_compound_all_parts_present() {
        let corpus: HashSet<&str> = ["rate", "limit", "values"].into_iter().collect();
        assert!(keyword_matches("rate_limit", &corpus));
    }

    #[test]
    fn keyword_matches_compound_partial_miss() {
        let corpus: HashSet<&str> = ["rate", "adjustment"].into_iter().collect();
        assert!(!keyword_matches("rate_limit", &corpus));
    }

    #[test]
    fn keyword_matches_compound_short_part_rejected() {
        // "go" is only 2 chars, so the compound check should fail even
        // though both parts appear in the corpus.
        let corpus: HashSet<&str> = ["go", "fast"].into_iter().collect();
        assert!(!keyword_matches("go_fast", &corpus));
    }

    #[test]
    fn three_char_domain_terms_kept() {
        let kw = extract_keywords("the API uses SQL and TLS for DNS");
        assert!(kw.contains(&"api".to_string()));
        assert!(kw.contains(&"sql".to_string()));
        assert!(kw.contains(&"tls".to_string()));
        assert!(kw.contains(&"dns".to_string()));
        // "the" and "and" and "for" are stop words
        assert!(!kw.contains(&"the".to_string()));
        assert!(!kw.contains(&"and".to_string()));
        assert!(!kw.contains(&"for".to_string()));
    }
}
