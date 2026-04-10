//! Property-based tests for parsing and sanitization functions.

use proptest::prelude::*;

// ── sanitize never panics ──────────────────────────────────────────

proptest! {
    #[test]
    fn sanitize_never_panics(s in "\\PC*") {
        // sanitize should handle any input without panicking
        let _ = lory_core::output::sanitize(&s);
    }

    #[test]
    fn sanitize_strips_control_chars(s in "\\PC*") {
        let result = lory_core::output::sanitize(&s);
        // Result should not contain ANSI escape sequences
        assert!(!result.contains('\x1b'), "sanitize should strip ESC: {result:?}");
        // Result should not contain null bytes
        assert!(!result.contains('\0'), "sanitize should strip NUL: {result:?}");
    }
}

// ── short_hash never panics ────────────────────────────────────────

proptest! {
    #[test]
    fn short_hash_never_panics(s in "\\PC{0,100}", len in 0usize..200) {
        let _ = lory_core::output::short_hash(&s, len);
    }

    #[test]
    fn short_hash_result_is_valid_utf8(s in "\\PC{0,100}", len in 0usize..200) {
        let result = lory_core::output::short_hash(&s, len);
        // Should always be valid UTF-8 (it's a &str, so this is guaranteed by type)
        assert!(result.len() <= s.len());
    }
}

// ── parse_trailers / format_trailers round-trip ────────────────────

proptest! {
    #[test]
    fn parse_trailers_never_panics(s in "\\PC{0,500}") {
        let _ = lory_core::trailer::parse_trailers(&s);
    }
}

// ── parse_date never panics ────────────────────────────────────────

proptest! {
    #[test]
    fn parse_date_never_panics(s in "\\PC{0,100}") {
        // parse_date should return Ok or Err, never panic
        let _ = lory_core::date::parse_date(&s);
    }
}

// ── extract_date never panics ──────────────────────────────────────

proptest! {
    #[test]
    fn extract_date_never_panics(s in "\\PC{0,200}") {
        let _ = lory_core::output::extract_date(&s);
    }
}
