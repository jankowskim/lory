//! Date parsing utilities shared across CLI and MCP.
//!
//! Supports ISO 8601 dates (YYYY-MM-DD), ISO datetimes (YYYY-MM-DDTHH:MM:SS),
//! and natural language expressions ("yesterday", "2 weeks ago", etc.).

use jiff::ToSpan;
use jiff::civil::{Date, DateTime};

use crate::time::Timestamp;

/// Errors from date parsing.
#[derive(Debug, thiserror::Error)]
pub enum DateError {
    #[error("invalid date {input:?}: {reason}")]
    Parse { input: String, reason: String },

    #[error("date overflow: {0}")]
    Overflow(String),
}

/// Parse a date string that may be ISO 8601 or natural language.
///
/// Accepted formats:
/// - ISO 8601 date: `YYYY-MM-DD`
/// - ISO 8601 datetime: `YYYY-MM-DDTHH:MM:SS`
/// - Natural language: `"today"`, `"yesterday"`, `"last week"`,
///   `"last month"`, `"last year"`, `"<N> <unit> ago"`
///
/// Month/year calculations use calendar arithmetic: when the day does not
/// exist in the target month it is clamped to the month's last day.
pub fn parse_date(s: &str) -> Result<Date, DateError> {
    parse_date_at(s, crate::time::today_utc())
}

/// Same as [`parse_date`] but accepts an explicit `today` anchor instead
/// of reading the clock internally.
///
/// Tests use this variant so natural-language expressions ("yesterday",
/// "2 weeks ago") can be validated without a second clock read
/// racing the one inside the parser — a midnight-UTC flip between the
/// two calls would otherwise produce a one-day mismatch (lory-er3q).
pub fn parse_date_at(s: &str, today: Date) -> Result<Date, DateError> {
    // Try ISO 8601 date
    if let Ok(date) = Date::strptime("%Y-%m-%d", s) {
        return Ok(date);
    }

    // Try ISO 8601 datetime
    if let Ok(dt) = DateTime::strptime("%Y-%m-%dT%H:%M:%S", s) {
        return Ok(dt.date());
    }

    let days_before = |days: i64| {
        today
            .checked_sub(days.days())
            .map_err(|_| DateError::Overflow(format!("{days} days before {today}")))
    };

    let lower = s.trim().to_lowercase();

    // Simple natural language expressions
    match lower.as_str() {
        "today" => return Ok(today),
        "yesterday" => return days_before(1),
        "last week" => return days_before(7),
        "last month" => return Ok(today.checked_sub(1.month()).unwrap_or(today)),
        "last year" => return Ok(today.checked_sub(12.months()).unwrap_or(today)),
        _ => {}
    }

    // "<N> <unit> ago" pattern
    if let Some(rest) = lower.strip_suffix(" ago") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() == 2
            && let Ok(n) = parts[0].parse::<i64>()
        {
            if n <= 0 {
                return Err(DateError::Parse {
                    input: s.to_string(),
                    reason: "number must be positive".to_string(),
                });
            }
            if n > 10_000 {
                return Err(DateError::Parse {
                    input: s.to_string(),
                    reason: format!("value {n} is too large"),
                });
            }
            let days = match parts[1].trim_end_matches('s') {
                "day" => Some(n),
                "week" => Some(n * 7),
                "month" => {
                    return today
                        .checked_sub(n.months())
                        .map_err(|_| DateError::Overflow(format!("{n} months ago")));
                }
                "year" => {
                    return today
                        .checked_sub((n * 12).months())
                        .map_err(|_| DateError::Overflow(format!("{n} years ago")));
                }
                _ => None,
            };
            if let Some(d) = days {
                return days_before(d);
            }
        }
    }

    Err(DateError::Parse {
        input: s.to_string(),
        reason: "expected YYYY-MM-DD, YYYY-MM-DDTHH:MM:SS, or natural language (e.g., 'yesterday', '2 weeks ago')".to_string(),
    })
}

/// Parse an optional date string into a UTC [`Timestamp`], or `None` if absent.
///
/// The parsed date is set to midnight UTC. Validates year range 2005–2100
/// to catch obvious typos.
pub fn parse_since(since: Option<&str>) -> Result<Option<Timestamp>, DateError> {
    let Some(s) = since else { return Ok(None) };
    let date = parse_date(s)?;

    let year = date.year();
    if !(2005..=2100).contains(&year) {
        return Err(DateError::Parse {
            input: s.to_string(),
            reason: "date out of range (2005-2100)".to_string(),
        });
    }

    let ts = crate::time::utc_midnight(date).map_err(|e| DateError::Overflow(e.to_string()))?;
    Ok(Some(ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_iso_date() {
        let d = parse_date("2024-03-15").unwrap();
        assert_eq!(d, jiff::civil::date(2024, 3, 15));
    }

    #[test]
    fn parse_iso_datetime() {
        let d = parse_date("2024-03-15T10:30:00").unwrap();
        assert_eq!(d, jiff::civil::date(2024, 3, 15));
    }

    #[test]
    fn parse_yesterday() {
        // Use parse_date_at with a fixed anchor so the test cannot race
        // against a midnight-UTC rollover between the parser's internal
        // clock read and the test's own (lory-er3q).
        let today = jiff::civil::date(2024, 3, 15);
        let d = parse_date_at("yesterday", today).unwrap();
        assert_eq!(d, jiff::civil::date(2024, 3, 14));
    }

    #[test]
    fn parse_n_weeks_ago() {
        // Fixed anchor avoids the midnight-UTC race (lory-er3q).
        let today = jiff::civil::date(2024, 3, 15);
        let d = parse_date_at("2 weeks ago", today).unwrap();
        assert_eq!(d, jiff::civil::date(2024, 3, 1));
    }

    #[test]
    fn parse_invalid() {
        assert!(parse_date("not a date").is_err());
    }

    #[test]
    fn parse_since_none() {
        assert_eq!(parse_since(None).unwrap(), None);
    }

    #[test]
    fn parse_since_valid() {
        let dt = parse_since(Some("2024-01-01")).unwrap().unwrap();
        assert_eq!(crate::time::utc_date(dt), jiff::civil::date(2024, 1, 1));
    }

    #[test]
    fn parse_since_out_of_range() {
        assert!(parse_since(Some("1990-01-01")).is_err());
        assert!(parse_since(Some("2200-01-01")).is_err());
    }

    #[test]
    fn parse_zero_rejected() {
        assert!(parse_date("0 days ago").is_err());
    }

    #[test]
    fn parse_negative_rejected() {
        assert!(parse_date("-1 days ago").is_err());
    }

    #[test]
    fn parse_date_rejects_huge_values() {
        let result = parse_date("999999999 days ago");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("too large"));
    }
}
