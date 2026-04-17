//! Date parsing utilities shared across CLI and MCP.
//!
//! Supports ISO 8601 dates (YYYY-MM-DD), ISO datetimes (YYYY-MM-DDTHH:MM:SS),
//! and natural language expressions ("yesterday", "2 weeks ago", etc.).

use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};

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
/// Month/year calculations use calendar arithmetic via chrono::Months.
pub fn parse_date(s: &str) -> Result<NaiveDate, DateError> {
    parse_date_at(s, Utc::now().date_naive())
}

/// Same as [`parse_date`] but accepts an explicit `today` anchor instead
/// of calling `Utc::now()` internally.
///
/// Tests use this variant so natural-language expressions ("yesterday",
/// "2 weeks ago") can be validated without a second `Utc::now()` call
/// racing the one inside the parser — a midnight-UTC flip between the
/// two calls would otherwise produce a one-day mismatch (lory-er3q).
pub fn parse_date_at(s: &str, today: NaiveDate) -> Result<NaiveDate, DateError> {
    // Try ISO 8601 date
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(date);
    }

    // Try ISO 8601 datetime
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
        return Ok(ndt.date());
    }

    let lower = s.trim().to_lowercase();

    // Simple natural language expressions
    match lower.as_str() {
        "today" => return Ok(today),
        "yesterday" => return Ok(today - chrono::Duration::days(1)),
        "last week" => return Ok(today - chrono::Duration::weeks(1)),
        "last month" => return Ok(today.checked_sub_months(Months::new(1)).unwrap_or(today)),
        "last year" => return Ok(today.checked_sub_months(Months::new(12)).unwrap_or(today)),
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
                        .checked_sub_months(Months::new(n as u32))
                        .ok_or_else(|| DateError::Overflow(format!("{n} months ago")));
                }
                "year" => {
                    return today
                        .checked_sub_months(Months::new(n as u32 * 12))
                        .ok_or_else(|| DateError::Overflow(format!("{n} years ago")));
                }
                _ => None,
            };
            if let Some(d) = days {
                return Ok(today - chrono::Duration::days(d));
            }
        }
    }

    Err(DateError::Parse {
        input: s.to_string(),
        reason: "expected YYYY-MM-DD, YYYY-MM-DDTHH:MM:SS, or natural language (e.g., 'yesterday', '2 weeks ago')".to_string(),
    })
}

/// Parse an optional date string into a `DateTime<Utc>`, or `None` if absent.
///
/// The parsed date is set to midnight UTC. Validates year range 2005–2100
/// to catch obvious typos.
pub fn parse_since(since: Option<&str>) -> Result<Option<DateTime<Utc>>, DateError> {
    let Some(s) = since else { return Ok(None) };
    let date = parse_date(s)?;

    let year = date.year();
    if !(2005..=2100).contains(&year) {
        return Err(DateError::Parse {
            input: s.to_string(),
            reason: "date out of range (2005-2100)".to_string(),
        });
    }

    let dt = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| DateError::Overflow("midnight is always valid".to_string()))?
        .and_utc();
    Ok(Some(dt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_iso_date() {
        let d = parse_date("2024-03-15").unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2024, 3, 15).unwrap());
    }

    #[test]
    fn parse_iso_datetime() {
        let d = parse_date("2024-03-15T10:30:00").unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2024, 3, 15).unwrap());
    }

    #[test]
    fn parse_yesterday() {
        // Use parse_date_at with a fixed anchor so the test cannot race
        // against a midnight-UTC rollover between the parser's internal
        // Utc::now() and the test's own (lory-er3q).
        let today = NaiveDate::from_ymd_opt(2024, 3, 15).unwrap();
        let d = parse_date_at("yesterday", today).unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2024, 3, 14).unwrap());
    }

    #[test]
    fn parse_n_weeks_ago() {
        // Fixed anchor avoids the midnight-UTC race (lory-er3q).
        let today = NaiveDate::from_ymd_opt(2024, 3, 15).unwrap();
        let d = parse_date_at("2 weeks ago", today).unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2024, 3, 1).unwrap());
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
        assert_eq!(
            dt.date_naive(),
            NaiveDate::from_ymd_opt(2024, 1, 1).unwrap()
        );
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
