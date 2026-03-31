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

/// Built-in trailer vocabulary per spec Section 4.1 / 7.1.
fn trailer_vocabulary() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("Constraint".into(), "Rules that shaped a decision".into());
    m.insert(
        "Rejected".into(),
        "Alternatives dismissed (format: alt | reason)".into(),
    );
    m.insert("Confidence".into(), "low / medium / high".into());
    m.insert("Scope-risk".into(), "narrow / moderate / wide".into());
    m.insert(
        "Reversibility".into(),
        "clean / migration-needed / irreversible".into(),
    );
    m.insert(
        "Directive".into(),
        "Instructions for future modifiers".into(),
    );
    m.insert("Tested".into(), "What was verified".into());
    m.insert("Not-tested".into(), "What was not verified".into());
    m.insert("Related".into(), "Related commit hash".into());
    m
}

/// Command descriptions per spec Section 7.1.
fn command_descriptions() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert(
        "context".into(),
        "lory context <path> — full decision context for a code region".into(),
    );
    m.insert(
        "constraints".into(),
        "lory constraints <path> — active constraints".into(),
    );
    m.insert(
        "rejected".into(),
        "lory rejected <path> — previously rejected alternatives".into(),
    );
    m.insert(
        "directives".into(),
        "lory directives <path> — forward-looking warnings".into(),
    );
    m.insert(
        "coverage".into(),
        "lory coverage [path] — knowledge coverage map".into(),
    );
    m.insert(
        "stale".into(),
        "lory stale [--older-than <days>] — flag outdated assumptions".into(),
    );
    m.insert(
        "commit".into(),
        "lory commit --from-json <json> — create lory-enriched commit".into(),
    );
    m.insert(
        "review".into(),
        "lory review [--base <ref>|--staged] — check changes against decision context".into(),
    );
    m.insert(
        "validate".into(),
        "lory validate [--count <n>] — check recent commits".into(),
    );
    m
}

/// Built-in trailer keys that cannot be overridden by custom trailers.
const BUILTIN_TRAILER_KEYS: &[&str] = &[
    "Constraint",
    "Rejected",
    "Confidence",
    "Scope-risk",
    "Reversibility",
    "Directive",
    "Tested",
    "Not-tested",
    "Related",
];

/// Parse a `--custom-trailer` value of the form `"Key: description"`.
fn parse_custom_trailer(input: &str) -> Result<(String, String), String> {
    let Some((key, desc)) = input.split_once(':') else {
        return Err(format!(
            "invalid custom trailer format: {input:?} (expected \"Key: description\")"
        ));
    };
    let key = key.trim().to_string();
    let desc = desc.trim().to_string();

    if key.is_empty() || desc.is_empty() {
        return Err(format!(
            "custom trailer key and description must not be empty: {input:?}"
        ));
    }

    // Key must start with uppercase letter, contain only [A-Za-z0-9-]
    if !key.starts_with(|c: char| c.is_ascii_uppercase()) {
        return Err(format!(
            "custom trailer key must start with an uppercase letter: {key:?}"
        ));
    }
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!(
            "custom trailer key must contain only letters, digits, and hyphens: {key:?}"
        ));
    }

    // Must not conflict with built-in keys
    if BUILTIN_TRAILER_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&key))
    {
        return Err(format!(
            "custom trailer key {key:?} conflicts with a built-in trailer"
        ));
    }

    Ok((key, desc))
}

/// Build manifest.json content with optional custom trailers.
fn build_manifest_json(custom_trailers: &BTreeMap<String, String>) -> String {
    let manifest = serde_json::json!({
        "version": "1.0.0",
        "tool": "lory",
        "description": "Institutional knowledge protocol for this repository",
        "commands": command_descriptions(),
        "trailer_vocabulary": trailer_vocabulary(),
        "custom_trailers": custom_trailers,
    });
    serde_json::to_string_pretty(&manifest).expect("manifest serialization cannot fail")
}

/// Default config.toml scaffolded by `lory init`.
const DEFAULT_CONFIG_TOML: &str = "\
# Lory configuration — see docs/lory-spec.md Section 12.
# All values below are defaults; uncomment and edit to customize.

[query]
# default_max_tokens = 4000
# default_format = \"human\"  # human | json | compact

[stale]
# staleness_threshold_days = 180
# drift_threshold = 0.5

# [scoring]
# recency_weight = 0.3
# path_depth_weight = 0.2
# annotation_weight = 0.2
# confidence_weight = 0.15
# scope_weight = 0.15

# [llm]
# model = \"claude-sonnet-4-6\"
# batch_size = 5
";

/// The .cursorrules snippet for Cursor integration.
const CURSORRULES_SNIPPET: &str = "\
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
        let (key, desc) = parse_custom_trailer(input).map_err(lory_core::LoryError::Other)?;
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
        std::fs::write(&config_path, DEFAULT_CONFIG_TOML).map_err(|e| {
            lory_core::index::IndexError::Io(format!("cannot write {}: {e}", config_path.display()))
        })?;
        if !quiet {
            println!("Created .lory/config.toml with default settings.");
        }
    }

    // Write manifest.json
    let manifest_path = lory_dir.join("manifest.json");
    let manifest_content = build_manifest_json(&custom_trailers);
    std::fs::write(&manifest_path, &manifest_content).map_err(|e| {
        lory_core::index::IndexError::Io(format!("cannot write {}: {e}", manifest_path.display()))
    })?;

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
            Err(e) => {
                return Err(lory_core::LoryError::Other(format!(
                    "cannot read {}: {e}",
                    cursorrules_path.display()
                )));
            }
        };
        if existing.contains("Lory Integration") {
            if !quiet {
                println!("Lory section already present in .cursorrules, skipping.");
            }
        } else if existing.is_empty() {
            std::fs::write(&cursorrules_path, CURSORRULES_SNIPPET).map_err(|e| {
                lory_core::index::IndexError::Io(format!(
                    "cannot write {}: {e}",
                    cursorrules_path.display()
                ))
            })?;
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
            std::fs::write(&cursorrules_path, content).map_err(|e| {
                lory_core::index::IndexError::Io(format!(
                    "cannot write {}: {e}",
                    cursorrules_path.display()
                ))
            })?;
            if !quiet {
                println!("Appended Lory section to .cursorrules.");
            }
        }
    }

    // Generate or update AGENTS.md (spec Section 13.4)
    generate_agents_md(&repo_root, quiet)?;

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
lory validate --count 5    # Check recent commits for proper format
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

/// Generate or update the lory section in AGENTS.md (spec Section 13.4).
///
/// Uses `<!-- lory:begin -->` / `<!-- lory:end -->` markers for idempotent replacement.
/// - If markers exist: replaces the section between them.
/// - If no markers exist: appends the section at end of file.
/// - If no AGENTS.md exists: creates one with only the lory section.
fn generate_agents_md(repo_root: &Path, quiet: bool) -> Result<(), lory_core::LoryError> {
    let agents_path = repo_root.join("AGENTS.md");
    let existing = match std::fs::read_to_string(&agents_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(lory_core::LoryError::Other(format!(
                "cannot read {}: {e}",
                agents_path.display()
            )));
        }
    };
    if existing.is_empty() {
        std::fs::write(&agents_path, AGENTS_MD_LORY_SECTION).map_err(|e| {
            lory_core::index::IndexError::Io(format!("cannot write {}: {e}", agents_path.display()))
        })?;
        if !quiet {
            println!("Created AGENTS.md with lory section.");
        }
    } else {
        let content = if let (Some(begin), Some(end_start)) = (
            existing.find(LORY_BEGIN_MARKER),
            existing.find(LORY_END_MARKER),
        ) {
            if begin >= end_start {
                // Markers are corrupted (begin at or after end); fall through to append
                let mut result = existing;
                if !result.ends_with('\n') {
                    result.push('\n');
                }
                result.push('\n');
                result.push_str(AGENTS_MD_LORY_SECTION);
                if !quiet {
                    println!("Appended lory section to AGENTS.md (markers were corrupted).");
                }
                result
            } else {
                // Replace existing section (include the end marker + trailing newline)
                let end = end_start + LORY_END_MARKER.len();
                let end = if existing[end..].starts_with('\n') {
                    end + 1
                } else {
                    end
                };
                let mut result = existing[..begin].to_string();
                result.push_str(AGENTS_MD_LORY_SECTION);
                result.push_str(&existing[end..]);
                if !quiet {
                    println!("Updated lory section in AGENTS.md.");
                }
                result
            }
        } else {
            // Append at end
            let mut result = existing;
            if !result.ends_with('\n') {
                result.push('\n');
            }
            result.push('\n');
            result.push_str(AGENTS_MD_LORY_SECTION);
            if !quiet {
                println!("Appended lory section to AGENTS.md.");
            }
            result
        };
        std::fs::write(&agents_path, content).map_err(|e| {
            lory_core::index::IndexError::Io(format!("cannot write {}: {e}", agents_path.display()))
        })?;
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
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) else {
        return BTreeMap::new();
    };
    let Some(obj) = val.get("custom_trailers").and_then(|v| v.as_object()) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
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
        Err(e) => {
            return Err(lory_core::LoryError::Other(format!(
                "cannot read {}: {e}",
                gitignore_path.display()
            )));
        }
    };

    // Check if already present — either the exact entry or a broader pattern
    // that subsumes it (e.g. ".lory/" covers ".lory/index.db").
    let dominated_by_broader = |line: &str| -> bool {
        let trimmed = line.trim();
        trimmed == entry || matches!(trimmed, ".lory/" | ".lory" | ".lory/*")
    };
    if existing.lines().any(dominated_by_broader) {
        return Ok(());
    }

    // Append with newline
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(entry);
    content.push('\n');

    std::fs::write(&gitignore_path, content).map_err(|e| {
        lory_core::index::IndexError::Io(format!("cannot write {}: {e}", gitignore_path.display()))
    })?;

    if !quiet {
        println!("Added {entry} to .gitignore.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_custom_trailer() {
        let (key, desc) = parse_custom_trailer("Priority: low|medium|high").unwrap();
        assert_eq!(key, "Priority");
        assert_eq!(desc, "low|medium|high");
    }

    #[test]
    fn parse_custom_trailer_trims_whitespace() {
        let (key, desc) = parse_custom_trailer("  Team :  backend  ").unwrap();
        assert_eq!(key, "Team");
        assert_eq!(desc, "backend");
    }

    #[test]
    fn parse_custom_trailer_rejects_missing_colon() {
        assert!(parse_custom_trailer("NoColon").is_err());
    }

    #[test]
    fn parse_custom_trailer_rejects_lowercase_key() {
        assert!(parse_custom_trailer("priority: low").is_err());
    }

    #[test]
    fn parse_custom_trailer_rejects_builtin_conflict() {
        assert!(parse_custom_trailer("Constraint: custom").is_err());
        assert!(parse_custom_trailer("constraint: custom").is_err());
    }

    #[test]
    fn parse_custom_trailer_rejects_special_chars() {
        assert!(parse_custom_trailer("Key@Name: desc").is_err());
    }

    #[test]
    fn parse_custom_trailer_allows_hyphenated_key() {
        let (key, _) = parse_custom_trailer("Review-Status: pending|approved").unwrap();
        assert_eq!(key, "Review-Status");
    }

    #[test]
    fn build_manifest_without_custom_trailers() {
        let manifest = build_manifest_json(&BTreeMap::new());
        let parsed: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(parsed["version"], "1.0.0");
        assert_eq!(parsed["tool"], "lory");
        assert!(parsed["commands"]["context"].is_string());
        assert!(parsed["trailer_vocabulary"]["Constraint"].is_string());
        assert!(parsed["custom_trailers"].as_object().unwrap().is_empty());
    }

    #[test]
    fn build_manifest_with_custom_trailers() {
        let mut custom = BTreeMap::new();
        custom.insert("Priority".into(), "low|medium|high".into());
        let manifest = build_manifest_json(&custom);
        let parsed: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(parsed["custom_trailers"]["Priority"], "low|medium|high");
    }

    #[test]
    fn manifest_json_is_deterministic() {
        let custom = BTreeMap::new();
        let a = build_manifest_json(&custom);
        let b = build_manifest_json(&custom);
        assert_eq!(a, b);
    }
}
