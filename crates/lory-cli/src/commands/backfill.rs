//! `lory backfill` — backfill existing commits with decision context via LLM.
//!
//! Analyzes historical commits using an LLM to extract implicit decision
//! context, then attaches the results as git notes (non-destructive).
//! See spec Section 8: `lory backfill` and Section 6 (Layer C).

use std::io::Write;

use lory_core::backfill::engine::{BackfillConfig, BackfillEngine};
use lory_core::backfill::llm::{AnthropicClient, OpenAIClient};
use lory_core::output::short_hash;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Commit range to backfill (e.g., "HEAD~10..HEAD") [default: all un-annotated commits]
    #[arg(long)]
    pub range: Option<String>,

    /// Maximum number of commits to process [default: from config llm.batch_size, typically 10]
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=500))]
    pub limit: Option<u32>,

    /// Dry run — show what would be backfilled without writing notes
    #[arg(long)]
    pub dry_run: bool,

    /// LLM model to use (default: from config)
    #[arg(long)]
    pub model: Option<String>,

    /// LLM provider: "anthropic" (default) or "openai"
    #[arg(long, default_value = "anthropic")]
    pub provider: String,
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
            eprintln!("No commits to backfill.");
            return Ok(());
        }

        eprintln!(
            "Backfill dry run — {} commit(s) would be analyzed:\n",
            eligible.len()
        );
        for c in &eligible {
            eprintln!(
                "  {}  {}  {}  ({} diff lines)",
                short_hash(&c.commit_hash, 7),
                c.timestamp.format("%Y-%m-%d"),
                c.message_summary,
                c.diff_lines
            );
        }

        if !skipped.is_empty() {
            eprintln!("\nSkipped {} commit(s):", skipped.len());
            for c in &skipped {
                eprintln!(
                    "  {}  {} ({})",
                    short_hash(&c.commit_hash, 7),
                    c.message_summary,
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

    // Live run
    let rt = tokio::runtime::Runtime::new().map_err(|e| {
        lory_core::LoryError::Backfill(lory_core::backfill::BackfillError::Parse {
            context: "runtime".to_string(),
            message: format!("failed to create tokio runtime: {e}"),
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
            eprintln!("No commits to backfill.");
            return Ok(());
        }

        // Create provider
        let model = args
            .model
            .clone()
            .unwrap_or_else(|| config.llm.model.clone());

        match args.provider.as_str() {
            "anthropic" => {
                let provider = AnthropicClient::from_env(
                    &model,
                    config.llm.api_version.as_deref(),
                    config.llm.base_url.as_deref(),
                )
                .map_err(lory_core::LoryError::Backfill)?;
                run_with_provider(&engine, &provider, eligible_count, candidates).await
            }
            "openai" => {
                let provider = OpenAIClient::from_env(&model, config.llm.base_url.as_deref())
                    .map_err(lory_core::LoryError::Backfill)?;
                run_with_provider(&engine, &provider, eligible_count, candidates).await
            }
            other => {
                eprintln!(
                    "error: unknown provider {other:?} (expected \"anthropic\" or \"openai\")"
                );
                std::process::exit(1);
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

    let progress_cb = |_idx: usize,
                       candidate: &lory_core::backfill::engine::BackfillCandidate,
                       atom: Option<&lory_core::atom::LoryAtom>| {
        let n = processed.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let short_hash = short_hash(&candidate.commit_hash, 7);
        let status = if atom.is_some() { "✓" } else { "skipped" };
        eprint!("\r  Processing {n}/{total} — {short_hash} {status}   ");
        let _ = std::io::stderr().flush();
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
