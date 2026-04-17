//! Property-based tests for parsing and sanitization functions.
//!
//! ## Counterexample persistence (lory-3nfx)
//!
//! When a proptest failure shrinks to a minimal counterexample, proptest
//! writes it to `proptest-regressions/*.txt` adjacent to this file. On
//! subsequent runs those inputs are replayed BEFORE the random strategy
//! fires, so CI flakes on one-in-a-million panics become reliably
//! reproducible.
//!
//! **Commit the regressions directory when proptest creates entries.**
//! The workspace `.gitignore` does not exclude `proptest-regressions/`,
//! so any files that appear show up as untracked. When a failing run
//! generates a regression file, `git add` it alongside the fix — the
//! checked-in seed is what guarantees the regression won't recur.
//!
//! Each `proptest!` block below explicitly sets `failure_persistence` to
//! `FileFailurePersistence::SourceParallel("proptest-regressions")` — this
//! matches proptest's current default but pins the behaviour in-tree so a
//! future library change can't silently stop persisting counterexamples.
//!
//! For extra-verbose output during a flaky investigation:
//! `PROPTEST_VERBOSE=1 cargo test -p lory-core --test property_tests`.

use proptest::prelude::*;
use proptest::test_runner::{Config, FileFailurePersistence};

/// Explicit proptest configuration shared by every block in this file.
///
/// Keeps the `failure_persistence` setting visible and pinned; switches to
/// `SourceParallel("proptest-regressions")` so regression files land
/// next to this source file (not in `$CARGO_TARGET_DIR` where they would
/// be wiped on a `cargo clean`).
fn proptest_config() -> Config {
    Config {
        failure_persistence: Some(Box::new(FileFailurePersistence::SourceParallel(
            "proptest-regressions",
        ))),
        ..Config::default()
    }
}

// ── sanitize never panics ──────────────────────────────────────────

proptest! {
    #![proptest_config(proptest_config())]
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
    #![proptest_config(proptest_config())]
    #[test]
    fn short_hash_never_panics(s in "\\PC{0,100}", len in 0usize..200) {
        let _ = lory_core::output::short_hash(&s, len);
    }
}

// ── parse_trailers / format_trailers round-trip ────────────────────

proptest! {
    #![proptest_config(proptest_config())]
    #[test]
    fn parse_trailers_never_panics(s in "\\PC{0,500}") {
        let _ = lory_core::trailer::parse_trailers(&s);
    }
}

// ── parse_date never panics ────────────────────────────────────────

proptest! {
    #![proptest_config(proptest_config())]
    #[test]
    fn parse_date_never_panics(s in "\\PC{0,100}") {
        // parse_date should return Ok or Err, never panic
        let _ = lory_core::date::parse_date(&s);
    }
}

// ── extract_date never panics ──────────────────────────────────────

proptest! {
    #![proptest_config(proptest_config())]
    #[test]
    fn extract_date_never_panics(s in "\\PC{0,200}") {
        let _ = lory_core::output::extract_date(&s);
    }
}

// ── Round-trip and invariant properties ────────────────────────────

proptest! {
    #![proptest_config(proptest_config())]
    /// `sanitize` must be idempotent: sanitize(sanitize(x)) == sanitize(x).
    /// If the output of sanitize still contained characters that sanitize
    /// would strip or rewrite, a second pass would change it — and a caller
    /// that double-sanitizes would see surprising diffs.
    #[test]
    fn sanitize_is_idempotent(s in ".*") {
        let once = lory_core::output::sanitize(&s).into_owned();
        let twice = lory_core::output::sanitize(&once).into_owned();
        prop_assert_eq!(once, twice);
    }

    /// `short_hash(hash, len).len() <= len` for any input.
    /// Also: when input is ASCII (byte len == char len), it's <= min(len, input.len()).
    #[test]
    fn short_hash_respects_len_bound(s in "[a-f0-9]{0,64}", len in 0usize..100) {
        let result = lory_core::output::short_hash(&s, len);
        prop_assert!(result.len() <= len, "short_hash exceeded len: {} > {}", result.len(), len);
        prop_assert!(result.len() <= s.len(), "short_hash exceeded input length");
    }

    /// Every valid RFC3339 date-only string produced by chrono parses successfully.
    #[test]
    fn rfc3339_dates_round_trip(
        year in 1970i32..=2100,
        month in 1u32..=12,
        day in 1u32..=28,
    ) {
        let date = chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap();
        let s = date.format("%Y-%m-%d").to_string();
        let parsed = lory_core::date::parse_date(&s);
        prop_assert!(parsed.is_ok(), "failed to parse {s}");
        prop_assert_eq!(parsed.unwrap(), date);
    }

    /// `parse_trailers(format_trailers(t)) == t` for any vec of valid trailers.
    /// The value regex explicitly excludes leading/trailing whitespace so
    /// every generated input reaches the round-trip assertion — the previous
    /// `.filter()` silently discarded whitespace-edged cases, leaving them
    /// untested. Whitespace-edge behavior is exercised separately below.
    /// NUL bytes are also excluded because the parser strips them (matching
    /// the writer's `sanitize_line`); including `\0` in the generator would
    /// produce inputs that legitimately don't round-trip (lory-oow9).
    #[test]
    fn parse_format_trailers_round_trip(
        trailers in proptest::collection::vec(
            (
                "[A-Za-z][A-Za-z-]{0,20}",
                "[^\\n\\r\\x00\\s][^\\n\\r\\x00]{0,58}[^\\n\\r\\x00\\s]|[^\\n\\r\\x00\\s]",
            ),
            0..5,
        )
    ) {
        let trailers: Vec<lory_core::trailer::Trailer> = trailers
            .into_iter()
            .map(|(k, v)| lory_core::trailer::Trailer { key: k, value: v })
            .collect();

        // Wrap in a minimal commit message so parse_trailers finds them.
        let formatted = lory_core::trailer::format_trailers(&trailers);
        let msg = format!("Subject\n\nBody line\n\n{formatted}");
        let parsed = lory_core::trailer::parse_trailers(&msg);
        prop_assert_eq!(parsed, trailers);
    }

    /// Whitespace-edged values must round-trip through format+parse without
    /// being trimmed or dropped. The formatter inserts `": "` after the key,
    /// so leading whitespace in the value must survive across that boundary.
    #[test]
    fn parse_format_trailers_round_trip_whitespace_edges(
        // At least one non-whitespace char so the value is not effectively empty,
        // surrounded by arbitrary spaces on either side. NUL bytes are
        // excluded from `core` because the parser strips them (lory-oow9);
        // the property about leading/trailing spaces surviving is orthogonal.
        key in "[A-Za-z][A-Za-z-]{0,20}",
        leading in " {0,5}",
        core in "[^\\n\\r\\x00\\s][^\\n\\r\\x00]{0,20}[^\\n\\r\\x00\\s]|[^\\n\\r\\x00\\s]",
        trailing in " {0,5}",
    ) {
        let value = format!("{leading}{core}{trailing}");
        let trailer = lory_core::trailer::Trailer { key: key.clone(), value: value.clone() };
        let formatted = lory_core::trailer::format_trailers(std::slice::from_ref(&trailer));
        let msg = format!("Subject\n\nBody line\n\n{formatted}");
        let parsed = lory_core::trailer::parse_trailers(&msg);
        prop_assert_eq!(parsed, vec![trailer]);
    }
}
