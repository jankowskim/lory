//! Test fixture generator — builds realistic git repos for integration testing.
//!
//! Usage:
//! ```rust,no_run
//! let repo = FixtureRepo::minimal()?;  // 2 commits (1 lory), fast
//! let repo = FixtureRepo::new()?;      // 50 commits, 60% lory density
//! let repo = FixtureRepo::large()?;    // 1000+ commits, for perf tests
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Content pools (round-robin for determinism)
// ---------------------------------------------------------------------------

const CONSTRAINTS: &[&str] = &[
    "Auth service does not support token introspection",
    "Must maintain backward compatibility with v1 API",
    "Database schema changes require migration approval",
    "Rate limiting must be enforced at gateway level",
    "Session tokens expire after 30 minutes",
    "All PII must be encrypted at rest",
    "Maximum payload size is 10MB",
    "WebSocket connections timeout after 5 minutes of inactivity",
];

const REJECTIONS: &[&str] = &[
    "JWT with short expiry | No revocation mechanism",
    "Polling instead of WebSocket | Too high latency for real-time",
    "MongoDB for relational data | Joins would be too complex",
    "GraphQL | Team lacks experience, timeline too tight",
    "Microservices | Premature for current team size",
    "Redis for primary storage | No durability guarantees",
];

const DIRECTIVES: &[&str] = &[
    "Update token_store abstraction when adding auth providers",
    "Run load tests before increasing connection pool size",
    "Review rate limit thresholds quarterly",
    "Check backward compat when modifying API responses",
];

const CONFIDENCE_LEVELS: &[&str] = &["low", "medium", "high"];
const SCOPE_RISK_LEVELS: &[&str] = &["narrow", "moderate", "wide"];
const REVERSIBILITY_LEVELS: &[&str] = &["clean", "migration-needed", "irreversible"];

const CONV_PREFIXES: &[&str] = &["feat", "fix", "refactor", "docs", "test", "chore"];
const CONV_MESSAGES: &[&str] = &[
    "add user authentication",
    "resolve connection pool leak",
    "extract validation logic",
    "update API docs",
    "add integration tests",
    "bump dependencies",
];

const DIRECTORY_NAMES: &[&str] = &["src/auth", "src/api", "src/db", "src/config", "src/utils"];

// ---------------------------------------------------------------------------
// FixtureConfig
// ---------------------------------------------------------------------------

#[allow(dead_code)]
pub struct FixtureConfig {
    pub num_commits: usize,
    pub lory_density: f64,
    pub num_directories: usize,
    pub files_per_directory: usize,
    pub include_stale: bool,
    pub num_stale_constraints: usize,
    pub conventional_commits: bool,
    pub init_lory: bool,
}

impl Default for FixtureConfig {
    fn default() -> Self {
        Self {
            num_commits: 50,
            lory_density: 0.6,
            num_directories: 5,
            files_per_directory: 4,
            include_stale: true,
            num_stale_constraints: 3,
            conventional_commits: true,
            init_lory: true,
        }
    }
}

// ---------------------------------------------------------------------------
// FixtureRepo
// ---------------------------------------------------------------------------

#[allow(dead_code)]
pub struct FixtureRepo {
    dir: TempDir,
    commit_count: usize,
}

/// Round-robin index tracker for deterministic content selection.
#[derive(Default)]
struct Cursors {
    constraint: usize,
    rejection: usize,
    directive: usize,
    confidence: usize,
    scope_risk: usize,
    reversibility: usize,
    conv_prefix: usize,
    conv_message: usize,
    file_index: usize,
}

impl Cursors {
    fn next_constraint(&mut self) -> &'static str {
        let v = CONSTRAINTS[self.constraint % CONSTRAINTS.len()];
        self.constraint += 1;
        v
    }

    fn next_rejection(&mut self) -> &'static str {
        let v = REJECTIONS[self.rejection % REJECTIONS.len()];
        self.rejection += 1;
        v
    }

    fn next_directive(&mut self) -> &'static str {
        let v = DIRECTIVES[self.directive % DIRECTIVES.len()];
        self.directive += 1;
        v
    }

    fn next_confidence(&mut self) -> &'static str {
        let v = CONFIDENCE_LEVELS[self.confidence % CONFIDENCE_LEVELS.len()];
        self.confidence += 1;
        v
    }

    fn next_scope_risk(&mut self) -> &'static str {
        let v = SCOPE_RISK_LEVELS[self.scope_risk % SCOPE_RISK_LEVELS.len()];
        self.scope_risk += 1;
        v
    }

    fn next_reversibility(&mut self) -> &'static str {
        let v = REVERSIBILITY_LEVELS[self.reversibility % REVERSIBILITY_LEVELS.len()];
        self.reversibility += 1;
        v
    }

    fn next_conv_prefix(&mut self) -> &'static str {
        let v = CONV_PREFIXES[self.conv_prefix % CONV_PREFIXES.len()];
        self.conv_prefix += 1;
        v
    }

    fn next_conv_message(&mut self) -> &'static str {
        let v = CONV_MESSAGES[self.conv_message % CONV_MESSAGES.len()];
        self.conv_message += 1;
        v
    }

    fn next_file_index(&mut self, total_files: usize) -> usize {
        let v = self.file_index % total_files;
        self.file_index += 1;
        v
    }
}

#[allow(dead_code)]
impl FixtureRepo {
    /// Standard fixture: 50 commits, 60% lory density, stale constraints.
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_config(FixtureConfig::default())
    }

    /// Minimal fixture: 2 commits (1 lory, 1 plain), fast setup.
    pub fn minimal() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_config(FixtureConfig {
            num_commits: 2,
            lory_density: 0.5,
            num_directories: 1,
            files_per_directory: 1,
            include_stale: false,
            num_stale_constraints: 0,
            conventional_commits: true,
            init_lory: true,
        })
    }

    /// Large fixture: 1000 commits, 50% lory density, for perf tests.
    pub fn large() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_config(FixtureConfig {
            num_commits: 1000,
            lory_density: 0.5,
            num_directories: 5,
            files_per_directory: 4,
            include_stale: true,
            num_stale_constraints: 10,
            conventional_commits: true,
            init_lory: true,
        })
    }

    /// Build a fixture repo from a custom configuration.
    pub fn with_config(config: FixtureConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let repo_path = dir.path();

        // -- git init & config --
        git(repo_path, &["init"])?;
        git(repo_path, &["config", "user.name", "Fixture Bot"])?;
        git(repo_path, &["config", "user.email", "fixture@test.local"])?;
        // Keep git's own housekeeping out of the fixture. After a commit,
        // recent git starts `git maintenance run --auto` detached in the
        // background (in a fresh repo after ~60 commits). That repack
        // races the next `git add`/`git commit` of a 1000-commit fixture
        // and loses objects: `git commit` fails with "invalid object" or
        // `lory init` with "object not found" (lory-xg4m). A test repo
        // that lives for seconds gains nothing from it.
        git(repo_path, &["config", "maintenance.auto", "false"])?;
        git(repo_path, &["config", "gc.auto", "0"])?;

        // -- create directory structure --
        let dirs_to_use = config.num_directories.min(DIRECTORY_NAMES.len());
        let mut file_paths: Vec<PathBuf> = Vec::new();

        for dir_name in &DIRECTORY_NAMES[..dirs_to_use] {
            let full = repo_path.join(dir_name);
            std::fs::create_dir_all(&full)?;
            for i in 0..config.files_per_directory {
                let file = full.join(format!("mod_{i}.rs"));
                std::fs::write(&file, format!("// {dir_name}/mod_{i}.rs\n"))?;
                // Store path relative to repo root for git add
                file_paths.push(PathBuf::from(format!("{dir_name}/mod_{i}.rs")));
            }
        }

        if file_paths.is_empty() {
            // Safety: always have at least one file
            let fallback = repo_path.join("lib.rs");
            std::fs::write(&fallback, "// root\n")?;
            file_paths.push(PathBuf::from("lib.rs"));
        }

        // Initial commit so the repo is non-empty before we start
        git(repo_path, &["add", "-A"])?;
        git_commit(repo_path, "chore: initial scaffold", None)?;
        let mut total_commits: usize = 1;

        // -- main commit loop --
        let mut cursors = Cursors::default();

        for i in 0..config.num_commits {
            let file_idx = cursors.next_file_index(file_paths.len());
            let target = repo_path.join(&file_paths[file_idx]);

            // Append a line to the file so there is a real diff
            let mut content = std::fs::read_to_string(&target)?;
            content.push_str(&format!("fn change_{i}() {{}}\n"));
            std::fs::write(&target, &content)?;

            // Decide: lory commit or plain commit
            let is_lory = is_lory_commit(i, config.num_commits, config.lory_density);
            let msg = if is_lory {
                build_lory_message(&mut cursors, config.conventional_commits)
            } else {
                build_plain_message(&mut cursors, config.conventional_commits)
            };

            git(repo_path, &["add", "-A"])?;
            git_commit(repo_path, &msg, None)?;
            total_commits += 1;
        }

        // -- stale (backdated) commits --
        if config.include_stale && config.num_stale_constraints > 0 {
            for s in 0..config.num_stale_constraints {
                let file_idx = cursors.next_file_index(file_paths.len());
                let target = repo_path.join(&file_paths[file_idx]);

                let mut content = std::fs::read_to_string(&target)?;
                content.push_str(&format!("fn stale_{s}() {{}}\n"));
                std::fs::write(&target, &content)?;

                let constraint = cursors.next_constraint();
                let msg = format!(
                    "feat: add stale constraint {s}\n\n\
                     Constraint: {constraint}\n\
                     Confidence: low\n\
                     Scope-risk: wide\n\
                     Reversibility: migration-needed"
                );

                let stale_date = format!("2024-01-{:02}T10:00:00+00:00", (s % 28) + 1);
                git(repo_path, &["add", "-A"])?;
                git_commit(repo_path, &msg, Some(&stale_date))?;
                total_commits += 1;
            }
        }

        // -- lory init --
        if config.init_lory {
            let lory_bin = assert_cmd::cargo::cargo_bin("lory");
            let status = Command::new(&lory_bin)
                .args(["init"])
                .current_dir(repo_path)
                .status()?;
            if !status.success() {
                return Err(format!(
                    "lory init failed with status {status} (bin: {})",
                    lory_bin.display()
                )
                .into());
            }
        }

        Ok(Self {
            dir,
            commit_count: total_commits,
        })
    }

    /// Path to the temporary git repository.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Total number of commits created (including scaffold and stale).
    pub fn commit_count(&self) -> usize {
        self.commit_count
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Deterministic lory/plain decision: the first `ceil(n * density)` indices
/// out of every `n` are lory commits, keeping the ratio stable regardless of
/// order.
fn is_lory_commit(index: usize, total: usize, density: f64) -> bool {
    if total == 0 {
        return false;
    }
    // Spread lory commits evenly: commit i is lory if
    // (i % total) < (total as f64 * density).ceil()
    let threshold = (total as f64 * density).ceil() as usize;
    (index % total) < threshold
}

fn build_lory_message(cursors: &mut Cursors, conventional: bool) -> String {
    let subject = if conventional {
        let prefix = cursors.next_conv_prefix();
        let msg = cursors.next_conv_message();
        format!("{prefix}: {msg}")
    } else {
        let msg = cursors.next_conv_message();
        msg.to_string()
    };

    let constraint = cursors.next_constraint();
    let rejection = cursors.next_rejection();
    let directive = cursors.next_directive();
    let confidence = cursors.next_confidence();
    let scope_risk = cursors.next_scope_risk();
    let reversibility = cursors.next_reversibility();

    format!(
        "{subject}\n\n\
         Constraint: {constraint}\n\
         Rejected: {rejection}\n\
         Directive: {directive}\n\
         Confidence: {confidence}\n\
         Scope-risk: {scope_risk}\n\
         Reversibility: {reversibility}"
    )
}

fn build_plain_message(cursors: &mut Cursors, conventional: bool) -> String {
    if conventional {
        let prefix = cursors.next_conv_prefix();
        let msg = cursors.next_conv_message();
        format!("{prefix}: {msg}")
    } else {
        cursors.next_conv_message().to_string()
    }
}

/// Run a git command in the given directory and assert success.
fn git(dir: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new("git").args(args).current_dir(dir).output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git {args:?} failed: {stderr}").into());
    }
    Ok(())
}

/// Create a git commit, optionally backdated.
fn git_commit(
    dir: &Path,
    message: &str,
    date: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new("git");
    cmd.args(["commit", "-m", message]).current_dir(dir);

    if let Some(d) = date {
        cmd.env("GIT_AUTHOR_DATE", d);
        cmd.env("GIT_COMMITTER_DATE", d);
    }

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git commit failed: {stderr}").into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared test helpers (lory-hmzs)
//
// Most CLI integration tests shell out to `git` at least once to stage
// files or read commit metadata. The pattern `Command::new("git").args(...).
// current_dir(...).output().expect("git add failed")` repeats throughout
// lifecycle_test.rs. These helpers centralize the pattern and give
// consistent panic messages.
// ---------------------------------------------------------------------------

/// Run `git` in `dir` with the given args, panicking with a helpful message
/// on failure. Use for integration tests that don't care about the output.
#[allow(dead_code)] // used by individual test files, not every file
pub fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: stderr=\n{}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run `git` in `dir` and return stdout as a UTF-8 string, panicking on failure.
#[allow(dead_code)]
pub fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: stderr=\n{}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
