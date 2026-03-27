//! Shared output utilities for CLI and MCP formatters.
//!
//! Contains security-critical functions (sanitization, token budget) that must
//! behave identically across all output paths. Centralised here to prevent
//! fix-gap risk from copy-pasted implementations.

/// Strip ASCII control characters that could inject terminal escape sequences.
///
/// Preserves newline (0x0A) and tab (0x09) but removes everything else in
/// the 0x00–0x1F range plus DEL (0x7F). This prevents ANSI escape sequences
/// (which start with ESC = 0x1B) from reaching the terminal.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|&c| !c.is_ascii_control() || c == '\n' || c == '\t')
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_ansi_escape_sequences() {
        let input = "\x1b[31mRED\x1b[0m normal";
        assert_eq!(sanitize(input), "[31mRED[0m normal");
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
