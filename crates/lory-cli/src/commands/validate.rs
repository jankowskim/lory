//! `lory validate` — check recent commits against the Lory trailer protocol.
//!
//! Walks the last N commits, runs format and quality checks on each,
//! and produces a per-commit report with a summary.
//! See spec Section 8.2: `lory validate`.

use lory_core::output::{sanitize, short_hash};

use lory_core::author::validator::{
    CommitValidation, ValidationStatus, ValidationSummary, validate_commit,
};
use lory_core::git::parser::GitParser;

use super::{CommandOutcome, Format};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Number of recent commits to validate
    #[arg(long, default_value = "5", value_parser = parse_count)]
    pub count: usize,

    /// Enable strict mode (quality checks in addition to format checks)
    #[arg(long)]
    pub strict: bool,

    /// Output format.
    ///
    /// Uses `default_value_t` (typed) rather than the earlier
    /// stringly-typed `default_value = "human"` for consistency with
    /// every other CLI command (lory-5mxd).
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

/// Parse and validate the commit count (must be in 1..=1000).
fn parse_count(s: &str) -> Result<usize, String> {
    let val: usize = s.parse().map_err(|e| format!("invalid integer: {e}"))?;
    if !(1..=1000).contains(&val) {
        return Err(format!("count {val} is out of range 1..=1000"));
    }
    Ok(val)
}

pub fn run(args: &Args) -> Result<CommandOutcome, lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let parser = GitParser::open(&cwd)?;

    // Walk only the first N commits (avoids traversing the entire history).
    let atoms = parser.walk_limited(args.count)?;

    if atoms.is_empty() {
        eprintln!("No commits found (searched last {} commits).", args.count);
        return Ok(CommandOutcome::Success);
    }

    // Validate each commit
    let validations: Vec<CommitValidation> = atoms
        .iter()
        .map(|atom| validate_commit(atom, args.strict))
        .collect();

    let summary = ValidationSummary::from_validations(&validations, args.strict);

    match args.format {
        Format::Json => print_json(&validations, &summary, args.strict),
        // Compact format intentionally uses the same output as human format
        // for this command — the per-commit pass/fail report is already concise.
        Format::Human | Format::Compact => print_human(&validations, &summary, args.strict),
    }

    // Exit code: 1 if any failures (or warnings in strict mode). Findings
    // are data, not errors — print the summary to stderr and signal
    // CommandOutcome::Findings rather than stuffing it into LoryError.
    let failed_count = validations
        .iter()
        .filter(|v| v.status(args.strict) == ValidationStatus::Fail)
        .count();

    if failed_count > 0 {
        eprintln!("validation failed: {failed_count} commit(s) have issues");
        return Ok(CommandOutcome::Findings);
    }

    Ok(CommandOutcome::Success)
}

fn print_human(validations: &[CommitValidation], summary: &ValidationSummary, strict: bool) {
    eprintln!(
        "Validating last {} commit{}...\n",
        validations.len(),
        if validations.len() == 1 { "" } else { "s" }
    );

    for v in validations {
        let hash_short = short_hash(&v.commit_hash, 7);
        let status = v.status(strict);
        // Prefix every line with a text tag as well as the glyph. A
        // screen reader reading U+2713 alone says "check" for pass AND
        // "multiplication sign" for fail — inconsistent and hard to
        // distinguish. The text tag makes the severity unambiguous for
        // assistive tech and grep-able in scripted consumers
        // (`lory validate | grep '^FAIL'`) (lory-rrlr).
        let (tag, symbol) = match status {
            ValidationStatus::Pass => ("PASS", "\u{2713}"),    // ✓
            ValidationStatus::Warning => ("WARN", "\u{26a0}"), // ⚠
            ValidationStatus::Fail => ("FAIL", "\u{2717}"),    // ✗
        };

        // Truncate the intent to 60 chars for display — matches the width
        // the validator used to pre-truncate to, but now the choice lives
        // at the display boundary rather than in the data model
        // (lory-h1ma).
        println!(
            "{tag} {symbol} {hash_short} \"{}\" \u{2014} {}/{} checks passed",
            sanitize(&v.intent_short(60)),
            v.passed_count(),
            v.total_count()
        );

        // Print failed rules
        for rule in &v.rules {
            if !rule.passed
                && let Some(ref msg) = rule.message
            {
                println!("  - {msg}");
            }
        }
    }

    println!(
        "\nSummary: {} passed, {} warnings, {} failed (out of {} commits checked)",
        summary.passed, summary.warnings, summary.failed, summary.total
    );
}

fn print_json(validations: &[CommitValidation], summary: &ValidationSummary, strict: bool) {
    let commits: Vec<serde_json::Value> = validations
        .iter()
        .map(|v| {
            let status = match v.status(strict) {
                ValidationStatus::Pass => "pass",
                ValidationStatus::Warning => "warning",
                ValidationStatus::Fail => "fail",
            };
            let rules: Vec<serde_json::Value> = v
                .rules
                .iter()
                .map(|r| {
                    let mut obj = serde_json::json!({
                        "rule_id": r.rule_id,
                        "passed": r.passed,
                    });
                    if let Some(ref msg) = r.message {
                        obj["message"] = serde_json::Value::String(msg.clone());
                    }
                    obj
                })
                .collect();

            serde_json::json!({
                "hash": short_hash(&v.commit_hash, 7),
                "intent": v.intent,
                "status": status,
                "is_lory_commit": v.is_lory_commit(),
                "passed": v.passed_count(),
                "total": v.total_count(),
                "rules": rules,
            })
        })
        .collect();

    let output = serde_json::json!({
        "commits": commits,
        "summary": {
            "passed": summary.passed,
            "warnings": summary.warnings,
            "failed": summary.failed,
            "total": summary.total,
        }
    });

    println!("{}", super::json_pretty_or_error(&output));
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_count ─────────────────────────────────────────────────

    #[test]
    fn parse_count_accepts_one() {
        assert_eq!(parse_count("1").unwrap(), 1);
    }

    #[test]
    fn parse_count_accepts_midrange() {
        assert_eq!(parse_count("500").unwrap(), 500);
    }

    #[test]
    fn parse_count_accepts_max() {
        assert_eq!(parse_count("1000").unwrap(), 1000);
    }

    #[test]
    fn parse_count_rejects_zero() {
        let err = parse_count("0").unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    #[test]
    fn parse_count_rejects_above_max() {
        let err = parse_count("1001").unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    #[test]
    fn parse_count_rejects_non_numeric() {
        let err = parse_count("abc").unwrap_err();
        assert!(err.contains("invalid integer"), "got: {err}");
    }

    #[test]
    fn parse_count_rejects_negative() {
        // Negative values can't parse as usize, so this hits the parse error
        let err = parse_count("-5").unwrap_err();
        assert!(err.contains("invalid integer"), "got: {err}");
    }
}
