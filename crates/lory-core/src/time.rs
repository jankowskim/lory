//! Timestamp helpers shared across lory-core, the CLI and the MCP server.
//!
//! lory moved from chrono to jiff (lory-sdhz, RUSTSEC-2026-0543). Every
//! string lory emits or stores must stay byte-identical to what chrono
//! produced, because:
//!
//! - `index.db` stores commit timestamps as RFC 3339 text and existing
//!   databases are reused across upgrades;
//! - JSON/JSONL output (`lory export`, MCP responses) is consumed by tools
//!   that may compare or diff it.
//!
//! chrono printed fractional seconds with "AutoSi" precision (none, 3, 6 or
//! 9 digits) and used `+00:00` from `to_rfc3339()` but `Z` from serde. jiff
//! defaults to the minimum number of digits, so the helpers below pin the
//! precision explicitly. Always format timestamps through this module rather
//! than through `Display`.
//!
//! The output matches chrono for years 0000..=9999. Before year 0, chrono
//! wrote four-digit signed years (`-0042`) and jiff writes the six-digit
//! ISO 8601 form (`-000042`). jiff also stops at 9999-12-30T22:00:00Z, where
//! chrono went further. Neither difference is reachable from git, whose
//! commit timestamps are unsigned seconds since 1970.

use std::fmt;

pub use jiff::civil::Date;
pub use jiff::{SignedDuration, Timestamp};

use jiff::tz::Offset;

const SECONDS_PER_DAY: i64 = 86_400;

/// The current time.
#[must_use]
pub fn now() -> Timestamp {
    Timestamp::now()
}

/// The current calendar date in UTC.
#[must_use]
pub fn today_utc() -> Date {
    utc_date(now())
}

/// The UTC calendar date of `ts`.
#[must_use]
pub fn utc_date(ts: Timestamp) -> Date {
    Offset::UTC.to_datetime(ts).date()
}

/// Midnight UTC at the start of `date`.
///
/// # Errors
///
/// Returns an error if the instant falls outside jiff's supported range
/// (years -9999..=9999), which cannot happen for dates jiff can represent
/// except at the extreme lower bound.
pub fn utc_midnight(date: Date) -> Result<Timestamp, jiff::Error> {
    Offset::UTC.to_timestamp(date.to_datetime(jiff::civil::Time::midnight()))
}

/// Number of fractional-second digits chrono's `SecondsFormat::AutoSi`
/// would print: none for whole seconds, otherwise 3, 6 or 9 digits.
fn autosi_precision(ts: Timestamp) -> usize {
    // Pre-epoch timestamps report a negative sub-second part. The civil
    // fraction is 1e9 - |n|, which has the same divisibility by 1e3 and 1e6
    // as |n|, so the absolute value picks the same precision.
    let nanos = ts.subsec_nanosecond().unsigned_abs();
    if nanos == 0 {
        0
    } else if nanos.is_multiple_of(1_000_000) {
        3
    } else if nanos.is_multiple_of(1_000) {
        6
    } else {
        9
    }
}

/// RFC 3339 with a `+00:00` offset, identical to chrono's
/// `DateTime<Utc>::to_rfc3339()` (e.g. `2024-03-15T10:30:00+00:00`).
///
/// This is the format stored in `index.db` and emitted in JSON fields such
/// as stale and coverage reports.
#[must_use]
pub fn to_rfc3339(ts: Timestamp) -> String {
    format!(
        "{:.*}",
        autosi_precision(ts),
        ts.display_with_offset(Offset::UTC)
    )
}

/// RFC 3339 with a `Z` suffix, identical to chrono's serde output for
/// `DateTime<Utc>` (e.g. `2024-03-15T10:30:00Z`).
#[must_use]
pub fn to_rfc3339_z(ts: Timestamp) -> String {
    format!("{:.*}", autosi_precision(ts), ts)
}

/// Parse an RFC 3339 timestamp with any UTC offset (`Z`, `+00:00`,
/// `-05:00`, ...) into an instant.
///
/// # Errors
///
/// Returns jiff's parse error if `s` is not a timestamp with an offset.
pub fn parse_rfc3339(s: &str) -> Result<Timestamp, jiff::Error> {
    s.parse()
}

/// Display adapter printing the UTC calendar date as `YYYY-MM-DD`.
///
/// Replaces chrono's `timestamp.format("%Y-%m-%d")`.
#[must_use]
pub fn format_date(ts: Timestamp) -> impl fmt::Display {
    utc_date(ts)
}

/// `ts` minus `days` whole 24-hour days, saturating at the earliest
/// representable instant.
///
/// chrono panicked (`DateTime - TimeDelta overflowed`) when a cutoff such as
/// `--older-than-days 4000000000` reached past its range. Saturating keeps
/// the meaning of a cutoff, since nothing is older than the earliest instant.
#[must_use]
pub fn days_before(ts: Timestamp, days: u64) -> Timestamp {
    i64::try_from(days)
        .ok()
        .and_then(|d| d.checked_mul(SECONDS_PER_DAY))
        .and_then(|secs| ts.checked_sub(SignedDuration::from_secs(secs)).ok())
        .unwrap_or(Timestamp::MIN)
}

/// Whole seconds elapsed from `earlier` to `later`, truncated toward zero
/// (negative when `later` is before `earlier`). Matches chrono's
/// `later.signed_duration_since(earlier).num_seconds()`.
#[must_use]
pub fn seconds_between(earlier: Timestamp, later: Timestamp) -> i64 {
    later.duration_since(earlier).as_secs()
}

/// Whole days elapsed from `earlier` to `later`, truncated toward zero.
/// Matches chrono's `signed_duration_since(..).num_days()`.
#[must_use]
pub fn days_between(earlier: Timestamp, later: Timestamp) -> i64 {
    seconds_between(earlier, later) / SECONDS_PER_DAY
}

/// Serde adapter for `Timestamp` fields that must serialize exactly like
/// chrono's `DateTime<Utc>` (`Z` suffix, AutoSi fractional digits).
/// Deserialization accepts any RFC 3339 timestamp with an offset.
pub(crate) mod serde_rfc3339_z {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(ts: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::to_rfc3339_z(*ts))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Timestamp, D::Error> {
        Timestamp::deserialize(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn rfc3339_whole_seconds_uses_plus_zero_offset() {
        assert_eq!(
            to_rfc3339(ts("2024-03-15T10:30:00Z")),
            "2024-03-15T10:30:00+00:00"
        );
    }

    #[test]
    fn rfc3339_fraction_uses_autosi_digit_groups() {
        assert_eq!(
            to_rfc3339(ts("2024-03-15T10:30:00.12Z")),
            "2024-03-15T10:30:00.120+00:00"
        );
        assert_eq!(
            to_rfc3339(ts("2024-03-15T10:30:00.1234Z")),
            "2024-03-15T10:30:00.123400+00:00"
        );
        assert_eq!(
            to_rfc3339(ts("2024-03-15T10:30:00.1234567Z")),
            "2024-03-15T10:30:00.123456700+00:00"
        );
    }

    #[test]
    fn rfc3339_z_matches_chrono_serde_shape() {
        assert_eq!(
            to_rfc3339_z(ts("2024-03-15T10:30:00Z")),
            "2024-03-15T10:30:00Z"
        );
        assert_eq!(
            to_rfc3339_z(ts("2024-03-15T10:30:00.5Z")),
            "2024-03-15T10:30:00.500Z"
        );
    }

    #[test]
    fn rfc3339_pre_epoch_fraction() {
        assert_eq!(
            to_rfc3339(ts("1969-12-31T23:59:59.5Z")),
            "1969-12-31T23:59:59.500+00:00"
        );
    }

    #[test]
    fn parse_accepts_any_offset_and_normalises_to_utc() {
        assert_eq!(
            parse_rfc3339("2024-03-15T12:30:00+02:00").unwrap(),
            ts("2024-03-15T10:30:00Z")
        );
        assert!(parse_rfc3339("2024-03-15").is_err());
        assert!(parse_rfc3339("not a timestamp").is_err());
    }

    #[test]
    fn format_date_uses_utc_calendar_day() {
        assert_eq!(
            format_date(ts("2024-03-15T23:59:59-05:00")).to_string(),
            "2024-03-16"
        );
    }

    #[test]
    fn days_before_saturates_instead_of_panicking() {
        let t = ts("2024-03-15T10:30:00Z");
        assert_eq!(days_before(t, 1), ts("2024-03-14T10:30:00Z"));
        assert_eq!(days_before(t, 4_000_000_000), Timestamp::MIN);
        assert_eq!(days_before(t, u64::MAX), Timestamp::MIN);
    }

    #[test]
    fn day_and_second_differences_truncate_toward_zero() {
        let a = ts("2024-03-15T00:00:00Z");
        let b = ts("2024-03-16T23:59:59Z");
        assert_eq!(days_between(a, b), 1);
        assert_eq!(days_between(b, a), -1);
        assert_eq!(seconds_between(a, ts("2024-03-15T00:00:00.9Z")), 0);
    }

    #[test]
    fn utc_midnight_is_start_of_day() {
        let d = jiff::civil::date(2024, 1, 1);
        assert_eq!(utc_midnight(d).unwrap(), ts("2024-01-01T00:00:00Z"));
    }
}
