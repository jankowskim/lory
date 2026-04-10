//! `lory stale` — detect stale assumptions and outdated constraints.
//!
//! Runs the stale detection algorithm to identify decisions that may need
//! revisiting based on subsequent code changes.
//! See spec Section 8: `lory stale` and Section 10 (Stale Detection Algorithm).

use std::fmt::Write;

use lory_core::output::{sanitize, short_hash};

use super::Format;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Limit stale detection to specific paths
    pub paths: Vec<String>,

    /// Only flag constraints older than this many days
    #[arg(long, alias = "older-than")]
    pub older_than_days: Option<u32>,

    /// Staleness threshold (0.0 to 1.0)
    #[arg(long, default_value = "0.5", value_parser = parse_threshold)]
    pub threshold: f64,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

/// Parse and validate the staleness threshold (must be in 0.0..=1.0).
fn parse_threshold(s: &str) -> Result<f64, String> {
    let val: f64 = s.parse().map_err(|e| format!("invalid float: {e}"))?;
    if !(0.0..=1.0).contains(&val) {
        return Err(format!("threshold {val} is out of range 0.0..=1.0"));
    }
    Ok(val)
}

pub fn run(args: &Args, no_index: bool) -> Result<(), lory_core::LoryError> {
    let (engine, repo_root) = super::ensure_lory_ready(no_index)?;

    // Load atoms via shared core function.
    // CLI supports multiple paths — merge them, dedup, then run through the
    // core loader for each path (or all atoms when no paths given).
    let stale_set = if args.paths.is_empty() {
        lory_core::stale::load_atoms_for_stale(
            engine.store(),
            None,
            args.older_than_days.map(u64::from),
            usize::MAX, // CLI does not cap atoms by default
        )?
    } else {
        let query_paths = super::normalize_query_paths(&args.paths, &repo_root)?;
        let mut all = Vec::new();
        for path in &query_paths {
            all.extend(engine.store().query_by_path(path)?);
        }
        super::sort_dedup_by_key(&mut all, |a| a.commit_hash.clone());
        // Apply older-than filter and truncation through the same pipeline.
        // We already loaded atoms, so build the StaleAtomSet manually here
        // since we pre-merged multiple paths.
        let atoms = if let Some(days) = args.older_than_days {
            let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(days));
            all.into_iter().filter(|a| a.timestamp < cutoff).collect()
        } else {
            all
        };
        lory_core::stale::StaleAtomSet {
            atoms,
            truncated: false,
        }
    };

    // Open the git repo for code drift analysis (reuse repo_root from ensure_lory_ready).
    let parser = lory_core::git::parser::GitParser::open(&repo_root)?;

    let findings =
        lory_core::stale::detector::detect_stale(&parser, &stale_set.atoms, &engine.config().stale);

    // Apply score threshold filter
    let findings: Vec<_> = findings
        .into_iter()
        .filter(|f| f.score >= args.threshold)
        .collect();

    if findings.is_empty() {
        match args.format {
            Format::Json => println!("[]"),
            // Compact intentionally same as human for this command.
            Format::Human | Format::Compact => println!("No stale constraints found."),
        }
        return Ok(());
    }

    match args.format {
        Format::Json => {
            let json_findings: Vec<_> = findings
                .iter()
                .map(|f| {
                    serde_json::json!({
                        "commit_hash": f.atom.commit_hash,
                        "timestamp": f.atom.timestamp.to_rfc3339(),
                        "intent": f.atom.intent,
                        "score": f.score,
                        "reason": match &f.reason {
                            lory_core::stale::StaleReason::TimeBased { days_old } =>
                                serde_json::json!({"type": "time_based", "days_old": days_old}),
                            lory_core::stale::StaleReason::Contradicted { by_commit } =>
                                serde_json::json!({"type": "contradicted", "by_commit": by_commit}),
                            lory_core::stale::StaleReason::CodeDrift { drift_ratio } =>
                                serde_json::json!({"type": "code_drift", "drift_ratio": drift_ratio}),
                        },
                        "explanation": f.explanation,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json_findings)
                    .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
            );
        }
        // Compact format intentionally uses the same output as human format
        // for this command — stale findings are already a concise summary.
        Format::Human | Format::Compact => {
            let mut out = String::new();
            for f in &findings {
                format_finding_human(&mut out, f);
                out.push('\n');
            }
            print!("{}", out.trim_end());
            println!();
        }
    }

    Ok(())
}

fn format_finding_human(out: &mut String, f: &lory_core::stale::StaleFinding<'_>) {
    let short_hash = short_hash(&f.atom.commit_hash, 7);
    let date = f.atom.timestamp.format("%Y-%m-%d");

    let label = match &f.reason {
        lory_core::stale::StaleReason::Contradicted { .. } => "CONTRADICTED",
        lory_core::stale::StaleReason::TimeBased { .. }
        | lory_core::stale::StaleReason::CodeDrift { .. } => "STALE",
    };

    let record_kind = if !f.atom.constraints.is_empty() {
        "Constraint"
    } else if !f.atom.rejected.is_empty() {
        "Rejection"
    } else if !f.atom.directives.is_empty() {
        "Directive"
    } else {
        "Decision"
    };

    let _ = writeln!(
        out,
        "\u{26a0} {label} ({:.2}): {record_kind} from {short_hash} ({date})",
        f.score
    );
    let _ = writeln!(out, "  \"{}\"", sanitize(&f.atom.intent));
    let _ = writeln!(out, "  Reason: {}", sanitize(&f.explanation));

    let recommendation = match &f.reason {
        lory_core::stale::StaleReason::Contradicted { .. } => {
            "Review whether the original concern was resolved"
        }
        lory_core::stale::StaleReason::TimeBased { .. }
        | lory_core::stale::StaleReason::CodeDrift { .. } => {
            "Verify if this decision still applies"
        }
    };
    let _ = writeln!(out, "  Recommendation: {recommendation}");
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_threshold ─────────────────────────────────────────────

    #[test]
    fn parse_threshold_accepts_zero() {
        assert_eq!(parse_threshold("0.0").unwrap(), 0.0);
    }

    #[test]
    fn parse_threshold_accepts_midpoint() {
        assert_eq!(parse_threshold("0.5").unwrap(), 0.5);
    }

    #[test]
    fn parse_threshold_accepts_one() {
        assert_eq!(parse_threshold("1.0").unwrap(), 1.0);
    }

    #[test]
    fn parse_threshold_rejects_negative() {
        let err = parse_threshold("-0.1").unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    #[test]
    fn parse_threshold_rejects_above_one() {
        let err = parse_threshold("1.1").unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    #[test]
    fn parse_threshold_rejects_non_numeric() {
        let err = parse_threshold("abc").unwrap_err();
        assert!(err.contains("invalid float"), "got: {err}");
    }

    // ── format_finding_human ────────────────────────────────────────

    #[test]
    fn format_finding_shows_contradicted_label() {
        let atom = lory_core::atom::LoryAtom {
            commit_hash: "aabbccdd11223344".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2024-06-15T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            author: lory_core::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            files_changed: vec![],
            intent: "Use mutex for thread safety".to_string(),
            body: None,
            constraints: vec!["Must hold lock".to_string()],
            rejected: vec![],
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: vec![],
            tested: vec![],
            not_tested: vec![],
            related: vec![],
            extensions: vec![],
            source: lory_core::atom::AtomSource::Trailer,
        };

        let finding = lory_core::stale::StaleFinding {
            atom: &atom,
            score: 0.85,
            reason: lory_core::stale::StaleReason::Contradicted {
                by_commit: "deadbeef".to_string(),
            },
            explanation: "Newer commit removed the mutex".to_string(),
        };

        let mut out = String::new();
        format_finding_human(&mut out, &finding);

        assert!(out.contains("CONTRADICTED"), "missing label: {out}");
        assert!(out.contains("0.85"), "missing score: {out}");
        assert!(out.contains("Constraint"), "missing record kind: {out}");
        assert!(out.contains("2024-06-15"), "missing date: {out}");
        assert!(
            out.contains("Review whether the original concern was resolved"),
            "missing recommendation: {out}"
        );
    }

    #[test]
    fn format_finding_shows_stale_label_for_time_based() {
        let atom = lory_core::atom::LoryAtom {
            commit_hash: "1234567890abcdef".to_string(),
            timestamp: chrono::DateTime::parse_from_rfc3339("2023-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            author: lory_core::atom::Author {
                name: "Test".to_string(),
                email: "test@test.com".to_string(),
            },
            files_changed: vec![],
            intent: "Pin dependency to v1".to_string(),
            body: None,
            constraints: vec![],
            rejected: vec![],
            confidence: None,
            scope_risk: None,
            reversibility: None,
            directives: vec![],
            tested: vec![],
            not_tested: vec![],
            related: vec![],
            extensions: vec![],
            source: lory_core::atom::AtomSource::Trailer,
        };

        let finding = lory_core::stale::StaleFinding {
            atom: &atom,
            score: 0.60,
            reason: lory_core::stale::StaleReason::TimeBased { days_old: 400 },
            explanation: "Decision is over a year old".to_string(),
        };

        let mut out = String::new();
        format_finding_human(&mut out, &finding);

        assert!(out.contains("STALE"), "missing label: {out}");
        // No constraints/rejected/directives => "Decision"
        assert!(out.contains("Decision"), "missing record kind: {out}");
        assert!(
            out.contains("Verify if this decision still applies"),
            "missing recommendation: {out}"
        );
    }
}
