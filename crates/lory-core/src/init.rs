//! Initialization and diagnostic utilities.
//!
//! Pure business logic extracted from the CLI `init` and `doctor` commands
//! so that both CLI and MCP consumers can share it.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Structured errors produced by initialization-time helpers.
///
/// `LoryError::Other(String)` used to catch everything from init file
/// reads to custom-trailer parsing to "neither --from-json nor
/// --interactive was specified". `InitError` covers the first two
/// categories with field-preserving variants; missing-argument errors
/// have been pushed down to clap's `ArgGroup` and do not flow through
/// any error type at all.
///
/// Converts into `LoryError` via `#[from]` so callers in lory-cli can
/// `?`-propagate without manual wrapping.
#[derive(Debug, thiserror::Error)]
pub enum InitError {
    /// A string passed to [`parse_custom_trailer`] did not satisfy the
    /// custom-trailer grammar (missing `:`, lowercase key, reserved key,
    /// etc.).
    #[error("invalid custom trailer {input:?}: {reason}")]
    InvalidCustomTrailer { input: String, reason: String },

    /// A file read during `lory init` failed at the OS layer.
    ///
    /// `operation` is a short static label like `"read .cursorrules"` so
    /// the error is both human-readable and machine-dispatchable.
    /// `source` preserves the underlying `std::io::Error` so the error
    /// chain (`source() -> source()`) walks cleanly.
    #[error("cannot {operation} at {}: {source}", path.display())]
    CannotReadFile {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
}

// ── Trailer vocabulary ──────────────────────────────────────────────

/// Built-in trailer keys that cannot be overridden by custom trailers.
///
/// Includes relationship trailers (`Supersedes`, `Contradicts`, `Duplicates`)
/// even though they are structurally distinct from the Section 4.1 trailer
/// block: they are still reserved by the commit builder (builder.rs) and
/// consumed by the query engine, and letting a `--custom-trailer` override
/// any of them would silently create ambiguity between the user's key and
/// the built-in relationship handling.
pub const BUILTIN_TRAILER_KEYS: &[&str] = &[
    "Constraint",
    "Rejected",
    "Confidence",
    "Scope-risk",
    "Reversibility",
    "Directive",
    "Tested",
    "Not-tested",
    "Related",
    "Supersedes",
    "Contradicts",
    "Duplicates",
];

/// Built-in trailer vocabulary per spec Section 4.1 / 7.1.
pub fn trailer_vocabulary() -> BTreeMap<String, String> {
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
    m.insert(
        "Supersedes".into(),
        "Commit hash this decision replaces".into(),
    );
    m.insert(
        "Contradicts".into(),
        "Commit hash this decision intentionally contradicts".into(),
    );
    m.insert(
        "Duplicates".into(),
        "Commit hash this decision duplicates".into(),
    );
    m
}

/// Command descriptions per spec Section 7.1.
pub fn command_descriptions() -> BTreeMap<String, String> {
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
        "lory stale [--older-than-days <days>] — flag outdated assumptions".into(),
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
    m.insert(
        "export".into(),
        "lory export [paths] [--since <date>] [--trailer-type <type>] — export decision context"
            .into(),
    );
    m.insert(
        "preflight".into(),
        "lory preflight [--strict] — combined pre-PR check (validate+stale+coverage+review)".into(),
    );
    m
}

// ── Custom trailer parsing ──────────────────────────────────────────

/// Parse a custom trailer string of the form `"Key: description"`.
///
/// Validates that the key starts with uppercase, contains only `[A-Za-z0-9-]`,
/// and does not conflict with built-in trailer keys.
pub fn parse_custom_trailer(input: &str) -> Result<(String, String), InitError> {
    let mk_err = |reason: String| InitError::InvalidCustomTrailer {
        input: input.to_string(),
        reason,
    };

    let Some((key, desc)) = input.split_once(':') else {
        return Err(mk_err(
            "expected \"Key: description\" form (missing colon)".to_string(),
        ));
    };
    let key = key.trim().to_string();
    let desc = desc.trim().to_string();

    if key.is_empty() || desc.is_empty() {
        return Err(mk_err(
            "custom trailer key and description must not be empty".to_string(),
        ));
    }

    if !key.starts_with(|c: char| c.is_ascii_uppercase()) {
        return Err(mk_err(format!(
            "key must start with an uppercase letter: {key:?}"
        )));
    }
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(mk_err(format!(
            "key must contain only letters, digits, and hyphens: {key:?}"
        )));
    }

    if BUILTIN_TRAILER_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&key))
    {
        return Err(mk_err(format!(
            "key {key:?} conflicts with a built-in Lory trailer"
        )));
    }

    Ok((key, desc))
}

/// Build manifest.json content with optional custom trailers.
pub fn build_manifest_json(custom_trailers: &BTreeMap<String, String>) -> String {
    let manifest = serde_json::json!({
        "version": "1.0.0",
        "tool": "lory",
        "description": "Institutional knowledge protocol for this repository",
        "commands": command_descriptions(),
        "trailer_vocabulary": trailer_vocabulary(),
        "custom_trailers": custom_trailers,
    });
    // serde_json serialization of a Value built from literals cannot fail,
    // but we avoid .expect() per AGENTS.md convention.
    serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string())
}

/// Parse custom trailers from a manifest.json string.
///
/// Returns an empty map if the content is malformed or missing the field.
pub fn parse_custom_trailers_from_json(json: &str) -> BTreeMap<String, String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json) else {
        return BTreeMap::new();
    };
    let Some(obj) = val.get("custom_trailers").and_then(|v| v.as_object()) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

// ── Markdown section management ─────────────────────────────────────

/// Replace or append a delimited section in markdown content.
///
/// If `begin_marker` and `end_marker` are found (in order), replaces the
/// content between them (inclusive). Otherwise appends the new section.
pub fn replace_markdown_section(
    existing: &str,
    begin_marker: &str,
    end_marker: &str,
    new_section: &str,
) -> String {
    if let (Some(begin), Some(end_start)) = (existing.find(begin_marker), existing.find(end_marker))
        && begin < end_start
    {
        let end = end_start + end_marker.len();
        let end = if existing[end..].starts_with('\n') {
            end + 1
        } else {
            end
        };
        let mut result = existing[..begin].to_string();
        result.push_str(new_section);
        result.push_str(&existing[end..]);
        return result;
    }

    // Append at end
    let mut result = existing.to_string();
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    if !result.is_empty() {
        result.push('\n');
    }
    result.push_str(new_section);
    result
}

// ── Gitignore utilities ─────────────────────────────────────────────

/// Returns `true` if the gitignore pattern covers `.lory/index.db`.
///
/// Recognises the exact entry as well as broader patterns that subsume it:
/// `.lory/`, `.lory`, `.lory/*`, `.lory/**`, and `*.db`.
pub fn covers_lory_index_db(pattern: &str) -> bool {
    matches!(
        pattern,
        ".lory/index.db" | ".lory/" | ".lory" | ".lory/*" | "*.db" | ".lory/**"
    )
}

/// Check if a gitignore entry is already covered by existing content.
pub fn is_gitignore_covered(existing_content: &str, entry: &str) -> bool {
    existing_content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == entry || covers_lory_index_db(trimmed)
    })
}

// ── Tests ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_custom_trailer ────────────────────────────────────────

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

    // ── build_manifest_json ─────────────────────────────────────────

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
        let a = build_manifest_json(&BTreeMap::new());
        let b = build_manifest_json(&BTreeMap::new());
        assert_eq!(a, b);
    }

    // ── covers_lory_index_db ────────────────────────────────────────

    #[test]
    fn covers_lory_index_db_exact() {
        assert!(covers_lory_index_db(".lory/index.db"));
    }

    #[test]
    fn covers_lory_index_db_directory() {
        assert!(covers_lory_index_db(".lory/"));
    }

    #[test]
    fn covers_lory_index_db_star() {
        assert!(covers_lory_index_db(".lory/*"));
    }

    #[test]
    fn covers_lory_index_db_bare() {
        assert!(covers_lory_index_db(".lory"));
    }

    #[test]
    fn covers_lory_index_db_glob_db() {
        assert!(covers_lory_index_db("*.db"));
    }

    #[test]
    fn covers_lory_index_db_recursive() {
        assert!(covers_lory_index_db(".lory/**"));
    }

    #[test]
    fn covers_lory_index_db_unrelated() {
        assert!(!covers_lory_index_db("target/"));
    }

    // ── replace_markdown_section ────────────────────────────────────

    #[test]
    fn replace_existing_section() {
        let existing = "# Title\n<!-- begin -->\nold content\n<!-- end -->\n# Footer\n";
        let result = replace_markdown_section(existing, "<!-- begin -->", "<!-- end -->", "new\n");
        assert_eq!(result, "# Title\nnew\n# Footer\n");
    }

    #[test]
    fn append_when_no_markers() {
        let existing = "# Title\n";
        let result =
            replace_markdown_section(existing, "<!-- begin -->", "<!-- end -->", "new section\n");
        assert_eq!(result, "# Title\n\nnew section\n");
    }

    #[test]
    fn create_from_empty() {
        let result = replace_markdown_section("", "<!-- begin -->", "<!-- end -->", "new\n");
        assert_eq!(result, "new\n");
    }

    // ── parse_custom_trailers_from_json ─────────────────────────────

    #[test]
    fn parse_custom_trailers_from_valid_json() {
        let json = r#"{"custom_trailers": {"Priority": "low|medium|high"}}"#;
        let result = parse_custom_trailers_from_json(json);
        assert_eq!(result.get("Priority").unwrap(), "low|medium|high");
    }

    #[test]
    fn parse_custom_trailers_from_invalid_json() {
        assert!(parse_custom_trailers_from_json("not json").is_empty());
    }
}
