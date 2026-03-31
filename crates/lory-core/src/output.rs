//! Shared output utilities for CLI and MCP formatters.
//!
//! Contains security-critical functions (sanitization, token budget) that must
//! behave identically across all output paths. Centralised here to prevent
//! fix-gap risk from copy-pasted implementations.

/// Strip ANSI escape sequences and control characters from untrusted output.
///
/// Handles CSI sequences (ESC [ ... letter), bare ESC, ASCII control chars
/// (0x00–0x1F except newline and tab), and C1 control chars (U+0080–U+009F).
///
/// Returns `Cow::Borrowed` when the input is already clean (no allocation),
/// or `Cow::Owned` with a freshly sanitized string otherwise.
pub fn sanitize(s: &str) -> std::borrow::Cow<'_, str> {
    // Fast path: pre-scan to check if any characters need stripping.
    let needs_sanitize = s.chars().any(|c| {
        c == '\x1b'
            || (c.is_ascii_control() && c != '\n' && c != '\t')
            || ('\u{0080}'..='\u{009F}').contains(&c)
            || matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
    });

    if !needs_sanitize {
        return std::borrow::Cow::Borrowed(s);
    }

    // Slow path: allocate and filter.
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip ESC and the entire CSI sequence (ESC [ ... terminal_letter)
            if chars.peek() == Some(&'[') {
                chars.next(); // consume [
                // consume until we hit a letter (the CSI terminator)
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            // OSC (']'), DCS ('P'), APC ('_'), PM ('^') — consume until BEL or ST (ESC \)
            else if matches!(chars.peek(), Some(']' | 'P' | '_' | '^')) {
                chars.next(); // consume the introducer character
                while let Some(&next) = chars.peek() {
                    if next == '\x07' {
                        chars.next(); // consume BEL terminator
                        break;
                    }
                    if next == '\x1b' {
                        chars.next(); // consume ESC
                        if chars.peek() == Some(&'\\') {
                            chars.next(); // consume \ (ST terminator)
                        }
                        break;
                    }
                    chars.next(); // consume body character
                }
            }
            // If not CSI/OSC/DCS/APC/PM, just skip the ESC
            continue;
        }
        // Filter other ASCII control chars (except newline/tab)
        if c.is_ascii_control() && c != '\n' && c != '\t' {
            continue;
        }
        // Filter C1 control chars (U+0080 to U+009F)
        if ('\u{0080}'..='\u{009F}').contains(&c) {
            continue;
        }
        // Filter Unicode BiDi control characters
        if matches!(c,
            '\u{200B}'..='\u{200F}' |  // zero-width chars + LRM/RLM
            '\u{202A}'..='\u{202E}' |  // BiDi embeddings/overrides
            '\u{2066}'..='\u{2069}' |  // BiDi isolates
            '\u{FEFF}'                  // zero-width no-break space / BOM
        ) {
            continue;
        }
        result.push(c);
    }
    std::borrow::Cow::Owned(result)
}

/// Approximate chars per token (conservative, from spec Section 7.2).
const CHARS_PER_TOKEN: u32 = 4;

/// Truncate output to fit within a token budget.
///
/// If the output exceeds the budget, truncates and appends a summary.
/// Returns the original string if it fits within budget.
///
/// Truncation is UTF-8 safe — it never splits a multi-byte character.
pub fn apply_token_budget(output: String, max_tokens: u32) -> String {
    let max_bytes = (max_tokens.saturating_mul(CHARS_PER_TOKEN)) as usize;
    if output.len() <= max_bytes {
        return output;
    }
    let notice = "\n... (output truncated to fit token budget)";
    let available = max_bytes.saturating_sub(notice.len());
    // Find the last char boundary at or before `available` to avoid
    // panicking on multi-byte UTF-8 sequences.
    let safe_end = floor_char_boundary(&output, available);
    // Prefer cutting at a line boundary for cleaner output.
    let cut_point = output[..safe_end].rfind('\n').unwrap_or(safe_end);
    format!("{}{notice}", &output[..cut_point])
}

/// Find the largest byte index `<= pos` that is a char boundary.
///
/// Equivalent to `str::floor_char_boundary` (stable in Rust 1.82+).
pub fn floor_char_boundary(s: &str, pos: usize) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    let mut i = pos;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Extract the first `len` characters of a commit hash for display.
///
/// Returns the full hash if it is shorter than `len`.
#[must_use]
pub fn short_hash(hash: &str, len: usize) -> &str {
    &hash[..len.min(hash.len())]
}

/// Extract the YYYY-MM-DD date portion from an RFC 3339 timestamp string.
///
/// Returns the full string if no T separator is found.
#[must_use]
pub fn extract_date(timestamp: &str) -> &str {
    timestamp.split('T').next().unwrap_or(timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_ansi_escape_sequences() {
        let input = "\x1b[31mRED\x1b[0m normal";
        assert_eq!(sanitize(input), "RED normal");
    }

    #[test]
    fn sanitize_preserves_newline_and_tab() {
        let input = "line1\nline2\ttab";
        assert_eq!(sanitize(input), input);
    }

    #[test]
    fn sanitize_strips_null_bytes() {
        let input = "before\x00after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_preserves_unicode() {
        let input = "日本語 émojis";
        assert_eq!(sanitize(input), input);
    }

    #[test]
    fn sanitize_strips_osc_sequence_with_bel() {
        // OSC: ESC ] ... BEL
        let input = "before\x1b]0;evil title\x07after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_osc_sequence_with_st() {
        // OSC: ESC ] ... ESC backslash (ST)
        let input = "before\x1b]0;evil title\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_dcs_sequence() {
        // DCS: ESC P ... ST
        let input = "before\x1bPmalicious\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_apc_sequence() {
        // APC: ESC _ ... ST
        let input = "before\x1b_payload\x07after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_pm_sequence() {
        // PM: ESC ^ ... ST
        let input = "before\x1b^payload\x1b\\after";
        assert_eq!(sanitize(input), "beforeafter");
    }

    #[test]
    fn sanitize_strips_bidi_and_zero_width_chars() {
        // BiDi overrides and zero-width characters must be stripped
        let input = "hello\u{202A}\u{202E}\u{200B}\u{FEFF}\u{2066}world";
        assert_eq!(sanitize(input), "helloworld");
    }

    #[test]
    fn apply_token_budget_returns_short_output_unchanged() {
        let output = "short".to_string();
        assert_eq!(apply_token_budget(output.clone(), 100), output);
    }

    #[test]
    fn apply_token_budget_truncates_long_output() {
        let output = "a\nb\nc\nd\ne\nf\n".to_string();
        let result = apply_token_budget(output, 2);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn apply_token_budget_does_not_panic_on_multibyte_utf8() {
        let output = "日本語テスト".to_string();
        let result = apply_token_budget(output, 1);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn floor_char_boundary_finds_safe_boundary() {
        let s = "日本語"; // 9 bytes: 3+3+3
        assert_eq!(floor_char_boundary(s, 0), 0);
        assert_eq!(floor_char_boundary(s, 1), 0);
        assert_eq!(floor_char_boundary(s, 3), 3);
        assert_eq!(floor_char_boundary(s, 5), 3);
        assert_eq!(floor_char_boundary(s, 9), 9);
        assert_eq!(floor_char_boundary(s, 100), 9);
    }
}
