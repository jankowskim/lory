//! Query engine — executes path-scoped queries against the local index.
//!
//! [`QueryEngine`] is the main entry point for all query operations. It
//! coordinates index lookup, relevance scoring, and token-budget trimming
//! to produce ranked, budget-aware results.
//!
//! See spec Section 7 (Layer D: Agent Adapter) and Section 11 (Relevance Scoring).
//!
//! # Architecture
//!
//! ```text
//! QueryEngine
//!   ├── IndexStore::query_by_path()     — retrieve matching atoms
//!   ├── scoring::score_atom()           — rank by relevance
//!   └── budget::trim_to_budget()        — fit within token budget
//! ```
//!
//! # Usage
//!
//! ```no_run
//! use lory_core::query::engine::{QueryEngine, QueryOpts, QueryResult};
//! use lory_core::index::store::IndexStore;
//! use lory_core::config::LoryConfig;
//! use std::path::Path;
//!
//! let store = IndexStore::open_or_create(Path::new(".lory")).unwrap();
//! let config = LoryConfig::default();
//! let engine = QueryEngine::new(store, config);
//!
//! let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
//! println!("Matched {} atoms ({} omitted)", result.atoms.len(), result.omitted_count);
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::LoryError;
use crate::atom::{LoryAtom, RelationshipKind};
use crate::config::LoryConfig;
use crate::git::parser::GitParser;
use crate::index::IndexError;
use crate::index::store::IndexStore;
use crate::index::sync::IndexSync;

// ── Query engine ─────────────────────────────────────────────────────────

/// The central query coordinator.
///
/// Owns an [`IndexStore`] and a [`LoryConfig`], and exposes high-level
/// query methods that handle scoring, filtering, and budget trimming
/// internally.
///
/// All query methods accept a `path` argument which uses the same
/// component-boundary matching semantics as [`IndexStore::query_by_path`]:
///
/// - `"src/auth/"` or `"src/auth"` — matches files under `src/auth/`
/// - `"src/auth/mod.rs"` — exact file match
pub struct QueryEngine {
    store: IndexStore,
    config: LoryConfig,
}

impl QueryEngine {
    /// Create a new query engine backed by the given store and config.
    pub fn new(store: IndexStore, config: LoryConfig) -> Self {
        Self { store, config }
    }

    /// Borrow the underlying index store.
    pub fn store(&self) -> &IndexStore {
        &self.store
    }

    /// Borrow the configuration.
    pub fn config(&self) -> &LoryConfig {
        &self.config
    }

    /// Open a git repo, sync (or create) the persistent `.lory/index.db`,
    /// load config, and return a ready-to-query engine plus the repo root.
    ///
    /// This is the shared bootstrap used by both the CLI and MCP server.
    /// When `in_memory` is true the index is built from a full git scan
    /// into an ephemeral SQLite database (nothing written to disk).
    ///
    /// # Errors
    ///
    /// [`IndexError::NotBuilt`] when `[index] auto_init = false` and `lory
    /// init` has not built the persistent index: nothing is created then,
    /// not even `.lory/` (lory-0bs3). The in-memory index is always built.
    pub fn from_repo(repo_path: &Path, in_memory: bool) -> Result<(Self, PathBuf), LoryError> {
        let parser = GitParser::open(repo_path)?;
        let repo_root = parser.workdir()?;

        if in_memory {
            let store = IndexStore::open_in_memory()?;
            let mut sync = IndexSync::new(parser, store);
            sync.full_scan()?;
            let lory_dir = repo_root.join(".lory");
            let config = if lory_dir.exists() {
                match crate::config::load_config(&lory_dir) {
                    Ok(cfg) => cfg,
                    Err(e) => {
                        tracing::warn!(
                            lory_dir = %lory_dir.display(),
                            error = %e,
                            "failed to load .lory/config.toml, falling back to default config",
                        );
                        LoryConfig::default()
                    }
                }
            } else {
                LoryConfig::default()
            };
            return Ok((Self::new(sync.into_store(), config), repo_root));
        }

        let lory_dir = repo_root.join(".lory");
        let config = crate::config::load_config(&lory_dir)?;
        if !config.index.auto_init && !IndexStore::db_path(&lory_dir).is_file() {
            return Err(IndexError::NotBuilt.into());
        }
        std::fs::create_dir_all(&lory_dir)
            .map_err(|e| crate::index::IndexError::io(&lory_dir, "create_dir_all", e))?;

        let store = IndexStore::open_or_create(&lory_dir)?;
        let mut engine = Self::new(store, config);
        engine.sync(parser)?;
        Ok((engine, repo_root))
    }

    /// Bring the index up to date with the repository `parser` reads:
    /// [`IndexSync::ensure_current`], or only [`IndexSync::ensure_built`]
    /// when `[index] auto_sync = false`, where the user refreshes the index
    /// with `lory init` instead (lory-1o7v).
    ///
    /// With `[index] auto_init = false` the first build is the user's too:
    /// an index that `lory init` has not completed is an
    /// [`IndexError::NotBuilt`] error rather than a full scan (lory-0bs3).
    ///
    /// [`from_repo`](Self::from_repo) calls this once. A long-lived engine,
    /// like the MCP server's, calls it again before each query so it sees
    /// commits and notes made since it started (lory-2m0u). When nothing
    /// moved, that costs a sync-state read and two ref lookups.
    pub fn sync(&mut self, parser: GitParser) -> Result<(), IndexError> {
        let mut sync = IndexSync::new(parser, &mut self.store);
        if !self.config.index.auto_init && !sync.is_built()? {
            return Err(IndexError::NotBuilt);
        }
        if self.config.index.auto_sync {
            sync.ensure_current()?;
        } else {
            sync.ensure_built()?;
        }
        Ok(())
    }

    /// Full context query: retrieve all atom types, scored and budget-trimmed.
    ///
    /// This is the primary query method powering `lory context <path>`.
    ///
    /// # Algorithm
    ///
    /// 1. Retrieve all atoms matching `path` from the index.
    /// 2. Score each atom using [`scoring::score_atom`](super::scoring::score_atom)
    ///    with the configured [`ScoringWeights`](crate::config::ScoringWeights).
    /// 3. Sort by score descending (highest relevance first).
    /// 4. Apply `--since` filter if `opts.since` is set.
    /// 5. Trim to token budget via `budget::trim_to_budget`.
    /// 6. If atoms were omitted, append a budget summary.
    ///
    /// # Errors
    ///
    /// Returns [`IndexError`] if the underlying SQLite query fails.
    pub fn context(&self, path: &str, opts: &QueryOpts) -> Result<QueryResult, IndexError> {
        let now = crate::time::now();
        // NOTE: Single-element Vec allocation per request is intentional for API
        // consistency — score_atom() accepts a slice to support multi-path queries.
        // The overhead is negligible (~32 bytes + one String clone).
        let query_paths = vec![path.to_string()];

        // 1. Retrieve all matching atoms. Query engine handles its own
        // token-budget truncation downstream, so no SQL-level LIMIT is
        // applied here (lory-un3 caps are scoped to the stale path).
        let mut atoms = self.store.query_by_path(path, None)?;

        // 2. Apply --since filter
        if let Some(since) = opts.since {
            atoms.retain(|a| a.timestamp >= since);
        }

        let total_matched = atoms.len();

        // 3. Score each atom
        let mut scored: Vec<ScoredAtom> = atoms
            .into_iter()
            .map(|atom| {
                let score =
                    super::scoring::score_atom(&atom, &query_paths, now, &self.config.scoring);
                ScoredAtom {
                    atom,
                    score,
                    compacted: false,
                }
            })
            .collect();

        // 3b. Apply supersession penalty — atoms that have been superseded by
        // another atom (via a Supersedes: trailer) get their score reduced.
        // This is single-hop: if A supersedes B, B is penalised. Transitive
        // chains (A supersedes B supersedes C) are not yet followed.
        //
        // Normalize both sides to a fixed `MIN_HASH_PREFIX`-char prefix so
        // the lookup is a single O(1) `HashSet::contains` per atom rather
        // than the previous bidirectional `starts_with` scan, which was
        // O(scored × superseded) and showed up on the hot path for large
        // repos with many `Supersedes` trailers. Hashes shorter than the
        // prefix could never match under the old rule either
        // (it required `len >= MIN_HASH_PREFIX` on both sides), so
        // filtering them out here preserves behaviour exactly.
        //
        // Git commit hashes are ASCII hex by construction, so direct byte
        // slicing on `MIN_HASH_PREFIX` is safe — no `floor_char_boundary`
        // needed.
        const MIN_HASH_PREFIX: usize = 7;
        // Owned `String` (not `&str` borrowed from `scored`) so the
        // subsequent `&mut scored` loop does not conflict with the set's
        // lifetime. A 7-byte allocation per Supersedes trailer is cheap
        // compared with the O(N²) scan we're replacing.
        let superseded: HashSet<String> = scored
            .iter()
            .flat_map(|sa| {
                sa.atom.related.iter().filter_map(|rel| {
                    if rel.kind == RelationshipKind::Supersedes
                        && rel.commit_hash.len() >= MIN_HASH_PREFIX
                    {
                        Some(rel.commit_hash[..MIN_HASH_PREFIX].to_string())
                    } else {
                        None
                    }
                })
            })
            .collect();
        if !superseded.is_empty() {
            for sa in &mut scored {
                let is_superseded = sa.atom.commit_hash.len() >= MIN_HASH_PREFIX
                    && superseded.contains(&sa.atom.commit_hash[..MIN_HASH_PREFIX]);
                sa.score = super::scoring::apply_supersession_penalty(sa.score, is_superseded);
            }
        }

        // 3c. Compact stale atoms — atoms with high staleness get their body
        // replaced with a one-line summary and child records cleared. This
        // reduces token consumption before budget trimming (lory-e18j).
        {
            let compaction_threshold = super::compact::DEFAULT_COMPACTION_THRESHOLD;
            for sa in &mut scored {
                #[allow(clippy::cast_precision_loss)]
                let days_old =
                    crate::time::seconds_between(sa.atom.timestamp, now) as f64 / 86400.0;
                let staleness = super::scoring::staleness_score(days_old);
                if super::compact::should_compact(staleness, compaction_threshold) {
                    super::compact::compact_atom_in_place(&mut sa.atom);
                    sa.compacted = true;
                }
            }
        }

        // 4. Sort by score descending
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // 4b. Deduplicate constraints, rejections, and directives across atoms.
        // Higher-scored atoms (earlier in the sorted list) keep their children;
        // lower-scored atoms with identical content (by content_hash) have those
        // children removed to avoid redundant information in the output.
        dedup_child_records(&mut scored);

        // 5. Trim to token budget
        let budget = opts
            .max_tokens
            .unwrap_or(self.config.query.default_max_tokens);
        let budget_result = super::budget::trim_to_budget(scored, budget);

        Ok(QueryResult {
            atoms: budget_result.included,
            omitted_count: budget_result.omitted_count,
            total_matched,
            budget_summary: budget_result.summary,
        })
    }

    /// Query constraints only.
    ///
    /// Returns constraint records matching `path`, optionally including
    /// stale constraints (those older than `stale.staleness_threshold_days`).
    ///
    /// When `include_stale` is `false`, constraints from atoms whose
    /// timestamp is older than the staleness threshold are filtered out.
    pub fn constraints(
        &self,
        path: &str,
        include_stale: bool,
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<ConstraintResult>, IndexError> {
        self.constraints_batch(&[path], include_stale, since)
    }

    /// Query rejected alternatives only.
    ///
    /// Returns rejection records matching `path`. If `keyword` is provided,
    /// filters to rejections whose alternative or reason contains the keyword
    /// (case-insensitive substring match).
    pub fn rejected(
        &self,
        path: &str,
        keyword: Option<&str>,
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<RejectionResult>, IndexError> {
        self.rejected_batch(&[path], keyword, since)
    }

    /// Query directives only.
    ///
    /// Returns forward-looking instructions for future modifiers of files
    /// matching `path`.
    pub fn directives(
        &self,
        path: &str,
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<DirectiveResult>, IndexError> {
        self.directives_batch(&[path], since)
    }

    /// Batch variant of [`constraints`](Self::constraints) — queries all paths in a single SQL call.
    ///
    /// Eliminates the N+1 query pattern when multiple paths are involved.
    pub fn constraints_batch(
        &self,
        paths: &[&str],
        include_stale: bool,
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<ConstraintResult>, IndexError> {
        let records = self.store.query_constraints_batch(paths)?;
        let threshold_days = self.config.stale.staleness_threshold_days;
        let now = crate::time::now();

        let results = records
            .into_iter()
            .map(|record| {
                let is_stale = is_timestamp_stale(&record.timestamp, now, threshold_days);
                ConstraintResult { record, is_stale }
            })
            .filter(|cr| include_stale || !cr.is_stale)
            .filter(|cr| passes_since_filter(&cr.record.timestamp, since))
            .collect();

        Ok(results)
    }

    /// Batch variant of [`rejected`](Self::rejected) — queries all paths in a single SQL call.
    pub fn rejected_batch(
        &self,
        paths: &[&str],
        keyword: Option<&str>,
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<RejectionResult>, IndexError> {
        let records = self.store.query_rejections_batch(paths)?;

        let kw_lower = keyword.map(|kw| kw.to_lowercase());
        let results: Vec<RejectionResult> = records
            .into_iter()
            .filter(|r| {
                if let Some(ref kw) = kw_lower {
                    r.alternative.to_lowercase().contains(kw)
                        || r.reason.to_lowercase().contains(kw)
                } else {
                    true
                }
            })
            .map(|record| RejectionResult { record })
            .filter(|rr| passes_since_filter(&rr.record.timestamp, since))
            .collect();

        Ok(results)
    }

    /// Batch variant of [`directives`](Self::directives) — queries all paths in a single SQL call.
    pub fn directives_batch(
        &self,
        paths: &[&str],
        since: Option<crate::time::Timestamp>,
    ) -> Result<Vec<DirectiveResult>, IndexError> {
        let records = self.store.query_directives_batch(paths)?;
        Ok(records
            .into_iter()
            .map(|record| DirectiveResult { record })
            .filter(|dr| passes_since_filter(&dr.record.timestamp, since))
            .collect())
    }

    /// Like [`constraints_batch`](Self::constraints_batch) but returns results grouped by file path.
    ///
    /// Each key in the returned map is a file path from the index; the value
    /// is the list of constraint results whose atom includes that file.
    pub fn constraints_batch_grouped(
        &self,
        paths: &[&str],
        include_stale: bool,
    ) -> Result<HashMap<String, Vec<ConstraintResult>>, IndexError> {
        let rows = self.store.query_constraints_batch_grouped(paths)?;
        let threshold_days = self.config.stale.staleness_threshold_days;
        let now = crate::time::now();

        let mut map: HashMap<String, Vec<ConstraintResult>> = HashMap::new();
        for (file_path, record) in rows {
            let is_stale = is_timestamp_stale(&record.timestamp, now, threshold_days);
            if include_stale || !is_stale {
                map.entry(file_path)
                    .or_default()
                    .push(ConstraintResult { record, is_stale });
            }
        }
        Ok(map)
    }

    /// Like [`rejected_batch`](Self::rejected_batch) but returns results grouped by file path.
    pub fn rejected_batch_grouped(
        &self,
        paths: &[&str],
        keyword: Option<&str>,
    ) -> Result<HashMap<String, Vec<RejectionResult>>, IndexError> {
        let rows = self.store.query_rejections_batch_grouped(paths)?;
        let kw_lower = keyword.map(|kw| kw.to_lowercase());

        let mut map: HashMap<String, Vec<RejectionResult>> = HashMap::new();
        for (file_path, record) in rows {
            let dominated = if let Some(ref kw) = kw_lower {
                record.alternative.to_lowercase().contains(kw)
                    || record.reason.to_lowercase().contains(kw)
            } else {
                true
            };
            if dominated {
                map.entry(file_path)
                    .or_default()
                    .push(RejectionResult { record });
            }
        }
        Ok(map)
    }

    /// Like [`directives_batch`](Self::directives_batch) but returns results grouped by file path.
    pub fn directives_batch_grouped(
        &self,
        paths: &[&str],
    ) -> Result<HashMap<String, Vec<DirectiveResult>>, IndexError> {
        let rows = self.store.query_directives_batch_grouped(paths)?;
        let mut map: HashMap<String, Vec<DirectiveResult>> = HashMap::new();
        for (file_path, record) in rows {
            map.entry(file_path)
                .or_default()
                .push(DirectiveResult { record });
        }
        Ok(map)
    }

    /// Knowledge coverage map.
    ///
    /// Reports files under `path` that have associated lory atoms, along
    /// with atom counts and the most recent atom timestamp per file.
    ///
    /// **Important:** This only reports files the index knows about (i.e.,
    /// files that appear in at least one indexed commit). It cannot detect
    /// files with *no* lory context because it has no access to the full
    /// working tree, which is why [`CoverageReport`] has no percentage
    /// field — a ratio computed from `covered.len() / (covered.len() + 0)`
    /// would always be 100%. Callers that want a real ratio must merge the
    /// report with the full repository file list themselves.
    pub fn coverage(&self, path: &str) -> Result<CoverageReport, IndexError> {
        let rows = self.store.query_file_coverage(path)?;

        let covered: Vec<FileCoverage> = rows
            .into_iter()
            .map(|row| {
                let latest = crate::time::parse_rfc3339(&row.latest_timestamp)
                    .unwrap_or_else(|_| {
                        tracing::warn!(ts = %row.latest_timestamp, "invalid timestamp in coverage row, using epoch");
                        crate::time::Timestamp::UNIX_EPOCH
                    });
                FileCoverage {
                    path: row.file_path,
                    atom_count: row.atom_count,
                    latest_atom: latest,
                }
            })
            .collect();

        let total_files = covered.len();

        Ok(CoverageReport {
            covered,
            uncovered: Vec::new(),
            total_files,
        })
    }

    /// Merged coverage across multiple paths.
    ///
    /// Calls [`coverage`](Self::coverage) for each path and deduplicates
    /// the results. This is the method that both the CLI and MCP crate
    /// should use so the calculation lives in `lory-core` (not in adapter
    /// code).
    ///
    /// See [`coverage`](Self::coverage) for why no percentage is reported.
    pub fn coverage_multi(&self, paths: &[&str]) -> Result<CoverageReport, IndexError> {
        let mut all_covered: Vec<FileCoverage> = Vec::new();
        let mut all_uncovered: Vec<String> = Vec::new();

        for path in paths {
            let r = self.coverage(path)?;
            all_covered.extend(r.covered);
            all_uncovered.extend(r.uncovered);
        }

        // Deduplicate covered files by path
        all_covered.sort_by(|a, b| a.path.cmp(&b.path));
        all_covered.dedup_by(|a, b| {
            if a.path == b.path {
                // Keep the entry with higher atom_count in b (the survivor)
                if a.atom_count > b.atom_count {
                    b.atom_count = a.atom_count;
                }
                if a.latest_atom > b.latest_atom {
                    b.latest_atom = a.latest_atom;
                }
                true
            } else {
                false
            }
        });

        all_uncovered.sort();
        all_uncovered.dedup();

        let total_files = all_covered.len() + all_uncovered.len();

        Ok(CoverageReport {
            covered: all_covered,
            uncovered: all_uncovered,
            total_files,
        })
    }
}

/// Should a record whose RFC 3339 timestamp string is `timestamp` pass a
/// `--since <date>` filter?
///
/// Unparseable timestamps default to `true` (included) so a malformed entry
/// in the index can't silently hide records from queries; callers that need
/// strict filtering should validate inputs upstream. The three batch query
/// methods (`constraints_batch`, `rejected_batch`, `directives_batch`)
/// previously inlined the same closure three times, which meant any
/// change to the fallback policy had to be replicated everywhere and the
/// compiler could not warn on drift.
fn passes_since_filter(timestamp: &str, since: Option<crate::time::Timestamp>) -> bool {
    let Some(since) = since else {
        return true;
    };
    crate::time::parse_rfc3339(timestamp)
        .map(|t| t >= since)
        .unwrap_or(true)
}

/// Check if an RFC 3339 timestamp string is older than `threshold_days`.
fn is_timestamp_stale(timestamp: &str, now: crate::time::Timestamp, threshold_days: u64) -> bool {
    let Ok(ts) = crate::time::parse_rfc3339(timestamp) else {
        return true; // unparseable = treat as stale (fail-safe)
    };
    crate::time::days_between(ts, now) > i64::try_from(threshold_days).unwrap_or(i64::MAX)
}

// ── Child-record deduplication ───────────────────────────────────────────

/// Remove duplicate constraints, rejections, directives, tested, and
/// not-tested records from lower-scored atoms when a higher-scored atom
/// already contains the same content.
///
/// The input `scored` must be sorted by score descending. For each atom
/// (processed in order), its content hashes are collected into a seen-set.
/// Later atoms with matching hashes have those child records removed.
/// Within-atom duplicates are removed as a side effect — identical
/// entries within the same atom's list (common when a commit has BOTH
/// trailer-block trailers and a backfilled git note repeating the same
/// content) get collapsed on the second `seen.insert()` call.
///
/// Content hashes are computed via [`compute_content_hash`](crate::index::store::compute_content_hash)
/// using normalized (lowercase, trimmed) text. This handles minor whitespace
/// and case differences across commits.
///
/// `tested` and `not_tested` were originally omitted from this pass
/// (lory-byp8). Commits that had both a trailer block AND a
/// `Backfilled-by` note containing identical Tested/Not-tested entries
/// surfaced every entry twice in `lory context` output. Symmetric with
/// the existing three fields keeps the display consistent across all
/// list-valued trailer types.
fn dedup_child_records(scored: &mut [ScoredAtom]) {
    use crate::index::store::compute_content_hash;

    let mut seen: HashSet<String> = HashSet::new();

    for sa in scored.iter_mut() {
        // Collect hashes for constraints from this atom; retain only unseen ones.
        sa.atom.constraints.retain(|text| {
            let hash = compute_content_hash("constraint", text);
            seen.insert(hash)
        });

        // Rejections: hash over alternative + reason.
        sa.atom.rejected.retain(|rej| {
            let hash =
                compute_content_hash("rejection", &format!("{}\0{}", rej.alternative, rej.reason));
            seen.insert(hash)
        });

        // Directives.
        sa.atom.directives.retain(|text| {
            let hash = compute_content_hash("directive", text);
            seen.insert(hash)
        });

        // Tested / not-tested (lory-byp8). Identical entries surface when
        // a commit carries both trailer-block trailers and a backfilled
        // git note repeating the same content — the retain pass collapses
        // them the same way it collapses duplicate directives.
        sa.atom.tested.retain(|text| {
            let hash = compute_content_hash("tested", text);
            seen.insert(hash)
        });
        sa.atom.not_tested.retain(|text| {
            let hash = compute_content_hash("not_tested", text);
            seen.insert(hash)
        });
    }
}

// ── Query options and result types ───────────────────────────────────────

/// Options for the [`QueryEngine::context`] query.
#[derive(Debug, Clone, Default)]
pub struct QueryOpts {
    /// Maximum token budget for output (overrides config default).
    /// `None` uses `config.query.default_max_tokens`.
    pub max_tokens: Option<u32>,
    /// Only include atoms after this date.
    pub since: Option<crate::time::Timestamp>,
}

/// Result of a full context query.
#[derive(Debug)]
pub struct QueryResult {
    /// Matching atoms, ranked by relevance score (highest first).
    pub atoms: Vec<ScoredAtom>,
    /// Number of atoms omitted due to token budget.
    pub omitted_count: usize,
    /// Total atoms matched before budget trimming.
    pub total_matched: usize,
    /// Human-readable summary of omitted atoms, if any.
    /// Example: "3 additional atoms omitted (2 constraints, 1 directive)"
    pub budget_summary: Option<String>,
}

/// A [`LoryAtom`] annotated with its computed relevance score.
#[derive(Debug, Clone)]
pub struct ScoredAtom {
    pub atom: LoryAtom,
    /// Relevance score in `[0.0, 1.0]`. See spec Section 11.1.
    pub score: f64,
    /// Whether this atom was compacted to save token budget.
    /// Compacted atoms have their body replaced with a one-line summary
    /// and child records (constraints, rejections, directives) cleared.
    pub compacted: bool,
}

/// Result record for a constraint query.
#[derive(Debug, Clone)]
pub struct ConstraintResult {
    /// The constraint record from the index.
    pub record: crate::index::store::ConstraintRecord,
    /// Whether this constraint is considered stale.
    pub is_stale: bool,
}

/// Result record for a rejection query.
#[derive(Debug, Clone)]
pub struct RejectionResult {
    /// The rejection record from the index.
    pub record: crate::index::store::RejectionRecord,
}

/// Result record for a directive query.
#[derive(Debug, Clone)]
pub struct DirectiveResult {
    /// The directive record from the index.
    pub record: crate::index::store::DirectiveRecord,
}

/// Coverage report for a path.
///
/// There is deliberately no percentage field. The engine only sees files
/// that appear in the index (i.e. in some indexed commit), so it cannot
/// enumerate uncovered files without a full working-tree listing. Any
/// ratio computed here would degenerate to `covered/(covered + 0) = 100%`
/// whenever the set is non-empty. Callers that want a real ratio must
/// merge this report with `git ls-files` output themselves.
#[derive(Debug)]
pub struct CoverageReport {
    /// Files that have at least one associated lory atom.
    pub covered: Vec<FileCoverage>,
    /// Files under the queried path with no lory atoms.
    ///
    /// Always empty when produced by [`QueryEngine::coverage`] or
    /// [`QueryEngine::coverage_multi`]; retained so adapter code that
    /// does its own working-tree walk can populate it.
    pub uncovered: Vec<String>,
    /// Total files analyzed.
    pub total_files: usize,
}

/// Coverage data for a single file.
#[derive(Debug)]
pub struct FileCoverage {
    /// File path.
    pub path: String,
    /// Number of lory atoms associated with this file.
    pub atom_count: usize,
    /// Timestamp of the most recent atom touching this file.
    pub latest_atom: crate::time::Timestamp,
}

// ── Coverage display ─────────────────────────────────────────────────────

/// Width of the visual progress bar in characters.
const BAR_WIDTH: usize = 10;

impl std::fmt::Display for CoverageReport {
    /// Render the coverage report as a visual bar chart.
    ///
    /// ```text
    /// src/auth/           ████████░░ 12 atoms (well documented)
    /// src/auth/token.rs   ██████████ 8 atoms
    /// src/api/            ██░░░░░░░░ 2 atoms (sparse)
    /// src/utils/          ░░░░░░░░░░ 0 atoms (no lory)
    /// ```
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let max_atoms = self
            .covered
            .iter()
            .map(|fc| fc.atom_count)
            .max()
            .unwrap_or(1)
            .max(1);

        // Find longest path for alignment
        let max_path_len = self
            .covered
            .iter()
            .map(|fc| fc.path.len())
            .chain(self.uncovered.iter().map(String::len))
            .max()
            .unwrap_or(0);
        let pad = max_path_len + 2;

        // Covered files
        for fc in &self.covered {
            let filled = (fc.atom_count * BAR_WIDTH).div_ceil(max_atoms);
            let filled = filled.min(BAR_WIDTH);
            let empty = BAR_WIDTH - filled;
            let bar: String = "█".repeat(filled) + &"░".repeat(empty);
            let label = coverage_label(fc.atom_count, max_atoms);
            let safe_path = crate::output::sanitize(&fc.path);
            writeln!(
                f,
                "{:<pad$}{} {} atoms{}",
                safe_path,
                bar,
                fc.atom_count,
                label,
                pad = pad
            )?;
        }

        // Uncovered files
        for path in &self.uncovered {
            let safe_path = crate::output::sanitize(path);
            let bar = "░".repeat(BAR_WIDTH);
            writeln!(f, "{safe_path:<pad$}{bar} 0 atoms (no lory)")?;
        }

        Ok(())
    }
}

/// Return a parenthetical label based on atom density.
fn coverage_label(count: usize, max: usize) -> &'static str {
    if count == 0 {
        " (no lory)"
    } else if max > 0 && count * 4 <= max {
        " (sparse)"
    } else if count >= 8 {
        " (well documented)"
    } else {
        ""
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::{Confidence, Rejection, Reversibility, ScopeRisk};
    use crate::test_fixtures::TestAtomBuilder;

    // ── Helpers ──────────────────────────────────────────────────────

    fn test_engine_with_store() -> (QueryEngine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let lory_dir = dir.path().join(".lory");
        let store = IndexStore::open_or_create(&lory_dir).unwrap();
        let config = LoryConfig::default();
        (QueryEngine::new(store, config), dir)
    }

    fn make_atom(hash: &str, files: &[&str], days_ago: i64) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash(hash)
            .author("Alice", "alice@example.com")
            .files(files)
            .days_ago(days_ago)
            .intent(&format!("Test commit {hash}"))
            .build()
    }

    fn make_rich_atom(hash: &str, files: &[&str], days_ago: i64) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash(hash)
            .author("Alice", "alice@example.com")
            .files(files)
            .days_ago(days_ago)
            .intent(&format!("Test commit {hash}"))
            .constraints(&["Must not break API"])
            .rejected(&[("Use token extension", "security policy")])
            .directives(&["Verify upstream before narrowing"])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(Reversibility::Clean)
            .build()
    }

    // ── context() ────────────────────────────────────────────────────

    #[test]
    fn context_returns_scored_atoms_sorted_by_relevance() {
        let (mut engine, _dir) = test_engine_with_store();
        // Insert atoms with different profiles
        let a = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        let b = make_atom("bbb2222bbb2222", &["src/auth/login.rs"], 200);
        let c = make_atom("ccc3333ccc3333", &["tests/unrelated.rs"], 10);
        engine.store.insert_atom(&a).unwrap();
        engine.store.insert_atom(&b).unwrap();
        engine.store.insert_atom(&c).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        // Should have 2 atoms matching src/auth/ (a and b), not c
        assert_eq!(result.total_matched, 2);
        // Scores should be descending
        for i in 1..result.atoms.len() {
            assert!(
                result.atoms[i - 1].score >= result.atoms[i].score,
                "atoms not sorted by score at index {i}"
            );
        }
    }

    #[test]
    fn context_respects_token_budget() {
        let (mut engine, _dir) = test_engine_with_store();
        // Insert several atoms
        for i in 0..10 {
            let hash = format!("aaa{i:08}aaa");
            let atom = make_rich_atom(&hash, &["src/auth/mod.rs"], i);
            engine.store.insert_atom(&atom).unwrap();
        }

        let opts = QueryOpts {
            max_tokens: Some(20),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        assert!(result.atoms.len() < 10, "budget should have excluded some");
        assert!(result.omitted_count > 0);
        assert_eq!(
            result.atoms.len() + result.omitted_count,
            result.total_matched
        );
    }

    #[test]
    fn context_budget_summary_mentions_omitted_count() {
        let (mut engine, _dir) = test_engine_with_store();
        for i in 0..5 {
            let hash = format!("aaa{i:08}aaa");
            let mut atom = make_atom(&hash, &["src/auth/mod.rs"], i);
            atom.constraints = vec!["A constraint".to_string()];
            engine.store.insert_atom(&atom).unwrap();
        }

        let opts = QueryOpts {
            max_tokens: Some(10),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        if result.omitted_count > 0
            && let Some(ref summary) = result.budget_summary
        {
            assert!(summary.contains(&result.omitted_count.to_string()));
        }
    }

    #[test]
    fn context_since_filter_excludes_old_atoms() {
        let (mut engine, _dir) = test_engine_with_store();
        let old = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 400);
        let recent = make_atom("bbb2222bbb2222", &["src/auth/login.rs"], 10);
        engine.store.insert_atom(&old).unwrap();
        engine.store.insert_atom(&recent).unwrap();

        let since = crate::time::days_before(crate::time::now(), 30);
        let opts = QueryOpts {
            since: Some(since),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        assert_eq!(result.total_matched, 1);
        assert_eq!(result.atoms[0].atom.commit_hash, "bbb2222bbb2222");
    }

    #[test]
    fn context_empty_path_returns_empty() {
        let (engine, _dir) = test_engine_with_store();
        let result = engine
            .context("nonexistent/", &QueryOpts::default())
            .unwrap();
        assert!(result.atoms.is_empty());
        assert_eq!(result.total_matched, 0);
        assert_eq!(result.omitted_count, 0);
    }

    #[test]
    fn context_no_budget_includes_all_atoms() {
        let (mut engine, _dir) = test_engine_with_store();
        for i in 0..5 {
            let hash = format!("aaa{i:08}aaa");
            engine
                .store
                .insert_atom(&make_atom(&hash, &["src/auth/mod.rs"], i))
                .unwrap();
        }

        // default budget is 4000 tokens — large enough for 5 small atoms
        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        assert_eq!(result.total_matched, 5);
        assert_eq!(result.omitted_count, 0);
    }

    // ── constraints() ────────────────────────────────────────────────

    #[test]
    fn constraints_excludes_stale_by_default() {
        let (mut engine, _dir) = test_engine_with_store();
        // Atom from 200 days ago (> default 180 threshold)
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 200);
        atom.constraints = vec!["Old constraint".to_string()];
        engine.store.insert_atom(&atom).unwrap();

        // Recent atom
        let mut recent = make_atom("bbb2222bbb2222", &["src/auth/login.rs"], 5);
        recent.constraints = vec!["Fresh constraint".to_string()];
        engine.store.insert_atom(&recent).unwrap();

        let results = engine.constraints("src/auth/", false, None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].record.content, "Fresh constraint");
        assert!(!results[0].is_stale);
    }

    #[test]
    fn constraints_includes_stale_when_requested() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 200);
        atom.constraints = vec!["Old constraint".to_string()];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.constraints("src/auth/", true, None).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].is_stale);
    }

    // ── rejected() ───────────────────────────────────────────────────

    #[test]
    fn rejected_returns_all_when_no_keyword() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom.rejected = vec![
            Rejection {
                alternative: "Use token extension".to_string(),
                reason: "security risk".to_string(),
            },
            Rejection {
                alternative: "Background refresh".to_string(),
                reason: "race condition".to_string(),
            },
        ];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.rejected("src/auth/", None, None).unwrap();
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn rejected_filters_by_keyword() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom.rejected = vec![
            Rejection {
                alternative: "Use token extension".to_string(),
                reason: "security risk".to_string(),
            },
            Rejection {
                alternative: "Background refresh".to_string(),
                reason: "race condition".to_string(),
            },
        ];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.rejected("src/auth/", Some("token"), None).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].record.alternative.contains("token"));
    }

    #[test]
    fn rejected_keyword_is_case_insensitive() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom.rejected = vec![Rejection {
            alternative: "Use TOKEN extension".to_string(),
            reason: "security".to_string(),
        }];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.rejected("src/auth/", Some("token"), None).unwrap();
        assert_eq!(results.len(), 1);
    }

    // ── directives() ─────────────────────────────────────────────────

    #[test]
    fn directives_returns_matching_records() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom.directives = vec!["Verify upstream before narrowing".to_string()];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.directives("src/auth/", None).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].record.content.contains("Verify upstream"));
    }

    #[test]
    fn directives_excludes_non_matching_paths() {
        let (mut engine, _dir) = test_engine_with_store();
        let mut atom = make_atom("aaa1111aaa1111", &["src/db/pool.rs"], 5);
        atom.directives = vec!["DB directive".to_string()];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine.directives("src/auth/", None).unwrap();
        assert!(results.is_empty());
    }

    // ── coverage() ───────────────────────────────────────────────────

    #[test]
    fn coverage_reports_covered_files() {
        let (mut engine, _dir) = test_engine_with_store();
        engine
            .store
            .insert_atom(&make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5))
            .unwrap();
        engine
            .store
            .insert_atom(&make_atom(
                "bbb2222bbb2222",
                &["src/auth/mod.rs", "src/auth/login.rs"],
                10,
            ))
            .unwrap();

        let report = engine.coverage("src/auth/").unwrap();
        assert_eq!(report.covered.len(), 2); // mod.rs and login.rs
        // mod.rs should have 2 atoms (both commits touch it)
        let mod_rs = report
            .covered
            .iter()
            .find(|f| f.path == "src/auth/mod.rs")
            .unwrap();
        assert_eq!(mod_rs.atom_count, 2);
        // login.rs should have 1 atom
        let login_rs = report
            .covered
            .iter()
            .find(|f| f.path == "src/auth/login.rs")
            .unwrap();
        assert_eq!(login_rs.atom_count, 1);
    }

    #[test]
    fn coverage_reports_total_files_from_index() {
        let (mut engine, _dir) = test_engine_with_store();
        engine
            .store
            .insert_atom(&make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5))
            .unwrap();

        let report = engine.coverage("src/auth/").unwrap();
        assert_eq!(report.total_files, 1);
        assert!(
            report.uncovered.is_empty(),
            "engine never populates uncovered"
        );
    }

    #[test]
    fn coverage_empty_returns_zero() {
        let (engine, _dir) = test_engine_with_store();
        let report = engine.coverage("nonexistent/").unwrap();
        assert!(report.covered.is_empty());
        assert_eq!(report.total_files, 0);
    }

    // ── coverage display ─────────────────────────────────────────────

    #[test]
    fn coverage_display_contains_bar_and_counts() {
        let report = CoverageReport {
            covered: vec![
                FileCoverage {
                    path: "src/auth/".to_string(),
                    atom_count: 12,
                    latest_atom: crate::time::now(),
                },
                FileCoverage {
                    path: "src/api/".to_string(),
                    atom_count: 2,
                    latest_atom: crate::time::now(),
                },
            ],
            uncovered: vec!["src/utils/".to_string()],
            total_files: 3,
        };

        let output = format!("{report}");
        // Should contain bar characters and counts
        assert!(output.contains("█"), "should contain filled bar chars");
        assert!(output.contains("░"), "should contain empty bar chars");
        assert!(output.contains("12 atoms"), "should show 12 atoms");
        assert!(output.contains("2 atoms"), "should show 2 atoms");
        assert!(
            output.contains("0 atoms"),
            "should show 0 atoms for uncovered"
        );
        assert!(output.contains("no lory"), "uncovered should say 'no lory'");
    }

    #[test]
    fn coverage_display_well_documented_label() {
        let report = CoverageReport {
            covered: vec![FileCoverage {
                path: "src/auth/".to_string(),
                atom_count: 10,
                latest_atom: crate::time::now(),
            }],
            uncovered: vec![],
            total_files: 1,
        };
        let output = format!("{report}");
        assert!(
            output.contains("well documented"),
            "should label well-documented files: {output}"
        );
    }

    #[test]
    fn coverage_display_sparse_label() {
        let report = CoverageReport {
            covered: vec![
                FileCoverage {
                    path: "src/auth/".to_string(),
                    atom_count: 12,
                    latest_atom: crate::time::now(),
                },
                FileCoverage {
                    path: "src/api/".to_string(),
                    atom_count: 2,
                    latest_atom: crate::time::now(),
                },
            ],
            uncovered: vec![],
            total_files: 2,
        };
        let output = format!("{report}");
        assert!(
            output.contains("sparse"),
            "low-count files should be labeled sparse: {output}"
        );
    }

    // ── coverage_multi() ──────────────────────────────────────────────

    #[test]
    fn coverage_multi_merges_and_deduplicates() {
        let (mut engine, _dir) = test_engine_with_store();
        engine
            .store
            .insert_atom(&make_atom(
                "aaa1111aaa1111",
                &["src/auth/mod.rs", "src/auth/login.rs"],
                5,
            ))
            .unwrap();
        engine
            .store
            .insert_atom(&make_atom("bbb2222bbb2222", &["src/db/pool.rs"], 10))
            .unwrap();

        // Query two paths that partially overlap with indexed files
        let report = engine.coverage_multi(&["src/auth/", "src/db/"]).unwrap();
        // Should have 3 unique covered files
        assert_eq!(report.covered.len(), 3);
        assert_eq!(report.total_files, 3);
    }

    #[test]
    fn coverage_multi_reports_covered_count() {
        let (mut engine, _dir) = test_engine_with_store();
        engine
            .store
            .insert_atom(&make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5))
            .unwrap();

        let report = engine.coverage_multi(&["src/auth/"]).unwrap();
        assert_eq!(report.covered.len(), 1);
        assert_eq!(report.total_files, 1);
    }

    #[test]
    fn coverage_multi_empty_returns_zero() {
        let (engine, _dir) = test_engine_with_store();
        let report = engine.coverage_multi(&["nonexistent/"]).unwrap();
        assert!(report.covered.is_empty());
        assert_eq!(report.total_files, 0);
    }

    #[test]
    fn coverage_multi_deduplicates_across_overlapping_paths() {
        let (mut engine, _dir) = test_engine_with_store();
        engine
            .store
            .insert_atom(&make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5))
            .unwrap();

        // Query the same path twice — should still only get 1 file
        let report = engine.coverage_multi(&["src/auth/", "src/auth/"]).unwrap();
        assert_eq!(report.covered.len(), 1);
        assert_eq!(report.total_files, 1);
    }

    // ── dedup_child_records ─────────────────────────────────────────────

    #[test]
    fn context_deduplicates_identical_constraints_across_atoms() {
        let (mut engine, _dir) = test_engine_with_store();

        // Two atoms touching the same path, with the same constraint text.
        let mut a1 = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        a1.constraints = vec!["Must not break API".to_string()];

        let mut a2 = make_atom("bbb2222bbb2222", &["src/auth/mod.rs"], 5);
        a2.constraints = vec![
            "Must not break API".to_string(),
            "Keep latency low".to_string(),
        ];

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        assert_eq!(result.total_matched, 2, "both atoms should match");

        // Collect all constraint texts across all returned atoms.
        let all_constraints: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.constraints.iter().map(String::as_str))
            .collect();

        // "Must not break API" should appear only once (from the higher-scored atom).
        let dup_count = all_constraints
            .iter()
            .filter(|&&c| c == "Must not break API")
            .count();
        assert_eq!(
            dup_count, 1,
            "duplicate constraint should be removed from lower-scored atom"
        );
        // "Keep latency low" should still be present.
        assert!(
            all_constraints.contains(&"Keep latency low"),
            "unique constraint should be preserved"
        );
    }

    #[test]
    fn context_deduplicates_identical_rejections_across_atoms() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut a1 = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        a1.rejected = vec![Rejection {
            alternative: "Use token extension".to_string(),
            reason: "security policy".to_string(),
        }];

        let mut a2 = make_atom("bbb2222bbb2222", &["src/auth/mod.rs"], 5);
        a2.rejected = vec![Rejection {
            alternative: "Use token extension".to_string(),
            reason: "security policy".to_string(),
        }];

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        let all_rejections: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.rejected.iter().map(|r| r.alternative.as_str()))
            .collect();

        let dup_count = all_rejections
            .iter()
            .filter(|&&r| r == "Use token extension")
            .count();
        assert_eq!(
            dup_count, 1,
            "duplicate rejection should be removed from lower-scored atom"
        );
    }

    #[test]
    fn context_deduplicates_identical_directives_across_atoms() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut a1 = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        a1.directives = vec!["Verify upstream before narrowing".to_string()];

        let mut a2 = make_atom("bbb2222bbb2222", &["src/auth/mod.rs"], 5);
        a2.directives = vec!["Verify upstream before narrowing".to_string()];

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        let all_directives: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.directives.iter().map(String::as_str))
            .collect();

        let dup_count = all_directives
            .iter()
            .filter(|&&d| d == "Verify upstream before narrowing")
            .count();
        assert_eq!(
            dup_count, 1,
            "duplicate directive should be removed from lower-scored atom"
        );
    }

    #[test]
    fn context_deduplicates_identical_tested_within_same_atom() {
        // Regression for lory-byp8: when a commit carries both trailer-block
        // trailers and a backfilled git note with identical Tested/Not-tested
        // entries, parse_trailers appends each list twice. dedup_child_records
        // must collapse them the same way it collapses duplicate directives,
        // or `lory context` surfaces every entry twice.
        let (mut engine, _dir) = test_engine_with_store();

        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        atom.tested = vec![
            "cargo test --workspace passes".to_string(),
            "cargo test --workspace passes".to_string(),
        ];
        atom.not_tested = vec![
            "live network conditions".to_string(),
            "live network conditions".to_string(),
        ];

        engine.store.insert_atom(&atom).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        let got = &result.atoms[0].atom;
        assert_eq!(
            got.tested.len(),
            1,
            "duplicate tested entries should be collapsed: {:?}",
            got.tested
        );
        assert_eq!(
            got.not_tested.len(),
            1,
            "duplicate not_tested entries should be collapsed: {:?}",
            got.not_tested
        );
    }

    #[test]
    fn context_deduplicates_identical_tested_across_atoms() {
        // Parallel to the constraints/rejected/directives tests — ensure
        // cross-atom dedup covers tested and not_tested (lory-byp8).
        let (mut engine, _dir) = test_engine_with_store();

        let mut a1 = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        a1.tested = vec!["integration suite green".to_string()];
        a1.not_tested = vec!["chaos-test scenarios".to_string()];

        let mut a2 = make_atom("bbb2222bbb2222", &["src/auth/mod.rs"], 5);
        a2.tested = vec!["integration suite green".to_string()];
        a2.not_tested = vec!["chaos-test scenarios".to_string()];

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        let all_tested: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.tested.iter().map(String::as_str))
            .collect();
        let all_not_tested: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.not_tested.iter().map(String::as_str))
            .collect();

        assert_eq!(
            all_tested
                .iter()
                .filter(|&&t| t == "integration suite green")
                .count(),
            1,
            "duplicate tested entry should be removed from lower-scored atom"
        );
        assert_eq!(
            all_not_tested
                .iter()
                .filter(|&&t| t == "chaos-test scenarios")
                .count(),
            1,
            "duplicate not_tested entry should be removed from lower-scored atom"
        );
    }

    #[test]
    fn dedup_is_case_insensitive() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut a1 = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        a1.constraints = vec!["Must Not Break API".to_string()];

        let mut a2 = make_atom("bbb2222bbb2222", &["src/auth/mod.rs"], 5);
        a2.constraints = vec!["must not break api".to_string()];

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        let all_constraints: Vec<&str> = result
            .atoms
            .iter()
            .flat_map(|sa| sa.atom.constraints.iter().map(String::as_str))
            .collect();

        assert_eq!(
            all_constraints.len(),
            1,
            "case-insensitive duplicates should be deduped: {all_constraints:?}"
        );
    }

    // ── constraints_batch() ─────────────────────────────────────────

    #[test]
    fn constraints_batch_returns_results_for_multiple_paths() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut atom_auth = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom_auth.constraints = vec!["Auth constraint".to_string()];
        engine.store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = make_atom("bbb2222bbb2222", &["src/db/pool.rs"], 5);
        atom_db.constraints = vec!["DB constraint".to_string()];
        engine.store.insert_atom(&atom_db).unwrap();

        let results = engine
            .constraints_batch(&["src/auth/", "src/db/"], false, None)
            .unwrap();
        assert_eq!(results.len(), 2);

        let contents: Vec<&str> = results.iter().map(|r| r.record.content.as_str()).collect();
        assert!(contents.contains(&"Auth constraint"));
        assert!(contents.contains(&"DB constraint"));
    }

    #[test]
    fn constraints_batch_filters_stale_when_not_included() {
        let (mut engine, _dir) = test_engine_with_store();

        // Stale atom (200 days ago, > default 180 threshold)
        let mut stale = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 200);
        stale.constraints = vec!["Stale constraint".to_string()];
        engine.store.insert_atom(&stale).unwrap();

        // Fresh atom
        let mut fresh = make_atom("bbb2222bbb2222", &["src/db/pool.rs"], 5);
        fresh.constraints = vec!["Fresh constraint".to_string()];
        engine.store.insert_atom(&fresh).unwrap();

        let results = engine
            .constraints_batch(&["src/auth/", "src/db/"], false, None)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].record.content, "Fresh constraint");
    }

    #[test]
    fn constraints_batch_includes_stale_when_requested() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut stale = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 200);
        stale.constraints = vec!["Stale constraint".to_string()];
        engine.store.insert_atom(&stale).unwrap();

        let results = engine
            .constraints_batch(&["src/auth/"], true, None)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].is_stale);
    }

    // ── rejected_batch() ────────────────────────────────────────────

    #[test]
    fn rejected_batch_returns_results_for_multiple_paths() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut atom_auth = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom_auth.rejected = vec![Rejection {
            alternative: "Token extension".to_string(),
            reason: "security risk".to_string(),
        }];
        engine.store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = make_atom("bbb2222bbb2222", &["src/db/pool.rs"], 5);
        atom_db.rejected = vec![Rejection {
            alternative: "Connection pooling".to_string(),
            reason: "performance overhead".to_string(),
        }];
        engine.store.insert_atom(&atom_db).unwrap();

        let results = engine
            .rejected_batch(&["src/auth/", "src/db/"], None, None)
            .unwrap();
        assert_eq!(results.len(), 2);

        let alternatives: Vec<&str> = results
            .iter()
            .map(|r| r.record.alternative.as_str())
            .collect();
        assert!(alternatives.contains(&"Token extension"));
        assert!(alternatives.contains(&"Connection pooling"));
    }

    #[test]
    fn rejected_batch_filters_by_keyword() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom.rejected = vec![
            Rejection {
                alternative: "Token extension".to_string(),
                reason: "security risk".to_string(),
            },
            Rejection {
                alternative: "Background refresh".to_string(),
                reason: "race condition".to_string(),
            },
        ];
        engine.store.insert_atom(&atom).unwrap();

        let results = engine
            .rejected_batch(&["src/auth/"], Some("token"), None)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].record.alternative.contains("Token"));
    }

    // ── directives_batch() ──────────────────────────────────────────

    #[test]
    fn directives_batch_returns_results_for_multiple_paths() {
        let (mut engine, _dir) = test_engine_with_store();

        let mut atom_auth = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 5);
        atom_auth.directives = vec!["Auth directive".to_string()];
        engine.store.insert_atom(&atom_auth).unwrap();

        let mut atom_db = make_atom("bbb2222bbb2222", &["src/db/pool.rs"], 5);
        atom_db.directives = vec!["DB directive".to_string()];
        engine.store.insert_atom(&atom_db).unwrap();

        let results = engine
            .directives_batch(&["src/auth/", "src/db/"], None)
            .unwrap();
        assert_eq!(results.len(), 2);

        let contents: Vec<&str> = results.iter().map(|r| r.record.content.as_str()).collect();
        assert!(contents.contains(&"Auth directive"));
        assert!(contents.contains(&"DB directive"));
    }

    #[test]
    fn directives_batch_empty_paths_returns_empty() {
        let (engine, _dir) = test_engine_with_store();
        let results = engine.directives_batch(&[], None).unwrap();
        assert!(results.is_empty());
    }

    // ── supersession (short-hash prefix matching) ───────────────────

    #[test]
    fn supersession_penalty_applies_with_short_hash_prefix() {
        let (mut engine, _dir) = test_engine_with_store();

        let full_hash = "aaa1111bbb2222ccc3333ddd4444eee5555fff666";
        let short_hash = &full_hash[..7]; // "aaa1111"

        // Atom A: the older commit that will be superseded.
        let atom_a = TestAtomBuilder::new()
            .commit_hash(full_hash)
            .author("Alice", "alice@example.com")
            .files(&["src/auth/mod.rs"])
            .days_ago(5)
            .intent("Original approach")
            .build();

        // Atom B: the newer commit that supersedes A via a short hash.
        let atom_b = TestAtomBuilder::new()
            .commit_hash("bbb9999bbb9999bbb9999bbb9999bbb9999bbb99")
            .author("Alice", "alice@example.com")
            .files(&["src/auth/mod.rs"])
            .days_ago(1)
            .intent("Better approach that supersedes original")
            .related(short_hash, RelationshipKind::Supersedes)
            .build();

        engine.store.insert_atom(&atom_a).unwrap();
        engine.store.insert_atom(&atom_b).unwrap();

        let result = engine.context("src/auth/", &QueryOpts::default()).unwrap();
        assert_eq!(result.total_matched, 2);

        let scored_a = result
            .atoms
            .iter()
            .find(|sa| sa.atom.commit_hash == full_hash)
            .expect("atom A should be in results");
        let scored_b = result
            .atoms
            .iter()
            .find(|sa| sa.atom.commit_hash.starts_with("bbb9999"))
            .expect("atom B should be in results");

        // Atom A should have been penalised (lower score than B) because
        // the short-hash prefix in B's Supersedes trailer matches A's full hash.
        assert!(
            scored_a.score < scored_b.score,
            "superseded atom A ({}) should have a lower score than atom B ({})",
            scored_a.score,
            scored_b.score,
        );
    }

    #[test]
    fn supersession_ignores_short_hash_prefix() {
        // A short supersession hash like "abc" should NOT match an unrelated atom
        // whose hash happens to start with "abc"
        let (mut engine, _dir) = test_engine_with_store();

        // Atom 1: has a "supersedes" relationship pointing to short hash "abc"
        let mut a1 = make_atom("aaa1111aaa1111", &["src/mod.rs"], 1);
        a1.related = vec![crate::atom::Relationship {
            commit_hash: "abc".to_string(),
            kind: crate::atom::RelationshipKind::Supersedes,
        }];

        // Atom 2: hash starts with "abc" but is unrelated
        let a2 = make_atom("abcdef1234567890", &["src/mod.rs"], 5);

        engine.store.insert_atom(&a1).unwrap();
        engine.store.insert_atom(&a2).unwrap();

        let result = engine.context("src/", &QueryOpts::default()).unwrap();

        // Atom 2 should NOT be penalized since "abc" is too short (< 7 chars)
        let a2_score = result
            .atoms
            .iter()
            .find(|sa| sa.atom.commit_hash.starts_with("abcdef"))
            .map(|sa| sa.score);
        assert!(a2_score.is_some(), "atom 2 should be in results");
        // The score should be unpenalized (supersession penalty would make it much lower)
        assert!(
            a2_score.unwrap() > 0.1,
            "atom 2 should not be penalized by short prefix match"
        );
    }

    // ── from_repo() ──────────────────────────────────────────────────

    #[test]
    fn from_repo_fails_on_non_git_path() {
        let dir = tempfile::tempdir().unwrap();
        let result = QueryEngine::from_repo(dir.path(), false);
        assert!(result.is_err(), "from_repo on plain directory should error");
    }

    #[test]
    fn from_repo_in_memory_with_no_lory_dir_uses_defaults() {
        let test_repo = crate::test_fixtures::TestRepo::new();
        test_repo.commit("Initial", &[("README.md", "hi")]);

        let (engine, root) = QueryEngine::from_repo(test_repo.path(), true)
            .expect("in-memory bootstrap should succeed without .lory");
        assert_eq!(root, test_repo.path());
        // Default config should be used when .lory is absent.
        let defaults = LoryConfig::default();
        assert_eq!(
            engine.config().query.default_max_tokens,
            defaults.query.default_max_tokens
        );
    }

    #[test]
    fn from_repo_syncs_only_when_auto_sync_is_on() {
        let test_repo = crate::test_fixtures::TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let config_path = test_repo.path().join(".lory").join("config.toml");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(&config_path, "[index]\nauto_sync = false\n").unwrap();
        let atom_count = || {
            let (engine, _) = QueryEngine::from_repo(test_repo.path(), false).unwrap();
            engine.store().atom_count().unwrap()
        };

        // Off: built on first use, then left alone (lory-1o7v).
        assert_eq!(atom_count(), 1);
        test_repo.commit("Second\n\nConstraint: c2", &[("src/b.rs", "b")]);
        assert_eq!(atom_count(), 1);

        // On, the default: the next query catches up.
        std::fs::remove_file(&config_path).unwrap();
        assert_eq!(atom_count(), 2);
    }

    #[test]
    fn from_repo_waits_for_lory_init_when_auto_init_is_off() {
        let test_repo = crate::test_fixtures::TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let lory_dir = test_repo.path().join(".lory");
        std::fs::create_dir_all(&lory_dir).unwrap();
        std::fs::write(lory_dir.join("config.toml"), "[index]\nauto_init = false\n").unwrap();
        let open = || QueryEngine::from_repo(test_repo.path(), false).map(|(e, _)| e);
        let refused = |result: Result<QueryEngine, LoryError>| {
            matches!(result, Err(LoryError::Index(IndexError::NotBuilt)))
        };

        // No index: refused, and nothing is created (lory-0bs3).
        assert!(refused(open()));
        assert!(!IndexStore::db_path(&lory_dir).exists());

        // --no-index builds its throwaway index as always.
        let (in_memory, _) = QueryEngine::from_repo(test_repo.path(), true).unwrap();
        assert_eq!(in_memory.store().atom_count().unwrap(), 1);

        // An index that `lory init` never finished is refused too.
        let store = IndexStore::open_or_create(&lory_dir).unwrap();
        let mut sync = IndexSync::new(GitParser::open(test_repo.path()).unwrap(), store);
        assert!(refused(open()));

        // After the scan `lory init` runs, queries work and keep the index
        // current, since auto_sync is still on.
        sync.full_scan().unwrap();
        drop(sync);
        assert_eq!(open().unwrap().store().atom_count().unwrap(), 1);
        test_repo.commit("Second\n\nConstraint: c2", &[("src/b.rs", "b")]);
        assert_eq!(open().unwrap().store().atom_count().unwrap(), 2);
    }

    #[test]
    fn sync_catches_a_long_lived_engine_up_with_commits_and_notes() {
        // The MCP server keeps one engine for a whole session (lory-2m0u).
        let test_repo = crate::test_fixtures::TestRepo::new();
        let first = test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let (mut engine, _) = QueryEngine::from_repo(test_repo.path(), false).unwrap();

        test_repo.commit("Second\n\nConstraint: c2", &[("src/b.rs", "b")]);
        test_repo.add_note(&first, "Constraint: From a note");
        let constraints = |engine: &QueryEngine| {
            let mut texts: Vec<String> = engine
                .constraints("src/", false, None)
                .unwrap()
                .into_iter()
                .map(|c| c.record.content)
                .collect();
            texts.sort();
            texts
        };
        assert_eq!(constraints(&engine), ["c1"], "nothing synced yet");

        engine
            .sync(GitParser::open(test_repo.path()).unwrap())
            .unwrap();
        assert_eq!(constraints(&engine), ["From a note", "c1", "c2"]);
    }

    #[test]
    fn sync_leaves_the_index_alone_when_auto_sync_is_off() {
        let test_repo = crate::test_fixtures::TestRepo::new();
        test_repo.commit("First\n\nConstraint: c1", &[("src/a.rs", "a")]);
        let (mut engine, _) = QueryEngine::from_repo(test_repo.path(), false).unwrap();
        engine.config.index.auto_sync = false;

        test_repo.commit("Second\n\nConstraint: c2", &[("src/b.rs", "b")]);
        engine
            .sync(GitParser::open(test_repo.path()).unwrap())
            .unwrap();
        assert_eq!(engine.store().atom_count().unwrap(), 1);
    }

    // ── context() — since filter boundary ───────────────────────────

    #[test]
    fn context_since_includes_atom_at_exact_boundary() {
        let (mut engine, _dir) = test_engine_with_store();
        // Fix a precise timestamp and query using exactly that value.
        let boundary = crate::time::days_before(crate::time::now(), 7);
        let atom = TestAtomBuilder::new()
            .commit_hash("aaa1111aaa1111")
            .author("Alice", "alice@example.com")
            .files(&["src/auth/mod.rs"])
            .timestamp(boundary)
            .intent("Boundary atom")
            .build();
        engine.store.insert_atom(&atom).unwrap();

        let opts = QueryOpts {
            since: Some(boundary),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        assert_eq!(
            result.total_matched, 1,
            "atom at exact since boundary should be included (>= semantics)"
        );
    }

    #[test]
    fn context_since_excludes_atom_one_second_before_boundary() {
        let (mut engine, _dir) = test_engine_with_store();
        let boundary = crate::time::days_before(crate::time::now(), 7);
        let just_before = boundary - crate::time::SignedDuration::from_secs(1);
        let atom = TestAtomBuilder::new()
            .commit_hash("aaa1111aaa1111")
            .author("Alice", "alice@example.com")
            .files(&["src/auth/mod.rs"])
            .timestamp(just_before)
            .intent("Just-before atom")
            .build();
        engine.store.insert_atom(&atom).unwrap();

        let opts = QueryOpts {
            since: Some(boundary),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        assert_eq!(result.total_matched, 0);
    }

    // ── supersession — circular and transitive edge cases ──────────

    #[test]
    fn circular_supersession_does_not_panic_or_loop() {
        // A supersedes B and B supersedes A — both atoms should still be
        // returned, and the penalty logic (single-hop) should terminate.
        let (mut engine, _dir) = test_engine_with_store();

        let hash_a = "aaa1111aaa1111aaa1111aaa1111aaa1111aaa1";
        let hash_b = "bbb2222bbb2222bbb2222bbb2222bbb2222bbb2";

        let atom_a = TestAtomBuilder::new()
            .commit_hash(hash_a)
            .author("Alice", "alice@example.com")
            .files(&["src/mod.rs"])
            .days_ago(3)
            .intent("A supersedes B")
            .related(hash_b, RelationshipKind::Supersedes)
            .build();
        let atom_b = TestAtomBuilder::new()
            .commit_hash(hash_b)
            .author("Alice", "alice@example.com")
            .files(&["src/mod.rs"])
            .days_ago(2)
            .intent("B supersedes A")
            .related(hash_a, RelationshipKind::Supersedes)
            .build();
        engine.store.insert_atom(&atom_a).unwrap();
        engine.store.insert_atom(&atom_b).unwrap();

        let result = engine.context("src/", &QueryOpts::default()).unwrap();
        assert_eq!(result.total_matched, 2);
        // Both atoms remain in results; the query must not hang or drop them.
        let hashes: Vec<&str> = result
            .atoms
            .iter()
            .map(|sa| sa.atom.commit_hash.as_str())
            .collect();
        assert!(hashes.contains(&hash_a));
        assert!(hashes.contains(&hash_b));
    }

    // ── Budget trimming — mixed atom sizes ─────────────────────────

    #[test]
    fn context_budget_prefers_smaller_atoms_when_mixed() {
        // Insert one very large atom (huge body/constraints) and several
        // small atoms for the same path. With a tight budget, the small
        // atoms should fit where the large one is dropped or trimmed.
        let (mut engine, _dir) = test_engine_with_store();

        // Large atom: many long constraints.
        let long_constraint = "x".repeat(2000);
        let mut large = make_atom("aaa0000aaa0000", &["src/auth/mod.rs"], 1);
        large.constraints = vec![long_constraint.clone(); 5];
        large.intent = long_constraint;
        engine.store.insert_atom(&large).unwrap();

        // Small atoms — short intents, no extras.
        for i in 0..5 {
            let hash = format!("bbb{i:08}bbb");
            let small = make_atom(&hash, &["src/auth/mod.rs"], 2 + i);
            engine.store.insert_atom(&small).unwrap();
        }

        let opts = QueryOpts {
            max_tokens: Some(80),
            ..Default::default()
        };
        let result = engine.context("src/auth/", &opts).unwrap();
        assert_eq!(result.total_matched, 6);
        // Budget should exclude at least one atom (the large one dominates tokens).
        assert!(
            result.omitted_count + result.atoms.iter().filter(|sa| sa.compacted).count() > 0,
            "tight budget with a huge atom should drop or compact something"
        );
        assert_eq!(
            result.atoms.len() + result.omitted_count,
            result.total_matched
        );
    }

    // ── coverage_multi — dedup edge cases ──────────────────────────

    #[test]
    fn coverage_multi_empty_paths_returns_empty_report() {
        let (engine, _dir) = test_engine_with_store();
        let report = engine.coverage_multi(&[]).unwrap();
        assert_eq!(report.total_files, 0);
        assert!(report.covered.is_empty());
    }

    #[test]
    fn coverage_multi_dedups_files_shared_across_paths() {
        let (mut engine, _dir) = test_engine_with_store();
        // Same file appears under both "src/" and "src/auth/" queries.
        let atom = make_atom("aaa1111aaa1111", &["src/auth/mod.rs"], 1);
        engine.store.insert_atom(&atom).unwrap();

        let report = engine.coverage_multi(&["src/", "src/auth/"]).unwrap();
        // The file should only appear once after dedup.
        let count = report
            .covered
            .iter()
            .filter(|fc| fc.path == "src/auth/mod.rs")
            .count();
        assert_eq!(count, 1, "shared file should be deduped");
    }
}
