//! `lory backfill` — backfill existing commits with decision context via LLM.
//!
//! Analyzes historical commits using an LLM to extract implicit decision
//! context, then attaches the results as git notes (non-destructive).
//! See spec Section 8: `lory backfill` and Section 6 (Layer C).

use std::io::Write;

use lory_core::backfill::engine::{BackfillConfig, BackfillEngine};
use lory_core::backfill::llm::{AnthropicClient, OpenAIClient};
use lory_core::output::short_hash;

/// Supported LLM providers for backfill.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Provider {
    Anthropic,
    Openai,
}

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Commit range to backfill (e.g., "HEAD~10..HEAD") [default: all un-annotated commits]
    #[arg(long)]
    pub range: Option<String>,

    /// Maximum number of commits to process (1-500) [default: from config llm.batch_size]
    #[arg(long, value_parser = parse_limit)]
    pub limit: Option<u32>,

    /// Dry run — show what would be backfilled without writing notes
    #[arg(long)]
    pub dry_run: bool,

    /// LLM model to use (default: from config)
    #[arg(long)]
    pub model: Option<String>,

    /// LLM provider
    #[arg(long, value_enum, default_value_t = Provider::Anthropic)]
    pub provider: Provider,
}

/// Parse and validate the commit limit (must be in 1..=500).
fn parse_limit(s: &str) -> Result<u32, String> {
    let val: u32 = s.parse().map_err(|e| format!("invalid integer: {e}"))?;
    if !(1..=500).contains(&val) {
        return Err(format!("limit {val} is out of range 1..=500"));
    }
    Ok(val)
}

pub fn run(args: &Args) -> Result<(), lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let parser = lory_core::git::parser::GitParser::open(&cwd)?;
    let repo_root = parser.workdir()?;
    drop(parser);

    let lory_dir = repo_root.join(".lory");
    let config = lory_core::config::load_config(&lory_dir)?;

    let backfill_config = BackfillConfig {
        range: args.range.clone(),
        limit: args.limit.unwrap_or(config.llm.batch_size),
        model: args
            .model
            .clone()
            .unwrap_or_else(|| config.llm.model.clone()),
        ..Default::default()
    };

    let engine = BackfillEngine::new(repo_root.clone(), lory_dir, backfill_config);

    if args.dry_run {
        let candidates = engine.dry_run().map_err(lory_core::LoryError::Backfill)?;

        let eligible: Vec<_> = candidates
            .iter()
            .filter(|c| c.skip_reason.is_none())
            .collect();
        let skipped: Vec<_> = candidates
            .iter()
            .filter(|c| c.skip_reason.is_some())
            .collect();

        if eligible.is_empty() {
            let range_desc = args.range.as_deref().unwrap_or("all un-annotated commits");
            eprintln!(
                "No commits to backfill (searched {range_desc}, {} candidate(s) examined, {} skipped).",
                candidates.len(),
                skipped.len()
            );
            return Ok(());
        }

        eprintln!(
            "Backfill dry run — {} commit(s) would be analyzed:\n",
            eligible.len()
        );
        for c in &eligible {
            // `message_summary` comes from user-controlled commit messages;
            // sanitize so a hostile commit with ANSI escape sequences or
            // BiDi overrides can't inject control chars into the dry-run
            // listing (lory-hgnk).
            eprintln!(
                "  {}  {}  {}  ({} diff lines)",
                short_hash(&c.commit_hash, 7),
                lory_core::time::format_date(c.timestamp),
                lory_core::output::sanitize(&c.message_summary),
                c.diff_lines
            );
        }

        if !skipped.is_empty() {
            eprintln!("\nSkipped {} commit(s):", skipped.len());
            for c in &skipped {
                eprintln!(
                    "  {}  {} ({})",
                    short_hash(&c.commit_hash, 7),
                    lory_core::output::sanitize(&c.message_summary),
                    c.skip_reason.as_deref().unwrap_or("unknown")
                );
            }
        }

        // Rough cost estimate: ~2000 input + 500 output tokens per commit
        let est_input_tokens = eligible.len() * 2000;
        let est_output_tokens = eligible.len() * 500;
        eprintln!(
            "\nEstimated cost: ~{est_input_tokens} input + ~{est_output_tokens} output tokens"
        );

        return Ok(());
    }

    // Live run. Runtime construction gets its own error variant so
    // operators can tell a tokio init failure from a real LLM-response
    // parse error (lory-7ozq).
    let rt = tokio::runtime::Runtime::new().map_err(|source| {
        lory_core::LoryError::Backfill(lory_core::backfill::BackfillError::Runtime {
            context: "tokio runtime init",
            source,
        })
    })?;

    rt.block_on(async {
        // Get candidate count for progress bar (reuse for run to avoid double dry_run)
        let candidates = engine.dry_run().map_err(lory_core::LoryError::Backfill)?;
        let eligible_count = candidates
            .iter()
            .filter(|c| c.skip_reason.is_none())
            .count();

        if eligible_count == 0 {
            let range_desc = args
                .range
                .as_deref()
                .unwrap_or("all un-annotated commits");
            let skipped_count = candidates
                .iter()
                .filter(|c| c.skip_reason.is_some())
                .count();
            eprintln!(
                "No commits to backfill (searched {range_desc}, {} candidate(s) examined, {} skipped).",
                candidates.len(),
                skipped_count
            );
            return Ok(());
        }

        // Create provider
        let model = args
            .model
            .clone()
            .unwrap_or_else(|| config.llm.model.clone());

        match args.provider {
            Provider::Anthropic => {
                let provider = AnthropicClient::from_env(
                    &model,
                    config.llm.api_version.as_deref(),
                    config.llm.base_url.as_deref(),
                )
                .map_err(lory_core::LoryError::Backfill)?;
                run_with_provider(&engine, &provider, eligible_count, candidates).await
            }
            Provider::Openai => {
                let provider = OpenAIClient::from_env(&model, config.llm.base_url.as_deref())
                    .map_err(lory_core::LoryError::Backfill)?;
                run_with_provider(&engine, &provider, eligible_count, candidates).await
            }
        }
    })
}

async fn run_with_provider<P: lory_core::backfill::llm::LlmProvider>(
    engine: &BackfillEngine,
    provider: &P,
    eligible_count: usize,
    candidates: Vec<lory_core::backfill::engine::BackfillCandidate>,
) -> Result<(), lory_core::LoryError> {
    let processed = std::sync::atomic::AtomicUsize::new(0);
    let total = eligible_count;

    // TTY-check once so the repaint animation (`\r` + overwrite) is only
    // used when stderr is an interactive terminal. When stderr is a file
    // or CI log, fall back to newline-separated lines so each progress
    // tick stays visible and the log isn't garbled with bare `\r`
    // (lory-vo4j).
    let stderr_is_tty = std::io::IsTerminal::is_terminal(&std::io::stderr());

    let progress_cb = |_idx: usize,
                       candidate: &lory_core::backfill::engine::BackfillCandidate,
                       atom: Option<&lory_core::atom::LoryAtom>| {
        let n = processed.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let short_hash = short_hash(&candidate.commit_hash, 7);
        let status = if atom.is_some() { "✓" } else { "skipped" };
        if stderr_is_tty {
            eprint!("\r  Processing {n}/{total} — {short_hash} {status}   ");
            let _ = std::io::stderr().flush();
        } else {
            eprintln!("  Processing {n}/{total} — {short_hash} {status}");
        }
    };

    let result = engine
        .run(provider, Some(&progress_cb), Some(candidates))
        .await
        .map_err(lory_core::LoryError::Backfill)?;

    eprintln!(
        "\nBackfill complete: {} annotated, {} skipped, {} processed",
        result.atoms.len(),
        result.skipped,
        result.processed
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    /// Minimal wrapper to test `Args` parsing via clap.
    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(flatten)]
        args: super::Args,
    }

    // ── --limit validation (custom parse_limit validator) ───────────

    #[test]
    fn limit_accepts_one() {
        let cli = TestCli::try_parse_from(["test", "--limit", "1"]).unwrap();
        assert_eq!(cli.args.limit, Some(1));
    }

    #[test]
    fn limit_accepts_midrange() {
        let cli = TestCli::try_parse_from(["test", "--limit", "250"]).unwrap();
        assert_eq!(cli.args.limit, Some(250));
    }

    #[test]
    fn limit_accepts_max() {
        let cli = TestCli::try_parse_from(["test", "--limit", "500"]).unwrap();
        assert_eq!(cli.args.limit, Some(500));
    }

    #[test]
    fn limit_rejects_zero() {
        let result = TestCli::try_parse_from(["test", "--limit", "0"]);
        assert!(result.is_err());
    }

    #[test]
    fn limit_rejects_above_max() {
        let result = TestCli::try_parse_from(["test", "--limit", "501"]);
        assert!(result.is_err());
    }

    #[test]
    fn limit_rejects_non_numeric() {
        let result = TestCli::try_parse_from(["test", "--limit", "abc"]);
        assert!(result.is_err());
    }

    // ── provider default ────────────────────────────────────────────

    #[test]
    fn provider_defaults_to_anthropic() {
        let cli = TestCli::try_parse_from(["test"]).unwrap();
        assert!(matches!(cli.args.provider, super::Provider::Anthropic));
    }

    #[test]
    fn provider_accepts_openai() {
        let cli = TestCli::try_parse_from(["test", "--provider", "openai"]).unwrap();
        assert!(matches!(cli.args.provider, super::Provider::Openai));
    }

    // ── limit is optional ───────────────────────────────────────────

    #[test]
    fn limit_is_none_when_omitted() {
        let cli = TestCli::try_parse_from(["test"]).unwrap();
        assert!(cli.args.limit.is_none());
    }
}
