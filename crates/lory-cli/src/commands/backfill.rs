//! `lory backfill` — backfill existing commits with decision context via LLM.
//!
//! Analyzes historical commits using an LLM to extract implicit decision
//! context, then attaches the results as git notes (non-destructive).
//! See spec Section 8: `lory backfill` and Section 6 (Layer C).

use clap::Args as ClapArgs;
use indicatif::{ProgressBar, ProgressStyle};

use lory_core::backfill::engine::{BackfillConfig, BackfillEngine};
use lory_core::backfill::llm::{AnthropicClient, OpenAIClient};

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Commit range to backfill (e.g., "HEAD~10..HEAD")
    #[arg(long)]
    pub range: Option<String>,

    /// Maximum number of commits to process
    #[arg(long)]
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
                &c.commit_hash[..7.min(c.commit_hash.len())],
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
                    &c.commit_hash[..7.min(c.commit_hash.len())],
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
                let provider =
                    AnthropicClient::from_env(&model).map_err(lory_core::LoryError::Backfill)?;
                run_with_provider(&engine, &provider, eligible_count, candidates).await
            }
            "openai" => {
                let provider =
                    OpenAIClient::from_env(&model).map_err(lory_core::LoryError::Backfill)?;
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
    let pb = ProgressBar::new(eligible_count as u64);
    pb.set_style(
        ProgressStyle::default_bar()
            .template("{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} {msg}")
            .expect("static progress bar template is valid")
            .progress_chars("█░"),
    );

    let progress_cb = move |_idx: usize,
                            candidate: &lory_core::backfill::engine::BackfillCandidate,
                            atom: Option<&lory_core::atom::LoryAtom>| {
        let short_hash = &candidate.commit_hash[..7.min(candidate.commit_hash.len())];
        if atom.is_some() {
            pb.set_message(format!("{short_hash} ✓"));
        } else {
            pb.set_message(format!("{short_hash} (skipped)"));
        }
        pb.inc(1);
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
