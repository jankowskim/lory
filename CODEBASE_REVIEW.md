# Lory Codebase Review -- Comprehensive Audit

**Date**: 2026-04-10
**Scope**: Full codebase (lory-core, lory-cli, lory-mcp, CI/CD, docs, config)
**Methodology**: 6 parallel review tracks covering security, error handling, core logic, CLI/MCP, tests, and build/docs

---

## Executive Summary

The Lory codebase demonstrates strong fundamentals: parameterized SQL throughout, no unsafe code, no `.unwrap()` in library code, good output sanitization, and solid test infrastructure (~610 tests). However, the audit identified **4 high-severity**, **16 medium-severity**, and **50+ low-severity** issues across all dimensions. The most critical findings are: broken CI/CD workflows (non-existent GitHub Action versions), a logic bug in supersession detection, version mismatch between Cargo.toml and CHANGELOG, and missing test coverage for the preflight module.

### Findings by Severity

| Severity | Count | Breakdown |
|----------|-------|-----------|
| High | 4 | 1 logic bug, 3 CI/release blockers |
| Medium | 16 | 5 logic/design, 4 CI/docs, 4 feature gaps, 3 test coverage |
| Low | 50+ | Input validation, error handling, ergonomics, docs |

---

## HIGH SEVERITY

### H1: Supersession Detection Broken for Short Hash References

- **File**: `crates/lory-core/src/query/engine.rs:162-181`
- **Category**: Logic Bug
- **Description**: The supersession penalty uses exact `HashSet::contains()` to match `Supersedes:` trailer values against full 40-character commit hashes. In practice, users write `Supersedes: abc1234` (short hash), which will never match the full hash stored in `atom.commit_hash`. This means the entire supersession feature -- designed to deprioritize outdated decisions -- is silently broken for the common case.
- **Impact**: Superseded decisions are never deprioritized in query results, meaning stale/overridden decisions pollute context output.
- **Proposed fix**:
  ```rust
  for sa in &mut scored {
      let is_superseded = superseded.iter().any(|sup_hash| {
          sa.atom.commit_hash.starts_with(sup_hash)
              || sup_hash.starts_with(&sa.atom.commit_hash)
      });
      sa.score = super::scoring::apply_supersession_penalty(sa.score, is_superseded);
  }
  ```
- **Dependencies**: Should add a test case to `query/engine.rs` tests with a short-hash `Supersedes:` trailer (see T4).

### H2: `actions/checkout@v5` Does Not Exist -- All CI Blocked

- **Files**: All workflows in `.github/workflows/` -- `ci.yml` (lines 17, 25, 35, 45, 52), `release.yml` (lines 71, 129), `performance.yml` (line 23)
- **Category**: CI/CD
- **Description**: All workflows reference `actions/checkout@v5`, which does not exist. The latest stable version is `v4`. Every CI run will fail with "Unable to resolve action."
- **Impact**: No CI checks run. PRs cannot be validated.
- **Proposed fix**: Change all instances to `actions/checkout@v4`.
- **Dependencies**: None.

### H3: `actions/upload-artifact@v6` and `actions/download-artifact@v7` Don't Exist

- **File**: `.github/workflows/release.yml` (lines 114, 132)
- **Category**: CI/CD
- **Description**: The release workflow uses `actions/upload-artifact@v6` (latest is v4) and `actions/download-artifact@v7` (latest is v4). Both will fail.
- **Impact**: Release builds complete but artifacts cannot be uploaded/downloaded, so no GitHub Release is created.
- **Proposed fix**: Change both to `@v4`.
- **Dependencies**: None. Can be fixed alongside H2.

### H4: Cargo.toml Version (0.1.0) vs CHANGELOG Release (v0.0.1) Mismatch

- **File**: `Cargo.toml` (line 10), `CHANGELOG.md` (line 9)
- **Category**: Release Process
- **Description**: Workspace version is `"0.1.0"` but the only released version in CHANGELOG is `v0.0.1`. The source-of-truth version and the tagged release are inconsistent.
- **Impact**: Confusion about which version is current. If publishing to crates.io, the published version wouldn't match the CHANGELOG.
- **Proposed fix**: Either downgrade `Cargo.toml` to `"0.0.1"` to match the last release, or add a `[v0.1.0]` section to CHANGELOG.md.
- **Dependencies**: Affects release workflow tagging.

---

## MEDIUM SEVERITY

### M1: `PreflightReport::passed()` Returns True When All Checks Error

- **File**: `crates/lory-core/src/preflight.rs:38-40`
- **Category**: Logic Bug
- **Description**: `passed()` only checks `self.total_issues == 0`. If every check returns `CheckStatus::Err(...)`, `total_issues` stays at 0 and `passed()` returns `true`. A completely broken preflight (e.g., corrupt repo) reports "passed."
- **Proposed fix**:
  ```rust
  pub fn passed(&self) -> bool {
      self.total_issues == 0
          && !self.checks.iter().any(|c| matches!(c.status, CheckStatus::Err(_)))
  }
  ```
- **Dependencies**: Requires test (see T1).

### M2: Preflight Uses `StaleConfig::default()` Instead of User Config

- **File**: `crates/lory-core/src/preflight.rs:87`
- **Category**: Configuration Ignored
- **Description**: The preflight stale check calls `StaleConfig::default()` instead of using the user's configured thresholds from `.lory/config.toml`. Custom `staleness_threshold_days` and `drift_threshold` values are silently ignored during preflight.
- **Proposed fix**:
  ```rust
  let config = &engine.config().stale;
  let findings = crate::stale::detector::detect_stale(parser, &atoms, config);
  ```
- **Dependencies**: None.

### M3: Contradiction Detection Threshold Too High (8 Keywords)

- **File**: `crates/lory-core/src/stale/detector.rs:202`
- **Category**: Functional Limitation
- **Description**: The contradiction detector requires 8+ keywords after filtering (words < 4 chars, stop words removed). Most real-world rejection descriptions are 3-8 words (e.g., "Use Redis caching layer" = 3 keywords after filtering), so contradiction detection is effectively disabled for the majority of rejections.
- **Proposed fix**: Lower the threshold to 3-4 keywords, or use a different matching strategy (e.g., tf-idf, Jaccard similarity with a lower threshold).
- **Dependencies**: Should add a test with a short rejection text.

### M4: `is_gitignore_covered` Pattern Mismatch with `covers_lory_index_db`

- **File**: `crates/lory-core/src/init.rs:230-243`
- **Category**: Logic Inconsistency
- **Description**: `covers_lory_index_db()` recognizes 6 patterns (including `*.db` and `.lory/**`), but `is_gitignore_covered()` only recognizes 4. If `.gitignore` has `*.db`, `is_gitignore_covered` won't detect coverage, leading to redundant `.lory/index.db` entries.
- **Proposed fix**:
  ```rust
  pub fn is_gitignore_covered(existing_content: &str, entry: &str) -> bool {
      existing_content.lines().any(|line| {
          let trimmed = line.trim();
          trimmed == entry || covers_lory_index_db(trimmed)
      })
  }
  ```
- **Dependencies**: None.

### M5: `drop_and_rebuild` Doesn't Recreate Migration-Added Indices

- **File**: `crates/lory-core/src/index/store.rs:711-727`
- **Category**: Data Integrity
- **Description**: After dropping all tables and recreating via `SCHEMA_SQL`, migration-added indices (`idx_constraints_content_hash`, etc.) are not recreated. They only exist in the `migrate_content_hash` function, not in `SCHEMA_SQL`. Post-rebuild queries work but may be slower.
- **Proposed fix**: Add the migration-created indices to `SCHEMA_SQL`, or call migration functions after rebuild.
- **Dependencies**: None.

### M6: No `--no-color` / `NO_COLOR` Support in CLI

- **File**: `crates/lory-cli/src/main.rs`, all format files
- **Category**: CLI UX
- **Description**: The CLI outputs unicode decorators unconditionally. No `--no-color` flag, no `NO_COLOR` environment variable support, no TTY detection. Piping output (e.g., `lory context src/ | grep Constraint`) includes visual noise.
- **Proposed fix**: Add a global `--no-color` flag and respect `NO_COLOR` env var per https://no-color.org/. Pass a "plain" flag to formatters.
- **Dependencies**: None.

### M7: Business Logic Leaked into CLI -- `coverage` Command

- **File**: `crates/lory-cli/src/commands/coverage.rs:47-55`
- **Category**: Architecture (violates AGENTS.md thin-adapter principle)
- **Description**: The CLI computes `coverage_pct` directly (`all_covered.len() as f64 / total_files * 100.0`) and constructs the `CoverageReport`, rather than delegating to lory-core. The MCP crate has a different code path for coverage.
- **Proposed fix**: Add `coverage_batch(&[&str])` to `QueryEngine` in lory-core. Have both CLI and MCP call it.
- **Dependencies**: Related to M8.

### M8: Business Logic Leaked into CLI -- `stale` Command

- **File**: `crates/lory-cli/src/commands/stale.rs:35-65`
- **Category**: Architecture (violates AGENTS.md thin-adapter principle)
- **Description**: Both CLI and MCP independently implement the "get atoms, filter by date, detect stale, filter by threshold" pipeline. This duplicated orchestration belongs in lory-core.
- **Proposed fix**: Create `run_stale_analysis()` in lory-core accepting config (paths, older_than_days, threshold). Both CLI and MCP become thin callers.
- **Dependencies**: Related to M7.

### M9: `export` and `preflight` Not Exposed in MCP

- **File**: `crates/lory-mcp/src/tools/mod.rs`
- **Category**: Feature Gap
- **Description**: The CLI exposes `export` and `preflight` but the MCP server does not. `preflight` is the combined pre-PR check that AI agents should run. `export` is useful for inter-tool data sharing.
- **Proposed fix**: Add `lory_export` and `lory_preflight` tools to the MCP server.
- **Dependencies**: None.

### M10: Inconsistent `--since` Support Across Commands

- **Files**: CLI `context.rs`, `export.rs` have `--since`; `constraints.rs`, `rejected.rs`, `directives.rs` do not
- **Category**: Feature Gap
- **Description**: Date filtering is available on `context` and `export` but not on `constraints`, `rejected`, or `directives`. Users wanting "constraints added in the last month" have no way to filter.
- **Proposed fix**: Add `--since` to `constraints`, `rejected`, and `directives` commands.
- **Dependencies**: Requires lory-core changes for date-filtering support.

### M11: Release Workflow Has No Quality Gates

- **File**: `.github/workflows/release.yml`
- **Category**: CI/CD
- **Description**: The release workflow triggers on tag push and immediately builds binaries without running tests, clippy, or fmt. Broken binaries could be published.
- **Proposed fix**: Add `needs:` dependency on CI workflow, or duplicate quality checks in release workflow.
- **Dependencies**: None.

### M12: CI Does Not Test Against Declared MSRV (1.85)

- **File**: `.github/workflows/ci.yml`
- **Category**: CI/CD
- **Description**: All CI jobs use `dtolnay/rust-toolchain@stable`. The MSRV 1.85 declared in Cargo.toml is never tested against. MSRV regressions ship undetected.
- **Proposed fix**: Add a CI job using `dtolnay/rust-toolchain@1.85` with `cargo check --workspace`.
- **Dependencies**: None.

### M13: `cross` Installed from Unpinned Git HEAD

- **File**: `.github/workflows/release.yml:81`
- **Category**: Reproducibility
- **Description**: `cargo install cross --git https://github.com/cross-rs/cross` uses whatever commit is on main. Non-reproducible builds.
- **Proposed fix**: Pin to a tag: `--tag v0.2.5` (or latest stable).
- **Dependencies**: None.

### M14: AGENTS.md Incorrectly Claims CLI Uses `anyhow`

- **File**: `AGENTS.md:29`
- **Category**: Documentation
- **Description**: States "Errors: `thiserror` in lory-core, `anyhow` in CLI." But `anyhow` is not a dependency of lory-cli and is not used anywhere in the crate.
- **Proposed fix**: Update to: "Errors: `thiserror` in lory-core. Binary crates propagate `LoryError` from core."
- **Dependencies**: None.

### M15: SECURITY.md References Non-Existent Email

- **File**: `SECURITY.md:11`
- **Category**: Documentation
- **Description**: Says "Contact the maintainer directly via the email listed in `Cargo.toml`", but no `authors` or email field exists in any Cargo.toml.
- **Proposed fix**: Add `authors` to `[workspace.package]` or remove email reference from SECURITY.md.
- **Dependencies**: None.

### M16: AGENT_GUIDE.md Has Stale CLAUDE.md Description

- **File**: `docs/AGENT_GUIDE.md:15`
- **Category**: Documentation
- **Description**: Says CLAUDE.md "points to AGENTS.md" but `lory init` now generates self-contained instructions (per CHANGELOG and README).
- **Proposed fix**: Update to match README: "generates a `CLAUDE.md` file with self-contained lory instructions."
- **Dependencies**: None.

---

## LOW SEVERITY

### Error Handling (L1-L7)

**L1**: Silent loss of git notes iteration errors
- File: `crates/lory-core/src/git/parser.rs:543-551, 715-723`
- `unwrap_or_default()` silently converts note-reading failures to empty sets. Add `tracing::warn!`.

**L2**: Silent loss of diff for backfill candidate
- File: `crates/lory-core/src/backfill/engine.rs:226`
- `unwrap_or_default()` produces empty diff when neither source is available. Log a warning.

**L3**: Silent error swallowing in preflight review fallback
- File: `crates/lory-core/src/preflight.rs:147-151`
- `auto_merge_base().ok()` and `diff_between().ok()` hide genuine errors. Add `tracing::debug!`.

**L4**: `IndexError::Io(String)` loses original `io::Error`
- File: `crates/lory-core/src/index/mod.rs:52-53`
- Stores only the message, discarding error kind. Use `IoWithContext { path, source }` variant.

**L5**: `LoryError::ReviewViolation(String)` is stringly-typed
- File: `crates/lory-core/src/lib.rs:77-78`
- Cannot programmatically distinguish violation/warning counts. Use structured variant.

**L6**: CLI `error: {e}` doesn't show error chain
- File: `crates/lory-cli/src/main.rs:68`
- Only prints top-level error. Print full chain via `std::error::Error::source()`.

**L7**: `date.rs` misleading error message for `and_hms_opt`
- File: `crates/lory-core/src/date.rs:81-84`
- Error string says "midnight is always valid" which is confusing if used as user-facing message.

### Input Validation (L8-L15)

**L8**: `stale --threshold` allows invalid values (negative, >1.0)
- File: `crates/lory-cli/src/commands/stale.rs:24`
- Add `value_parser = clap::value_parser!(f64).range(0.0..=1.0)`.

**L9**: `validate --count 0` silently succeeds
- File: `crates/lory-cli/src/commands/validate.rs:19`
- Add `value_parser = clap::value_parser!(usize).range(1..=1000)`.

**L10**: MCP `validate` count=0 also accepted
- File: `crates/lory-mcp/src/tools/author.rs:125`
- Return `McpError::invalid_params("count must be >= 1")`.

**L11**: MCP `lory_commit` doesn't validate empty intent
- File: `crates/lory-mcp/src/tools/author.rs:42`
- Check `intent_clean.trim().is_empty()` before building.

**L12**: MCP `lory_review` doesn't reject `base` + `staged` conflict
- File: `crates/lory-mcp/src/tools/mod.rs:181-188`
- CLI uses `conflicts_with` but MCP has no equivalent validation.

**L13**: `backfill --provider` is free-form string instead of enum
- File: `crates/lory-cli/src/commands/backfill.rs:32-33`
- Use `clap::ValueEnum` for compile-time validation and help text.

**L14**: `commit` subcommand should use clap `ArgGroup` for `--from-json` vs `--interactive`
- File: `crates/lory-cli/src/commands/commit.rs:57-63`
- Use `#[command(group(...))]` for better error messages.

**L15**: `normalize_query_paths` silently swallows `current_dir()` failure
- File: `crates/lory-cli/src/commands/mod.rs:75`
- Propagate the error instead of `unwrap_or_default()`.

### API Design & Ergonomics (L16-L22)

**L16**: `IndexStore` missing `Debug` derive
- File: `crates/lory-core/src/index/store.rs:196-198`
- Needs manual impl since `rusqlite::Connection` lacks Debug.

**L17**: `ScoredAtom` missing `Clone` derive
- File: `crates/lory-core/src/query/engine.rs:513-521`
- `LoryAtom` derives `Clone`, so `ScoredAtom` could trivially derive it.

**L18**: `PreflightReport` missing `Serialize` derive
- File: `crates/lory-core/src/preflight.rs:23-35`
- Prevents easy JSON serialization for MCP preflight tool.
- Dependencies: Related to M9 (exposing preflight via MCP).

**L19**: MCP `lory_context` only accepts single path (CLI accepts multiple)
- File: `crates/lory-mcp/src/tools/mod.rs:87-88`
- Feature parity gap with CLI.

**L20**: MCP `lory_review` doesn't expose `strict` mode
- File: `crates/lory-mcp/src/tools/mod.rs:181-188`
- CLI has `--strict` flag but MCP has no equivalent parameter.

**L21**: `--quiet` flag declared `global` but only affects `init`
- File: `crates/lory-cli/src/main.rs:23-26`
- Either remove `global = true` or thread through to all commands.

**L22**: Exit code 2 used for all non-review errors (no differentiation)
- File: `crates/lory-cli/src/main.rs:70-77`
- Scripts can't distinguish user errors from internal failures.

### Performance (L23-L26)

**L23**: `preflight.rs` clones all atoms for stale detection
- File: `crates/lory-core/src/preflight.rs:85`
- Could pass references instead of cloning the entire atom set.

**L24**: `text::extract_keywords` triple-allocates per word
- File: `crates/lory-core/src/text.rs:24-31`
- Three allocations (lowercase, trim, replace) per word. Consolidate into single pass.

**L25**: `output::apply_token_budget` measures bytes not chars
- File: `crates/lory-core/src/output.rs:100-113`
- `CHARS_PER_TOKEN` name says chars but `output.len()` returns bytes. Truncates sooner for non-ASCII.

**L26**: `store.rs` `n as i64` inconsistent with `i64_from_usize` helper
- File: `crates/lory-core/src/index/store.rs:500`
- Use the existing `i64_from_usize(n)` helper for consistency.

### Security (L27-L30)

**L27**: `load_strings_batch` takes table/column as string params
- File: `crates/lory-core/src/index/store.rs:993-1004`
- Currently safe (compile-time constants), but fragile. Consider enum for table names.

**L28**: MCP `lory_commit` allows arbitrary commit creation
- File: `crates/lory-mcp/src/tools/author.rs:28-113`
- By design, but consider adding `--read-only` flag to `lory-mcp`.

**L29**: Git error messages leak filesystem paths to MCP clients
- File: `crates/lory-core/src/git/mod.rs:31-32`
- `RepoNotFound` includes full path. Sanitize for MCP context.

**L30**: MCP `lory_commit` response echoes unsanitized intent
- File: `crates/lory-mcp/src/tools/author.rs:111-113`
- Success response uses raw `intent` instead of `sanitize_line(intent)`.

### Documentation (L31-L36)

**L31**: README `completions` command missing `elvish` and `powershell`
- File: `README.md:129`

**L32**: README `commit` command doesn't show `--interactive`
- File: `README.md:125`

**L33**: `AGENT_GUIDE.md` export format options incomplete (missing `compact`)
- File: `docs/AGENT_GUIDE.md:321`

**L34**: `CODE_OF_CONDUCT.md` is a stub
- File: `CODE_OF_CONDUCT.md`

**L35**: `CONTRIBUTING.md` has duplicated/broken step numbering
- File: `CONTRIBUTING.md:19-35`

**L36**: No `repository` field in crate-level Cargo.toml files
- File: `crates/*/Cargo.toml`
- Only relevant if publishing to crates.io.

### Build & Dependencies (L37-L41)

**L37**: Redundant `serde_json` in lory-cli dev-dependencies
- File: `crates/lory-cli/Cargo.toml:35`
- Already a regular dependency via workspace; dev-dependency is redundant.

**L38**: `rmcp` version requirement `"1.2"` but lock resolves to `1.3.0`
- File: `crates/lory-mcp/Cargo.toml:17`
- Consider bumping to `"1.3"` to match tested version.

**L39**: `deny.toml` missing `unmaintained = "deny"`
- File: `deny.toml:8`
- Unmaintained crates only warn, not fail CI.

**L40**: No CI testing on Windows or macOS
- File: `.github/workflows/ci.yml`
- Release builds for these platforms but never tests on them.

**L41**: `cargo audit` installed without caching in CI
- File: `.github/workflows/ci.yml:54`
- Compiles from source on every run. Use an action or remove (cargo-deny already covers advisories).

### Test Coverage Gaps (L42-L50)

**L42**: MCP `older_than_days=0` validation has no integration test
- File: `crates/lory-mcp/tests/mcp_tests.rs`

**L43**: `config.rs` `base_url` and `api_version` validation untested
- File: `crates/lory-core/src/config.rs:349-373`

**L44**: `export` command has zero tests (CLI or MCP)
- File: `crates/lory-cli/src/commands/export.rs`

**L45**: `review` CLI command has no integration test
- File: `crates/lory-cli/tests/cli_tests.rs`

**L46**: `doctor` command only has a smoke test (no output verification)
- File: `crates/lory-cli/tests/lifecycle_test.rs:432`

**L47**: `QueryEngine::from_repo` bootstrap path has no unit test
- File: `crates/lory-core/src/query/engine.rs:85-118`

**L48**: `date.rs` missing edge case tests (overflow, mixed case, extra whitespace)
- File: `crates/lory-core/src/date.rs`

**L49**: CLI tests share actual repo state instead of fixtures
- File: `crates/lory-cli/tests/cli_tests.rs:79-100`

**L50**: MCP `thread::sleep(100ms)` in test helper is a flakiness risk
- File: `crates/lory-mcp/tests/mcp_tests.rs:106`

---

## Test Coverage: No Unit Tests for `preflight.rs` (T1)

- **File**: `crates/lory-core/src/preflight.rs:1-207`
- **Severity**: HIGH (tagged separately as it amplifies M1 and M2)
- **Description**: `run_preflight` has zero unit tests despite significant branching logic: 4 independent check stages, each with Ok/Err paths, threshold-based decisions, and fallback logic. This is the combined pre-PR quality gate -- the single most important user-facing function -- and it's untested.
- **Proposed fix**: Add tests using `TestRepo` and in-memory `IndexStore` for all 4 check stages with Pass/Warn/Fail/Err/Skip paths.
- **Dependencies**: M1 and M2 fixes should be verified by these tests.

---

## Dependency Graph Between Issues

```
H1 (supersession bug) --> needs test (new)
H2, H3 (GitHub Actions versions) --> can be fixed together
H4 (version mismatch) --> affects release workflow

M1 (passed() logic) --+--> T1 (preflight tests)
M2 (stale config)   --+

M7 (coverage logic leak) --+--> both address thin-adapter principle
M8 (stale logic leak)    --+

M9 (MCP export/preflight) --> L18 (PreflightReport needs Serialize)

M10 (--since consistency) --> requires lory-core changes

L8-L14 (input validation) --> all independent, can parallelize

L31-L36 (docs) --> all independent, can parallelize
```

---

## Parallelization Opportunities

The following groups can be worked on simultaneously by independent agents:

| Track | Issues | Effort |
|-------|--------|--------|
| **CI/CD Fix** | H2, H3, H4, M11, M12, M13, L40, L41 | Small -- config file changes |
| **Core Logic Fixes** | H1, M1, M2, M3, M5 | Medium -- code changes + tests |
| **Input Validation** | L8-L15 | Small -- mechanical clap/validation changes |
| **Architecture (thin adapter)** | M7, M8 | Medium -- refactor CLI commands to use core |
| **MCP Feature Parity** | M9, L19, L20, L12 | Medium -- new MCP tools + params |
| **Documentation** | M14, M15, M16, L31-L36 | Small -- text changes |
| **Test Coverage** | T1, L42-L50 | Medium -- new test code |
| **Error Handling** | L1-L7 | Small -- add logging/context |

---

## Positive Observations

The audit also identified numerous strengths worth preserving:

1. **SQL injection prevention**: All queries use parameterized statements. `escape_like_raw()` handles LIKE patterns correctly.
2. **Zero unsafe code**: No `unsafe` blocks in any crate.
3. **No `.unwrap()` in library code**: Convention is consistently followed.
4. **Output sanitization**: `output::sanitize()` strips ANSI escapes, control chars, BiDi overrides, and zero-width characters.
5. **Prompt injection mitigation**: XML-escaping in LLM prompts with single-pass replacement to prevent double-substitution.
6. **API key redaction**: Custom `Debug` impls on all types containing secrets.
7. **TLS 1.2 minimum enforced**: No downgrade attacks possible.
8. **Path traversal prevention**: `stage_and_commit` validates against `..` and absolute paths.
9. **DoS mitigations**: Chunk sizes, result limits, and token budgets throughout.
10. **Strong test infrastructure**: ~610 tests with `TestAtomBuilder`, `TestRepo`, and `FixtureRepo` fixtures.
