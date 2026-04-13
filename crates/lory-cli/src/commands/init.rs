//! `lory init` — initialize lory in the current repository.
//!
//! Creates the `.lory/` directory, initializes the SQLite index, writes
//! `manifest.json` (spec Section 7.1), and optionally generates integration
//! snippets for Claude Code and Cursor.

use std::collections::BTreeMap;
use std::path::Path;

use lory_core::git::parser::GitParser;
use lory_core::index::store::IndexStore;
use lory_core::index::sync::IndexSync;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Drop existing index and rebuild from scratch
    #[arg(long)]
    pub rebuild: bool,

    /// Add a custom trailer to manifest.json (format: "Key: description")
    /// May be specified multiple times.
    #[arg(long = "custom-trailer", value_name = "KEY: DESC")]
    pub custom_trailers: Vec<String>,

    /// Generate a .cursorrules snippet for Cursor integration
    #[arg(long)]
    pub cursorrules: bool,
}

// Pure logic delegated to lory_core::init:
// - parse_custom_trailer, build_manifest_json, trailer_vocabulary,
//   command_descriptions, BUILTIN_TRAILER_KEYS
use lory_core::init::{build_manifest_json, parse_custom_trailer};

/// Default config.toml scaffolded by `lory init`.
const DEFAULT_CONFIG_TOML: &str = "\
# Lory configuration — see docs/lory-spec.md Section 12.
# All values below are defaults; uncomment and edit to customize.

[query]
# default_max_tokens = 4000

[stale]
# staleness_threshold_days = 180
# drift_threshold = 0.7

# [scoring]
# recency_weight = 0.3
# scope_risk_weight = 0.2
# confidence_weight = 0.1
# path_distance_weight = 0.25
# staleness_penalty_weight = 0.15

# [llm]
# model = \"claude-sonnet-4-6\"
# batch_size = 10
";

/// The .cursorrules snippet for Cursor integration.
/// Wrapped in `# lory:begin` / `# lory:end` markers for idempotent re-init.
const CURSORRULES_SNIPPET: &str = "\
# lory:begin
# ── Lory Integration ──────────────────────────────────────────────
#
# This repository uses Lory for structured decision context.
#
# Before modifying any file, run:
#   lory context <path-to-file>
#
# Before proposing alternatives that may have been tried before, run:
#   lory rejected <path-to-file>
#
# When committing, use `lory commit --from-json` to include structured
# decision context (constraints, rejected alternatives, directives).
#
# Check `lory stale` periodically to flag outdated assumptions.
# ──────────────────────────────────────────────────────────────────
# lory:end
";

pub fn run(args: &Args, quiet: bool) -> Result<(), lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let parser = GitParser::open(&cwd)?;
    let repo_root = parser.workdir()?;
    let lory_dir = repo_root.join(".lory");

    // Load existing custom trailers from manifest (preserve across re-init)
    let mut custom_trailers = load_existing_custom_trailers(&lory_dir);

    // Merge CLI --custom-trailer args (override existing on conflict)
    for input in &args.custom_trailers {
        let (key, desc) = parse_custom_trailer(input)?;
        custom_trailers.insert(key, desc);
    }

    // Create or open the index
    let store = IndexStore::open_or_create(&lory_dir)?;
    let mut sync = IndexSync::new(parser, store);

    if args.rebuild {
        sync.store_mut().drop_and_rebuild()?;
    }

    // Run full scan
    let report = sync.full_scan()?;

    // Write default config.toml if it doesn't exist
    let config_path = lory_dir.join("config.toml");
    if !config_path.exists() {
        std::fs::write(&config_path, DEFAULT_CONFIG_TOML)
            .map_err(|e| lory_core::index::IndexError::io(&config_path, "write_config", e))?;
        if !quiet {
            println!("Created .lory/config.toml with default settings.");
        }
    }

    // Write manifest.json
    let manifest_path = lory_dir.join("manifest.json");
    let manifest_content = build_manifest_json(&custom_trailers);
    std::fs::write(&manifest_path, &manifest_content)
        .map_err(|e| lory_core::index::IndexError::io(&manifest_path, "write_manifest", e))?;

    // Add .lory/index.db to .gitignore
    add_to_gitignore(&repo_root, ".lory/index.db", quiet)?;

    if !quiet {
        println!("Initialized lory in {}/", lory_dir.display());
        println!(
            "Indexed {} atoms from git history ({} total in index).",
            report.atoms_added, report.total_atoms
        );

        if !custom_trailers.is_empty() {
            println!(
                "Registered {} custom trailer(s) in manifest.json.",
                custom_trailers.len()
            );
        }
    }

    // Generate .cursorrules snippet
    if args.cursorrules {
        let cursorrules_path = repo_root.join(".cursorrules");
        let existing = match std::fs::read_to_string(&cursorrules_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(lory_core::init::InitError::CannotReadFile {
                    path: cursorrules_path.clone(),
                    operation: "read .cursorrules",
                    source,
                }
                .into());
            }
        };
        let write_err = |e: std::io::Error| {
            lory_core::index::IndexError::io(&cursorrules_path, "write_cursorrules", e)
        };
        if existing.contains("# lory:begin") {
            // Replace existing marker-delimited section in place (idempotent).
            let before = existing
                .find("# lory:begin")
                .map(|i| &existing[..i])
                .unwrap_or("");
            let after = existing
                .find("# lory:end")
                .and_then(|i| existing[i..].find('\n').map(|nl| &existing[i + nl + 1..]))
                .unwrap_or("");
            let mut content = before.to_string();
            content.push_str(CURSORRULES_SNIPPET);
            content.push_str(after);
            std::fs::write(&cursorrules_path, content).map_err(write_err)?;
            if !quiet {
                println!("Updated Lory section in .cursorrules.");
            }
        } else if existing.is_empty() {
            std::fs::write(&cursorrules_path, CURSORRULES_SNIPPET).map_err(write_err)?;
            if !quiet {
                println!("Created .cursorrules with Lory integration snippet.");
            }
        } else {
            let mut content = existing;
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push('\n');
            content.push_str(CURSORRULES_SNIPPET);
            std::fs::write(&cursorrules_path, content).map_err(write_err)?;
            if !quiet {
                println!("Appended Lory section to .cursorrules.");
            }
        }
    }

    // Generate or update AGENTS.md (spec Section 13.4)
    generate_agents_md(&repo_root, quiet)?;

    // Generate or update CLAUDE.md so Claude Code reads AGENTS.md on session start
    generate_claude_md(&repo_root, quiet)?;

    if !quiet {
        // Print MCP configuration for Claude Code
        println!();
        println!("To use Lory with Claude Code, add this to your MCP settings:");
        println!();
        println!("  {{");
        println!("    \"mcpServers\": {{");
        println!("      \"lory\": {{");
        println!("        \"command\": \"lory-mcp\",");
        println!("        \"args\": [\"--transport\", \"stdio\"]");
        println!("      }}");
        println!("    }}");
        println!("  }}");
    }

    Ok(())
}

/// HTML comment markers for idempotent AGENTS.md section management.
const LORY_BEGIN_MARKER: &str = "<!-- lory:begin -->";
const LORY_END_MARKER: &str = "<!-- lory:end -->";

/// The lory section appended to (or replacing within) AGENTS.md.
/// Teaches agents how to USE lory, not how lory is built.
const AGENTS_MD_LORY_SECTION: &str = "\
<!-- lory:begin -->
## Using Lory

This repository uses [Lory](https://github.com/jankowskim/lory) for structured decision records.

### Quick Reference

```bash
lory context <path>        # Full decision context for a file/directory
lory constraints <path>    # Active constraints affecting this code
lory rejected <path>       # Previously rejected alternatives
lory directives <path>     # Forward-looking warnings from past authors
lory stale                 # Detect outdated assumptions
lory review --base main    # Check changes against decision context
lory validate --count 5    # Check recent commits for proper format
lory export [paths]        # Export decision context as JSONL or text
lory preflight             # Combined pre-PR check (validate+stale+coverage+review)
```

### Before Modifying Code

1. Run `lory context <path>` to understand why the code is shaped this way.
2. Run `lory rejected <path>` to avoid re-exploring dead ends.

### Commit Format

Every commit must explain WHY, not WHAT. Use Lory trailers:

```
Prevent silent session drops during long-running LLM calls

The backfill engine was silently dropping connections after 30s,
causing partial annotations. Increased timeout and added retry logic.

Constraint: Must not exceed API rate limits during retry
Rejected: Global timeout increase | would mask other timeout bugs
Confidence: high
Scope-risk: narrow
Reversibility: clean
Directive: If adding new HTTP calls, inherit the retry config from backfill::engine
Tested: Unit tests with mock timeout, manual 60s backfill run
Not-tested: Behavior under concurrent backfill sessions
```

### Critical Rules

- **NEVER** commit without trailers. Run `lory validate --count 1` to check.
- **ALWAYS** check `lory context` before modifying unfamiliar code.
- The first line of the commit message must explain WHY the change was made.
<!-- lory:end -->
";

/// Self-contained lory instructions for CLAUDE.md.
///
/// Claude Code loads CLAUDE.md automatically at session start but does NOT
/// read AGENTS.md. A cross-file "Read AGENTS.md" pointer is unreliable
/// because the agent may skip it. Instead, we inline the full instructions
/// so Claude Code always has them in context.
///
/// Placement matters: the lory section is written first (or prepended) so
/// it appears at the top of CLAUDE.md where it gets the most attention.
const CLAUDE_MD_LORY_SECTION: &str = "\
<!-- lory:begin -->
## Lory — Structured Decision Records

This repository uses [Lory](https://github.com/jankowskim/lory) for structured decision records.

### Before Modifying Code

1. Run `lory context <path>` to understand why the code is shaped this way.
2. Run `lory rejected <path>` to avoid re-exploring dead ends.

### Commit Format

Every commit must explain WHY, not WHAT. Use Lory trailers:

```
Short description of WHY this change was made

Constraint: Any rules this change must follow
Rejected: Alternative approach | why it was rejected
Confidence: high
Scope-risk: narrow
Reversibility: clean
Directive: Warning for future maintainers
Tested: What was tested
Not-tested: What was not tested
```

Run `lory validate --count 1` after committing to verify format.

### Commands

```bash
lory context <path>        # Full decision context for a file/directory
lory constraints <path>    # Active constraints affecting this code
lory rejected <path>       # Previously rejected alternatives
lory directives <path>     # Forward-looking warnings from past authors
lory stale                 # Detect outdated assumptions
lory review --base main    # Check changes against decision context
lory validate --count 5    # Check recent commits for proper format
lory export [paths]        # Export decision context as JSONL or text
lory preflight             # Combined pre-PR check (validate+stale+coverage+review)
```
<!-- lory:end -->
";

/// Generate or update the lory section in CLAUDE.md.
///
/// Uses the same `<!-- lory:begin -->` / `<!-- lory:end -->` markers as
/// AGENTS.md for idempotent replacement on re-init.
///
/// When adding to an existing CLAUDE.md without markers, the lory section
/// is **prepended** so it appears at the top where it gets the most
/// attention from Claude Code.
fn generate_claude_md(repo_root: &Path, quiet: bool) -> Result<(), lory_core::LoryError> {
    let claude_path = repo_root.join("CLAUDE.md");
    let existing = match std::fs::read_to_string(&claude_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(lory_core::init::InitError::CannotReadFile {
                path: claude_path.clone(),
                operation: "read CLAUDE.md",
                source,
            }
            .into());
        }
    };

    let had_markers = existing.contains(LORY_BEGIN_MARKER) && existing.contains(LORY_END_MARKER);
    let was_empty = existing.is_empty();

    let content = if was_empty {
        CLAUDE_MD_LORY_SECTION.to_string()
    } else if had_markers {
        // Replace existing section in place (idempotent).
        lory_core::init::replace_markdown_section(
            &existing,
            LORY_BEGIN_MARKER,
            LORY_END_MARKER,
            CLAUDE_MD_LORY_SECTION,
        )
    } else {
        // Prepend to top so the lory section gets maximum attention.
        let mut content = CLAUDE_MD_LORY_SECTION.to_string();
        if !content.ends_with('\n') {
            content.push('\n');
        }
        content.push('\n');
        content.push_str(&existing);
        content
    };

    std::fs::write(&claude_path, &content)
        .map_err(|e| lory_core::index::IndexError::io(&claude_path, "write_claude_md", e))?;

    if !quiet {
        if was_empty {
            println!("Created CLAUDE.md with lory instructions.");
        } else if had_markers {
            println!("Updated lory section in CLAUDE.md.");
        } else {
            println!("Prepended lory section to CLAUDE.md.");
        }
    }
    Ok(())
}

/// Generate or update the lory section in AGENTS.md (spec Section 13.4).
///
/// Uses `<!-- lory:begin -->` / `<!-- lory:end -->` markers for idempotent replacement.
fn generate_agents_md(repo_root: &Path, quiet: bool) -> Result<(), lory_core::LoryError> {
    let agents_path = repo_root.join("AGENTS.md");
    let existing = match std::fs::read_to_string(&agents_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(lory_core::init::InitError::CannotReadFile {
                path: agents_path.clone(),
                operation: "read AGENTS.md",
                source,
            }
            .into());
        }
    };

    let had_markers = existing.contains(LORY_BEGIN_MARKER) && existing.contains(LORY_END_MARKER);
    let was_empty = existing.is_empty();

    let content = if was_empty {
        AGENTS_MD_LORY_SECTION.to_string()
    } else {
        lory_core::init::replace_markdown_section(
            &existing,
            LORY_BEGIN_MARKER,
            LORY_END_MARKER,
            AGENTS_MD_LORY_SECTION,
        )
    };

    std::fs::write(&agents_path, &content)
        .map_err(|e| lory_core::index::IndexError::io(&agents_path, "write_agents_md", e))?;

    if !quiet {
        if was_empty {
            println!("Created AGENTS.md with lory section.");
        } else if had_markers {
            println!("Updated lory section in AGENTS.md.");
        } else {
            println!("Appended lory section to AGENTS.md.");
        }
    }
    Ok(())
}

/// Load custom trailers from an existing manifest.json, if present.
///
/// This preserves custom trailers across `lory init` re-runs so users
/// don't need to re-specify `--custom-trailer` every time.
fn load_existing_custom_trailers(lory_dir: &Path) -> BTreeMap<String, String> {
    let manifest_path = lory_dir.join("manifest.json");
    let Ok(content) = std::fs::read_to_string(&manifest_path) else {
        return BTreeMap::new();
    };
    lory_core::init::parse_custom_trailers_from_json(&content)
}

/// Append an entry to `.gitignore` if it's not already present.
fn add_to_gitignore(
    repo_root: &Path,
    entry: &str,
    quiet: bool,
) -> Result<(), lory_core::LoryError> {
    let gitignore_path = repo_root.join(".gitignore");
    let existing = match std::fs::read_to_string(&gitignore_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(lory_core::init::InitError::CannotReadFile {
                path: gitignore_path.clone(),
                operation: "read .gitignore",
                source,
            }
            .into());
        }
    };

    if lory_core::init::is_gitignore_covered(&existing, entry) {
        return Ok(());
    }

    // Append with newline
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(entry);
    content.push('\n');

    std::fs::write(&gitignore_path, content)
        .map_err(|e| lory_core::index::IndexError::io(&gitignore_path, "write_gitignore", e))?;

    if !quiet {
        println!("Added {entry} to .gitignore.");
    }
    Ok(())
}

// Tests for parse_custom_trailer, build_manifest_json, etc. are in lory_core::init::tests.
