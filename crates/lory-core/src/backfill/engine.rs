//! Backfill orchestration — coordinates the analysis of historical commits.
//!
//! Walks commit ranges, batches them for LLM analysis, and writes results
//! back as git notes.
//! See spec Section 6 (Layer C: Backfill Engine).

use std::path::PathBuf;

use tracing::warn;

use crate::atom::{AtomSource, LoryAtom};
use crate::config::DEFAULT_MODEL;
use crate::git::parser::GitParser;

use super::llm::LlmProvider;
use super::prompt::{self, DEFAULT_MAX_DIFF_LINES};

/// Progress callback type for backfill operations.
pub type ProgressCallback<'a> =
    dyn Fn(usize, &BackfillCandidate, Option<&LoryAtom>) + Send + Sync + 'a;

/// Configuration for a backfill run. See spec Section 6.4.
///
/// Note: `dry_run` is handled at the CLI level (calling `engine.dry_run()`
/// instead of `engine.run()`), not as a config flag.
#[derive(Debug)]
pub struct BackfillConfig {
    /// Optional commit range (e.g., "HEAD~10..HEAD")
    pub range: Option<String>,
    /// Maximum commits to process (default: 10). See spec Section 6.4.
    pub limit: u32,
    /// LLM model identifier
    pub model: String,
    /// Maximum diff lines before truncation (default: 500)
    pub max_diff_lines: usize,
    /// Delay between LLM API calls in milliseconds
    pub rate_limit_ms: u64,
}

impl Default for BackfillConfig {
    fn default() -> Self {
        Self {
            range: None,
            limit: 10,
            model: DEFAULT_MODEL.to_string(),
            max_diff_lines: DEFAULT_MAX_DIFF_LINES,
            rate_limit_ms: 500,
        }
    }
}

/// Result of a backfill run.
#[derive(Debug)]
pub struct BackfillResult {
    /// Atoms successfully generated and written as notes
    pub atoms: Vec<LoryAtom>,
    /// Number of commits skipped (already annotated or no meaningful diff)
    pub skipped: usize,
    /// Number of commits processed
    pub processed: usize,
}

/// A commit identified as a backfill candidate.
#[derive(Debug, Clone)]
pub struct BackfillCandidate {
    pub commit_hash: String,
    pub timestamp: crate::time::Timestamp,
    pub author: String,
    pub message_summary: String,
    pub diff_lines: usize,
    pub skip_reason: Option<String>,
    /// Truncated diff text cached during dry_run, reused in run() to avoid
    /// recomputing diffs (lory-n7y).
    pub diff_text: Option<String>,
}

/// The backfill engine orchestrates LLM analysis of historical commits.
pub struct BackfillEngine {
    repo_path: PathBuf,
    index_path: PathBuf,
    config: BackfillConfig,
}

impl BackfillEngine {
    /// Create a new engine with the given configuration.
    ///
    /// `repo_path` is canonicalized up front so the 4+ `spawn_blocking`
    /// phases (dry_run, batch diffs, note writing, index sync) don't each
    /// have to re-walk the filesystem looking for the repo root. Each
    /// phase still opens its own `git2::Repository` handle because
    /// `Repository` is neither `Send` nor `Sync` and must be reopened
    /// per worker thread, but they now open a known absolute path rather
    /// than running `discover` four times.
    #[must_use]
    pub fn new(repo_path: PathBuf, index_path: PathBuf, config: BackfillConfig) -> Self {
        // Canonicalize upfront to save the FS walk on every spawn_blocking;
        // fall back to the input path if the canonicalization fails (the
        // later GitParser::open call will surface a proper RepoNotFound).
        // Log the failure at debug so operators tracing a "weird path"
        // report can see why the canonical form wasn't used (lory-8kc9).
        let repo_path = std::fs::canonicalize(&repo_path).unwrap_or_else(|e| {
            tracing::debug!(error = %e, path = %repo_path.display(), "canonicalize failed, using input path");
            repo_path
        });
        Self {
            repo_path,
            index_path,
            config,
        }
    }

    /// Dry-run: identify candidates without calling LLM or writing notes.
    pub fn dry_run(&self) -> Result<Vec<BackfillCandidate>, super::BackfillError> {
        let parser = GitParser::open(&self.repo_path)?;

        let walk_cap = (self.config.limit as usize).saturating_mul(10).max(50);
        let atoms = if let Some(ref range) = self.config.range {
            // Use git revwalk range filtering (A..B) when --range is specified.
            parser.walk_range(range, Some(walk_cap))?
        } else {
            // Walk from HEAD with a cap to avoid loading full history.
            parser.walk_limited(walk_cap)?
        };

        let mut candidates = Vec::new();
        for atom in &atoms {
            if candidates.len() >= self.config.limit as usize {
                break;
            }

            let skip_reason = Self::check_skip_reason(atom);

            // Cache the truncated diff so run() can reuse it (lory-n7y).
            // Skip commits whose diff is unavailable — analysing without a diff
            // produces low-quality LLM output (lory-06ac).
            let raw_diff = match parser.diff_text_for_commit(&atom.commit_hash) {
                Ok(d) => d,
                Err(e) => {
                    warn!(commit = %atom.commit_hash, error = %e, "failed to get diff, skipping commit");
                    continue;
                }
            };
            let truncated = prompt::truncate_diff(&raw_diff, self.config.max_diff_lines);
            let diff_lines = truncated.lines().count();

            let message_summary = match &atom.body {
                Some(body) => format!("{}\n{}", atom.intent, body),
                None => atom.intent.clone(),
            };

            candidates.push(BackfillCandidate {
                commit_hash: atom.commit_hash.clone(),
                timestamp: atom.timestamp,
                author: format!("{} <{}>", atom.author.name, atom.author.email),
                message_summary,
                diff_lines,
                skip_reason,
                diff_text: Some(truncated),
            });
        }

        Ok(candidates)
    }

    /// Run the full backfill pipeline with an LLM provider.
    ///
    /// For each eligible commit: format prompt → call LLM → parse → write note.
    /// Calls `on_progress` after each commit (index, candidate, result atom).
    ///
    /// If `pre_candidates` is `Some`, those candidates are used directly,
    /// avoiding a redundant internal `dry_run()` call. Pass `None` to let
    /// the engine discover candidates itself.
    pub async fn run<P: LlmProvider>(
        &self,
        provider: &P,
        on_progress: Option<&ProgressCallback<'_>>,
        pre_candidates: Option<Vec<BackfillCandidate>>,
    ) -> Result<BackfillResult, super::BackfillError> {
        let candidates = match pre_candidates {
            Some(c) => c,
            None => self.dry_run()?,
        };
        let eligible: Vec<&BackfillCandidate> = candidates
            .iter()
            .filter(|c| c.skip_reason.is_none())
            .collect();

        let mut result = BackfillResult {
            atoms: Vec::new(),
            skipped: candidates
                .iter()
                .filter(|c| c.skip_reason.is_some())
                .count(),
            processed: 0,
        };

        // Batch-compute all diffs in a single spawn_blocking call so we
        // open the git repo only once (lory-l7u). Reuse cached diff_text
        // from dry_run when available (lory-n7y).
        let needs_diff: Vec<String> = eligible
            .iter()
            .filter(|c| c.diff_text.is_none())
            .map(|c| c.commit_hash.clone())
            .collect();

        // Commits whose diff cannot be retrieved are skipped entirely rather
        // than analyzed with an empty diff — analysing without a diff
        // produces low-quality LLM output (lory-06ac) that is permanently
        // written as a git note. `dry_run` already enforces this policy
        // (engine.rs:120-125); `run` used to diverge by falling back to an
        // empty string here, so the two methods had contradictory
        // error-handling for the same failure mode. The HashMap now only
        // contains entries for commits whose diff succeeded — commits
        // missing from the map are filtered out of eligible below.
        let batch_diffs: std::collections::HashMap<String, String> = if needs_diff.is_empty() {
            std::collections::HashMap::new()
        } else {
            let repo_path = self.repo_path.clone();
            let max_lines = self.config.max_diff_lines;
            tokio::task::spawn_blocking(move || {
                let parser = GitParser::open(&repo_path)?;
                let mut map = std::collections::HashMap::new();
                for hash in &needs_diff {
                    match parser.diff_text_for_commit(hash) {
                        Ok(raw) => {
                            map.insert(hash.clone(), prompt::truncate_diff(&raw, max_lines));
                        }
                        Err(e) => {
                            tracing::warn!(
                                commit = %hash,
                                error = %e,
                                "backfill: diff retrieval failed; skipping commit",
                            );
                        }
                    }
                }
                Ok::<_, super::BackfillError>(map)
            })
            .await
            .map_err(|source| super::BackfillError::TaskJoin {
                context: "batch diff",
                source,
            })??
        };

        // Collect notes to write so we can batch them in one spawn_blocking.
        let mut pending_notes: Vec<(String, String)> = Vec::new();

        for (i, candidate) in eligible.iter().enumerate() {
            result.processed += 1;

            // Use cached diff from dry_run, or look up batch-computed diff.
            // If neither is present the diff retrieval failed earlier and
            // we skip the commit (matching dry_run's policy) rather than
            // sending an empty-diff prompt to the LLM.
            let Some(diff) = candidate
                .diff_text
                .as_deref()
                .map(String::from)
                .or_else(|| batch_diffs.get(&candidate.commit_hash).cloned())
            else {
                warn!(
                    commit = %candidate.commit_hash,
                    "no diff text available, skipping commit to avoid empty-diff LLM analysis"
                );
                result.skipped += 1;
                result.processed -= 1;
                if let Some(cb) = on_progress {
                    cb(i, candidate, None);
                }
                continue;
            };

            // Call LLM with retry on rate limit / retryable errors
            let llm_result = call_with_retry(provider, candidate, &diff).await;

            match llm_result {
                Ok(atom) => {
                    let note_content = format_note_content(&atom);
                    pending_notes.push((candidate.commit_hash.clone(), note_content));

                    if let Some(cb) = on_progress {
                        cb(i, candidate, Some(&atom));
                    }
                    result.atoms.push(atom);
                }
                Err(e) => {
                    warn!(
                        commit = candidate.commit_hash,
                        error = %e,
                        "skipping commit due to LLM error"
                    );
                    result.skipped += 1;
                    if let Some(cb) = on_progress {
                        cb(i, candidate, None);
                    }
                }
            }

            // Rate limiting between API calls
            if i + 1 < eligible.len() {
                tokio::time::sleep(std::time::Duration::from_millis(self.config.rate_limit_ms))
                    .await;
            }
        }

        // Batch-write all notes in a single spawn_blocking call (lory-l7u).
        if !pending_notes.is_empty() {
            let repo_path = self.repo_path.clone();
            tokio::task::spawn_blocking(move || {
                let repo = git2::Repository::discover(&repo_path).map_err(|_| {
                    crate::git::GitError::RepoNotFound(repo_path.display().to_string())
                })?;
                for (hash, note_content) in &pending_notes {
                    crate::git::writer::write_lory_note(&repo, hash, note_content)?;
                }
                Ok::<_, super::BackfillError>(())
            })
            .await
            .map_err(|source| super::BackfillError::TaskJoin {
                context: "batch note write",
                source,
            })??;
        }

        // Refresh the index if we wrote any notes, the way a query would
        // under the [index] settings. Never create one: with auto_init off
        // that is the user's call, and otherwise the next query builds it
        // (lory-0bs3).
        let index_exists = crate::index::store::IndexStore::db_path(&self.index_path).is_file();
        if !result.atoms.is_empty() && index_exists {
            let repo_path = self.repo_path.clone();
            let index_path = self.index_path.clone();
            let sync_result =
                tokio::task::spawn_blocking(move || -> Result<(), crate::LoryError> {
                    let parser = GitParser::open(&repo_path)?;
                    let config = crate::config::load_config(&index_path)?;
                    let store = crate::index::store::IndexStore::open_or_create(&index_path)?;
                    crate::query::engine::QueryEngine::new(store, config).sync(parser)?;
                    Ok(())
                })
                .await
                .map_err(|source| super::BackfillError::TaskJoin {
                    context: "index sync",
                    source,
                })?;

            if let Err(e) = sync_result {
                warn!(error = %e, "index sync after backfill failed (notes were written successfully)");
            }
        }

        Ok(result)
    }

    /// Check if a commit should be skipped for backfill.
    fn check_skip_reason(atom: &LoryAtom) -> Option<String> {
        // Skip if already has meaningful trailer content. Uses the shared
        // predicate so this stays aligned with the validator and the
        // LLM-response parser (lory-2y01).
        if atom.has_any_trailer() {
            return Some("already has Lory trailers".to_string());
        }

        // Skip if already has a git note (lory-axd: check source field
        // instead of redundant parser.read_note() I/O).
        if atom.source == AtomSource::GitNote {
            return Some("already has git note".to_string());
        }

        None
    }
}

/// Maximum number of retries for rate-limited or retryable LLM errors.
const MAX_RETRIES: u32 = 3;

/// Call LLM with exponential backoff on rate limit (429) or retryable errors.
///
/// Retries up to 3 times with delays of 1s, 2s, 4s before giving up.
async fn call_with_retry<P: LlmProvider>(
    provider: &P,
    candidate: &BackfillCandidate,
    diff: &str,
) -> Result<LoryAtom, super::BackfillError> {
    let mut last_err = None;

    for attempt in 0..=MAX_RETRIES {
        if attempt > 0 {
            let delay = std::time::Duration::from_secs(1 << (attempt - 1));
            warn!(
                commit = candidate.commit_hash,
                attempt,
                delay_secs = delay.as_secs(),
                "retrying after rate limit / retryable error"
            );
            tokio::time::sleep(delay).await;
        }

        match provider
            .analyze_commit(
                &candidate.commit_hash,
                &candidate.message_summary,
                diff,
                &crate::time::to_rfc3339(candidate.timestamp),
                &candidate.author,
            )
            .await
        {
            Ok(atom) => return Ok(atom),
            Err(
                e @ (super::BackfillError::RateLimited
                | super::BackfillError::Llm {
                    retryable: true, ..
                }),
            ) if attempt < MAX_RETRIES => {
                // Preserve the rich error (provider/status/message) so the
                // final exhaustion surface isn't collapsed to a fieldless
                // RateLimited. Operators otherwise saw "rate limit
                // exceeded" for every retryable failure including 5xx
                // with useful diagnostic text (lory-2me).
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }

    Err(last_err.unwrap_or(super::BackfillError::RateLimited))
}

/// Format a LoryAtom's trailer fields as note content.
///
/// Routes through [`CommitBuilder`] so the emission order, formatting,
/// and sanitization are byte-identical to commit-message output.
/// Previously this function hand-rolled the ladder inline, which (a)
/// emitted trailers in a slightly different order than the builder,
/// and (b) skipped the `\n\r\0` sanitization every other trailer-bound
/// value passes through — an LLM response with a stray newline in a
/// constraint would split the note trailer block and silently drop
/// everything above it (lory-c3be).
///
/// The `Backfilled-by` extension trailer is appended AFTER the builder's
/// emission because `CommitBuilder` only vocabulary-covers the built-in
/// trailer keys; extensions are rare and worth keeping out of the
/// fluent API.
fn format_note_content(atom: &LoryAtom) -> String {
    use crate::trailer::{Trailer, format_trailers};

    let builder = crate::author::builder::CommitBuilder::from(atom);
    let mut trailers = builder.collect_trailers();

    trailers.push(Trailer {
        key: "Backfilled-by".to_string(),
        value: crate::author::sanitize_line(format!("lory {}", env!("CARGO_PKG_VERSION"))),
    });

    format_trailers(&trailers).trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{AtomSource, Author, Confidence, ScopeRisk};
    use crate::test_fixtures::{TestAtomBuilder, TestRepo};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Mock LLM provider for testing.
    struct MockLlmProvider {
        responses: Mutex<HashMap<String, Result<String, super::super::BackfillError>>>,
    }

    impl MockLlmProvider {
        fn new() -> Self {
            Self {
                responses: Mutex::new(HashMap::new()),
            }
        }

        fn add_response(&self, commit_hash: &str, response: &str) {
            self.responses
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(commit_hash.to_string(), Ok(response.to_string()));
        }

        fn add_error(&self, commit_hash: &str, err: super::super::BackfillError) {
            self.responses
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(commit_hash.to_string(), Err(err));
        }
    }

    impl LlmProvider for MockLlmProvider {
        async fn analyze_commit(
            &self,
            commit_hash: &str,
            message: &str,
            _diff: &str,
            timestamp: &str,
            author: &str,
        ) -> Result<LoryAtom, super::super::BackfillError> {
            let responses = self.responses.lock().unwrap_or_else(|e| e.into_inner());
            match responses.get(commit_hash) {
                Some(Ok(response_text)) => {
                    let trailers = prompt::parse_llm_response(response_text);
                    let ts = crate::time::parse_rfc3339(timestamp)
                        .unwrap_or_else(|_| crate::time::now());
                    let author_parts: Vec<&str> = author.splitn(2, " <").collect();
                    let author_struct = Author {
                        name: author_parts.first().unwrap_or(&"").to_string(),
                        email: author_parts
                            .get(1)
                            .map(|e| e.trim_end_matches('>'))
                            .unwrap_or("")
                            .to_string(),
                    };
                    prompt::trailers_to_atom(
                        commit_hash,
                        ts,
                        author_struct,
                        vec![],
                        message,
                        &trailers,
                    )
                }
                Some(Err(_)) => Err(super::super::BackfillError::Llm {
                    provider: "mock".to_string(),
                    status: 500,
                    message: "mock error".to_string(),
                    retryable: false,
                }),
                None => Err(super::super::BackfillError::Parse {
                    context: commit_hash.to_string(),
                    message: "no mock response configured".to_string(),
                }),
            }
        }
    }

    // ── Tests ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn backfill_happy_path() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        let h2 = test_repo.commit("Second commit", &[("b.txt", "bbb")]);
        let h3 = test_repo.commit("Third commit", &[("c.txt", "ccc")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&h1, "Constraint: Initial setup\nConfidence: low");
        mock.add_response(&h2, "Constraint: Added feature B\nConfidence: medium");
        mock.add_response(&h3, "Constraint: Added feature C\nConfidence: high");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 3);
        assert_eq!(result.skipped, 0);
        assert_eq!(result.processed, 3);

        // Verify notes were written
        let parser = GitParser::open(test_repo.path()).unwrap();
        assert!(parser.read_note(&h1).unwrap().is_some());
        assert!(parser.read_note(&h2).unwrap().is_some());
        assert!(parser.read_note(&h3).unwrap().is_some());
    }

    #[tokio::test]
    async fn backfill_results_reach_an_index_built_before() {
        // Backfill only writes notes and HEAD stays put, so the index sync
        // that follows must notice the notes themselves (lory-zoz6).
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain commit", &[("src/a.rs", "a")]);
        {
            let parser = GitParser::open(test_repo.path()).unwrap();
            let store =
                crate::index::store::IndexStore::open_or_create(&test_repo.lory_dir()).unwrap();
            let mut sync = crate::index::sync::IndexSync::new(parser, store);
            assert_eq!(sync.ensure_current().unwrap().total_atoms, 0);
        }

        let mock = MockLlmProvider::new();
        mock.add_response(&hash, "Constraint: Learned by backfill\nConfidence: low");
        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );
        engine.run(&mock, None, None).await.unwrap();

        let store = crate::index::store::IndexStore::open_or_create(&test_repo.lory_dir()).unwrap();
        let constraints: Vec<String> = store
            .query_constraints("src/a.rs")
            .unwrap()
            .into_iter()
            .map(|c| c.content)
            .collect();
        assert_eq!(constraints, ["Learned by backfill"]);
    }

    #[tokio::test]
    async fn backfill_never_creates_an_index() {
        // Creating the index is the first query's job, or `lory init`'s
        // with auto_init off (lory-0bs3).
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain commit", &[("src/a.rs", "a")]);
        let mock = MockLlmProvider::new();
        mock.add_response(&hash, "Constraint: Learned by backfill\nConfidence: low");
        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );
        engine.run(&mock, None, None).await.unwrap();

        let parser = GitParser::open(test_repo.path()).unwrap();
        assert!(parser.read_note(&hash).unwrap().is_some());
        assert!(!crate::index::store::IndexStore::db_path(&test_repo.lory_dir()).exists());
    }

    #[tokio::test]
    async fn backfill_leaves_the_index_alone_when_auto_sync_is_off() {
        // Backfill refreshes the index as a query would: with auto_sync
        // off, only `lory init` does (lory-1o7v, lory-0bs3).
        let test_repo = TestRepo::new();
        let hash = test_repo.commit("Plain commit", &[("src/a.rs", "a")]);
        let lory_dir = test_repo.lory_dir();
        {
            let parser = GitParser::open(test_repo.path()).unwrap();
            let store = crate::index::store::IndexStore::open_or_create(&lory_dir).unwrap();
            crate::index::sync::IndexSync::new(parser, store)
                .full_scan()
                .unwrap();
        }
        std::fs::write(lory_dir.join("config.toml"), "[index]\nauto_sync = false\n").unwrap();

        let mock = MockLlmProvider::new();
        mock.add_response(&hash, "Constraint: Learned by backfill\nConfidence: low");
        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            lory_dir.clone(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );
        engine.run(&mock, None, None).await.unwrap();

        let store = crate::index::store::IndexStore::open_or_create(&lory_dir).unwrap();
        assert!(store.query_constraints("src/a.rs").unwrap().is_empty());
    }

    #[tokio::test]
    async fn backfill_skips_existing_trailers() {
        let test_repo = TestRepo::new();
        // Commit with Lory trailers already in the message
        let _h1 = test_repo.commit(
            "Fix bug\n\nConstraint: Must be fast\nConfidence: high",
            &[("a.txt", "aaa")],
        );
        let h2 = test_repo.commit("Plain commit", &[("b.txt", "bbb")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&h2, "Constraint: Added feature\nConfidence: medium");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 1);
        assert!(result.skipped >= 1); // h1 skipped
    }

    #[tokio::test]
    async fn backfill_skips_existing_notes() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        let h2 = test_repo.commit("Second commit", &[("b.txt", "bbb")]);

        // Add a note to h1 before backfill
        test_repo.add_note(&h1, "Constraint: Already annotated");

        let mock = MockLlmProvider::new();
        mock.add_response(&h2, "Constraint: New annotation\nConfidence: low");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 1);
        assert_eq!(result.atoms[0].commit_hash, h2);
    }

    #[tokio::test]
    async fn backfill_respects_limit() {
        let test_repo = TestRepo::new();
        let mut hashes = Vec::new();
        for i in 0..5 {
            let h = test_repo.commit(&format!("Commit {i}"), &[(&format!("f{i}.txt"), "content")]);
            hashes.push(h);
        }

        let mock = MockLlmProvider::new();
        for h in &hashes {
            mock.add_response(h, "Constraint: Some constraint\nConfidence: medium");
        }

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 3,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.processed, 3);
    }

    #[test]
    fn backfill_dry_run_no_side_effects() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        let h2 = test_repo.commit("Second commit", &[("b.txt", "bbb")]);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig::default(),
        );

        let candidates = engine.dry_run().unwrap();
        assert_eq!(candidates.len(), 2);

        // Verify no notes were written
        let parser = GitParser::open(test_repo.path()).unwrap();
        assert!(parser.read_note(&h1).unwrap().is_none());
        assert!(parser.read_note(&h2).unwrap().is_none());
    }

    #[tokio::test]
    async fn backfill_handles_llm_error() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        let h2 = test_repo.commit("Second commit", &[("b.txt", "bbb")]);

        let mock = MockLlmProvider::new();
        mock.add_error(
            &h2, // newest first, so h2 is processed first
            super::super::BackfillError::Llm {
                provider: "mock".to_string(),
                status: 500,
                message: "server error".to_string(),
                retryable: false,
            },
        );
        mock.add_response(&h1, "Constraint: Works fine\nConfidence: high");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        // One succeeded, one failed
        assert_eq!(result.atoms.len(), 1);
        assert!(result.skipped >= 1);
    }

    #[tokio::test]
    async fn backfill_handles_unparseable_response() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        let mock = MockLlmProvider::new();
        // Response with no valid trailers → parse error
        mock.add_response(&h1, "This is just garbage text with no trailers");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0);
        assert!(result.skipped >= 1);
    }

    #[tokio::test]
    async fn backfill_empty_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test").unwrap();
        config.set_str("user.email", "test@test.com").unwrap();

        let mock = MockLlmProvider::new();
        let engine = BackfillEngine::new(
            dir.path().to_path_buf(),
            dir.path().join(".lory"),
            BackfillConfig {
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0);
        assert_eq!(result.processed, 0);
    }

    #[test]
    fn format_note_content_roundtrip() {
        let atom = TestAtomBuilder::new()
            .commit_hash("abc1234")
            .files(&[])
            .constraints(&["Must be fast"])
            .rejected(&[("Slow option", "too slow")])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .directives(&["Watch perf"])
            .tested(&["Unit tests"])
            .source(AtomSource::Backfilled)
            .build();

        let content = format_note_content(&atom);
        assert!(content.contains("Constraint: Must be fast"));
        assert!(content.contains("Rejected: Slow option | too slow"));
        assert!(content.contains("Confidence: high"));
        assert!(content.contains("Scope-risk: narrow"));
        assert!(content.contains("Directive: Watch perf"));
        assert!(content.contains("Tested: Unit tests"));
        assert!(content.contains("Backfilled-by: lory "));
    }

    #[test]
    fn format_note_content_empty_reason_rejection() {
        let atom = TestAtomBuilder::new()
            .commit_hash("def5678")
            .files(&[])
            .rejected(&[("Alternative", "")])
            .source(AtomSource::Backfilled)
            .build();

        let content = format_note_content(&atom);
        assert!(content.starts_with("Rejected: Alternative\n"));
        // Must NOT contain a pipe separator when reason is empty
        assert!(!content.contains('|'));
        assert!(content.contains("Backfilled-by: lory "));
    }

    // ── New tests: check_skip_reason ────────────────────────────────

    #[test]
    fn check_skip_reason_returns_none_for_plain_atom() {
        let atom = TestAtomBuilder::new().build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_none());
    }

    #[test]
    fn check_skip_reason_skips_atom_with_constraints() {
        let atom = TestAtomBuilder::new()
            .constraints(&["Must be fast"])
            .build();
        let reason = BackfillEngine::check_skip_reason(&atom);
        assert!(reason.is_some());
        assert!(reason.unwrap().contains("trailers"));
    }

    #[test]
    fn check_skip_reason_skips_atom_with_confidence() {
        let atom = TestAtomBuilder::new().confidence(Confidence::High).build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_some());
    }

    #[test]
    fn check_skip_reason_skips_git_note_source() {
        let atom = TestAtomBuilder::new().source(AtomSource::GitNote).build();
        let reason = BackfillEngine::check_skip_reason(&atom);
        assert!(reason.is_some());
        assert!(reason.unwrap().contains("git note"));
    }

    // ── New tests: dry_run candidate identification ─────────────────

    #[test]
    fn dry_run_identifies_candidates_up_to_limit() {
        let test_repo = TestRepo::new();
        for i in 0..5 {
            test_repo.commit(&format!("Commit {i}"), &[(&format!("f{i}.txt"), "content")]);
        }

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 3,
                ..Default::default()
            },
        );

        let candidates = engine.dry_run().unwrap();
        assert_eq!(candidates.len(), 3, "should respect limit");
    }

    #[test]
    fn dry_run_marks_annotated_commits_as_skipped() {
        let test_repo = TestRepo::new();
        // Commit with existing Lory trailers in the message
        test_repo.commit(
            "Fix thing\n\nConstraint: Existing\nConfidence: high",
            &[("a.txt", "aaa")],
        );
        // Plain commit
        test_repo.commit("Plain commit", &[("b.txt", "bbb")]);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                ..Default::default()
            },
        );

        let candidates = engine.dry_run().unwrap();
        let skipped: Vec<_> = candidates
            .iter()
            .filter(|c| c.skip_reason.is_some())
            .collect();
        let eligible: Vec<_> = candidates
            .iter()
            .filter(|c| c.skip_reason.is_none())
            .collect();

        assert!(!skipped.is_empty(), "should have at least one skipped");
        assert!(!eligible.is_empty(), "should have at least one eligible");
    }

    #[test]
    fn dry_run_caches_diff_text() {
        let test_repo = TestRepo::new();
        test_repo.commit("Initial", &[("a.txt", "content")]);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig::default(),
        );

        let candidates = engine.dry_run().unwrap();
        assert!(!candidates.is_empty());
        for c in &candidates {
            assert!(c.diff_text.is_some(), "diff_text should be cached");
        }
    }

    /// Mock LLM provider that returns `RateLimited` for the first N calls
    /// per commit, then succeeds with a fixed response.
    struct RateLimitMockProvider {
        calls: Mutex<HashMap<String, u32>>,
        fail_count: u32,
    }

    impl RateLimitMockProvider {
        fn new(fail_count: u32) -> Self {
            Self {
                calls: Mutex::new(HashMap::new()),
                fail_count,
            }
        }
    }

    impl LlmProvider for RateLimitMockProvider {
        async fn analyze_commit(
            &self,
            commit_hash: &str,
            message: &str,
            _diff: &str,
            timestamp: &str,
            author: &str,
        ) -> Result<LoryAtom, super::super::BackfillError> {
            let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
            let count = calls.entry(commit_hash.to_string()).or_insert(0);
            *count += 1;
            if *count <= self.fail_count {
                return Err(super::super::BackfillError::RateLimited);
            }
            drop(calls);

            let response_text = "Constraint: Generated after retry\nConfidence: medium";
            let trailers = prompt::parse_llm_response(response_text);
            let ts = crate::time::parse_rfc3339(timestamp).unwrap_or_else(|_| crate::time::now());
            let author_parts: Vec<&str> = author.splitn(2, " <").collect();
            let author_struct = Author {
                name: author_parts.first().unwrap_or(&"").to_string(),
                email: author_parts
                    .get(1)
                    .map(|e| e.trim_end_matches('>'))
                    .unwrap_or("")
                    .to_string(),
            };
            prompt::trailers_to_atom(commit_hash, ts, author_struct, vec![], message, &trailers)
        }
    }

    // ── Error handling tests ───────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn backfill_retries_on_rate_limit_then_succeeds() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        // Fail twice with RateLimited, then succeed on third attempt
        let mock = RateLimitMockProvider::new(2);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 1, "should succeed after retries");
        assert_eq!(result.atoms[0].commit_hash, h1);

        // Verify the mock was called 3 times for this commit
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[&h1], 3, "should have retried twice then succeeded");
    }

    #[tokio::test(start_paused = true)]
    async fn backfill_gives_up_after_max_rate_limit_retries() {
        let test_repo = TestRepo::new();
        let _h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        // Always return RateLimited (exceed MAX_RETRIES)
        let mock = RateLimitMockProvider::new(10);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0, "should give up after max retries");
        assert!(
            result.skipped >= 1,
            "failed commit should be counted as skipped"
        );
    }

    #[tokio::test]
    async fn backfill_partial_batch_failure() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        let h2 = test_repo.commit("Second commit", &[("b.txt", "bbb")]);
        let h3 = test_repo.commit("Third commit", &[("c.txt", "ccc")]);

        let mock = MockLlmProvider::new();
        // h3 processed first (newest), h2 fails, h1 succeeds
        mock.add_response(&h3, "Constraint: Feature C\nConfidence: high");
        mock.add_error(
            &h2,
            super::super::BackfillError::Llm {
                provider: "mock".to_string(),
                status: 500,
                message: "server error".to_string(),
                retryable: false,
            },
        );
        mock.add_response(&h1, "Constraint: Feature A\nConfidence: low");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        // Two should succeed, one should fail
        assert_eq!(result.atoms.len(), 2, "two commits should succeed");
        assert!(
            result.skipped >= 1,
            "one commit should be skipped due to error"
        );
        assert_eq!(result.processed, 3, "all three should be processed");
    }

    #[tokio::test]
    async fn backfill_handles_empty_diff_commit() {
        let test_repo = TestRepo::new();
        // Create an initial commit, then an empty commit (same tree, different message)
        test_repo.commit("First commit", &[("a.txt", "content")]);
        // Commit with same file content — diff will be empty
        let h2 = test_repo.commit("Second commit same content", &[("a.txt", "content")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&h2, "Constraint: No-op change\nConfidence: low");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        // Should not panic or error — empty diffs are handled gracefully
        let result = engine.run(&mock, None, None).await.unwrap();
        // The engine processes what it can; the commit may be skipped or processed
        // depending on whether the diff is truly empty. Either way, no panic.
        assert!(
            result.processed + result.skipped >= 1,
            "engine should handle empty-diff commits without error"
        );
    }

    #[test]
    fn dry_run_marks_noted_commits_as_skipped() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);
        test_repo.commit("Second commit", &[("b.txt", "bbb")]);

        // Add a lory note to h1
        test_repo.add_note(&h1, "Constraint: Already done");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                ..Default::default()
            },
        );

        let candidates = engine.dry_run().unwrap();
        let noted = candidates.iter().find(|c| c.commit_hash == h1);
        assert!(
            noted.is_none_or(|c| c.skip_reason.is_some()),
            "commit with existing note should be skipped"
        );
    }

    // ── New tests: malformed / empty LLM responses ─────────────────────

    #[tokio::test]
    async fn backfill_handles_empty_llm_response() {
        let test_repo = TestRepo::new();
        let _h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&_h1, "");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        // Empty responses yield no trailers — commit is skipped, not a hard error.
        assert_eq!(result.atoms.len(), 0);
        assert!(result.skipped >= 1);
    }

    #[tokio::test]
    async fn backfill_handles_whitespace_only_llm_response() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&h1, "   \n\n\t\n  ");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0);
    }

    // ── New tests: retryable Llm errors (not rate-limited) ─────────────

    /// Mock provider that returns a retryable Llm error for the first N calls.
    struct RetryableLlmErrorProvider {
        calls: Mutex<HashMap<String, u32>>,
        fail_count: u32,
    }

    impl LlmProvider for RetryableLlmErrorProvider {
        async fn analyze_commit(
            &self,
            commit_hash: &str,
            message: &str,
            _diff: &str,
            timestamp: &str,
            author: &str,
        ) -> Result<LoryAtom, super::super::BackfillError> {
            let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
            let count = calls.entry(commit_hash.to_string()).or_insert(0);
            *count += 1;
            let n = *count;
            drop(calls);
            if n <= self.fail_count {
                return Err(super::super::BackfillError::Llm {
                    provider: "mock".to_string(),
                    status: 503,
                    message: "temporary upstream failure".to_string(),
                    retryable: true,
                });
            }
            let trailers = prompt::parse_llm_response("Constraint: OK\nConfidence: low");
            let ts = crate::time::parse_rfc3339(timestamp).unwrap_or_else(|_| crate::time::now());
            let author_struct = Author {
                name: author.split(" <").next().unwrap_or("").to_string(),
                email: String::new(),
            };
            prompt::trailers_to_atom(commit_hash, ts, author_struct, vec![], message, &trailers)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn backfill_retries_on_retryable_llm_error() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        let mock = RetryableLlmErrorProvider {
            calls: Mutex::new(HashMap::new()),
            fail_count: 1,
        };

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 1);
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[&h1], 2, "retryable error should trigger one retry");
    }

    #[tokio::test]
    async fn backfill_gives_up_on_non_retryable_llm_error_immediately() {
        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First commit", &[("a.txt", "aaa")]);

        // Count invocations via MockLlmProvider's error path (non-retryable).
        let mock = MockLlmProvider::new();
        mock.add_error(
            &h1,
            super::super::BackfillError::Llm {
                provider: "mock".to_string(),
                status: 400,
                message: "bad request".to_string(),
                retryable: false,
            },
        );

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0);
        assert!(result.skipped >= 1);
    }

    // ── New tests: batch / limit enforcement ───────────────────────────

    #[tokio::test]
    async fn backfill_limit_zero_processes_nothing() {
        let test_repo = TestRepo::new();
        test_repo.commit("First", &[("a.txt", "aaa")]);
        test_repo.commit("Second", &[("b.txt", "bbb")]);

        let mock = MockLlmProvider::new();
        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 0,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.atoms.len(), 0);
        assert_eq!(result.processed, 0);
    }

    #[test]
    fn dry_run_limit_zero_returns_no_candidates() {
        let test_repo = TestRepo::new();
        test_repo.commit("First", &[("a.txt", "aaa")]);
        test_repo.commit("Second", &[("b.txt", "bbb")]);

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 0,
                ..Default::default()
            },
        );
        let candidates = engine.dry_run().unwrap();
        assert!(candidates.is_empty());
    }

    #[tokio::test]
    async fn backfill_batch_much_larger_than_limit() {
        let test_repo = TestRepo::new();
        for i in 0..20 {
            test_repo.commit(&format!("c{i}"), &[(&format!("f{i}.txt"), "x")]);
        }

        let mock = MockLlmProvider::new();
        // Don't pre-register responses — unknown hashes will return parse errors.
        // Point is to verify we never process more than `limit`.
        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 4,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        let result = engine.run(&mock, None, None).await.unwrap();
        assert_eq!(result.processed, 4);
    }

    // ── New tests: pre-candidates path / progress callback ────────────

    #[tokio::test]
    async fn backfill_uses_pre_candidates_short_circuit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let test_repo = TestRepo::new();
        let h1 = test_repo.commit("First", &[("a.txt", "aaa")]);
        let _h2 = test_repo.commit("Second", &[("b.txt", "bbb")]);
        // Third commit exists in history but should NOT be processed because
        // we pass pre_candidates containing only h1.
        let _h3 = test_repo.commit("Third", &[("c.txt", "ccc")]);

        let mock = MockLlmProvider::new();
        mock.add_response(&h1, "Constraint: a\nConfidence: low");

        let engine = BackfillEngine::new(
            test_repo.path().to_path_buf(),
            test_repo.lory_dir(),
            BackfillConfig {
                limit: 10,
                rate_limit_ms: 0,
                ..Default::default()
            },
        );

        // Use dry_run then narrow the list to a single commit.
        let all = engine.dry_run().unwrap();
        let pre: Vec<BackfillCandidate> = all.into_iter().filter(|c| c.commit_hash == h1).collect();
        assert_eq!(pre.len(), 1);

        let counter = AtomicUsize::new(0);
        let cb = |_: usize, _: &BackfillCandidate, _: Option<&LoryAtom>| {
            counter.fetch_add(1, Ordering::SeqCst);
        };

        let result = engine.run(&mock, Some(&cb), Some(pre)).await.unwrap();
        assert_eq!(
            result.processed, 1,
            "only the supplied pre-candidate should be processed"
        );
        assert_eq!(result.atoms.len(), 1);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    // ── New tests: format_note_content edge cases ─────────────────────

    #[test]
    fn format_note_content_includes_all_fields() {
        let atom = TestAtomBuilder::new()
            .commit_hash("f0c123")
            .files(&[])
            .constraints(&["C1", "C2"])
            .rejected(&[("Alt1", "reason1"), ("Alt2", "")])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(crate::atom::Reversibility::Clean)
            .directives(&["D1", "D2"])
            .tested(&["T1"])
            .not_tested(&["NT1"])
            .source(AtomSource::Backfilled)
            .build();

        let content = format_note_content(&atom);
        assert!(content.contains("Constraint: C1"));
        assert!(content.contains("Constraint: C2"));
        assert!(content.contains("Rejected: Alt1 | reason1"));
        assert!(content.contains("Rejected: Alt2\n") || content.ends_with("Rejected: Alt2"));
        assert!(content.contains("Confidence: high"));
        assert!(content.contains("Scope-risk: narrow"));
        assert!(content.contains("Reversibility: clean"));
        assert!(content.contains("Directive: D1"));
        assert!(content.contains("Directive: D2"));
        assert!(content.contains("Tested: T1"));
        assert!(content.contains("Not-tested: NT1"));
        assert!(content.contains("Backfilled-by: lory "));
    }

    #[test]
    fn format_note_content_only_backfilled_marker_when_empty() {
        let atom = TestAtomBuilder::new()
            .commit_hash("empty1")
            .files(&[])
            .source(AtomSource::Backfilled)
            .build();
        let content = format_note_content(&atom);
        assert!(content.starts_with("Backfilled-by: lory "));
    }

    // ── New tests: check_skip_reason coverage ─────────────────────────

    #[test]
    fn check_skip_reason_skips_on_rejected_trailer() {
        let atom = TestAtomBuilder::new()
            .rejected(&[("Alt", "reason")])
            .build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_some());
    }

    #[test]
    fn check_skip_reason_skips_on_directives() {
        let atom = TestAtomBuilder::new().directives(&["watch perf"]).build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_some());
    }

    #[test]
    fn check_skip_reason_skips_on_scope_risk() {
        let atom = TestAtomBuilder::new().scope_risk(ScopeRisk::Narrow).build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_some());
    }

    #[test]
    fn check_skip_reason_skips_on_reversibility() {
        let atom = TestAtomBuilder::new()
            .reversibility(crate::atom::Reversibility::Clean)
            .build();
        assert!(BackfillEngine::check_skip_reason(&atom).is_some());
    }

    // ── New tests: BackfillConfig::default sanity ─────────────────────

    #[test]
    fn backfill_config_default_values_are_sane() {
        let c = BackfillConfig::default();
        assert!(c.limit > 0);
        assert!(c.max_diff_lines > 0);
        assert!(c.range.is_none());
        assert!(!c.model.is_empty());
    }
}
