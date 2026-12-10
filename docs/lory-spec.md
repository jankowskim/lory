# Lory — Technical Specification

> A structured knowledge protocol and CLI/MCP tool that repurposes git commit messages
> as decision records for AI coding agents.
>
> Based on: "Lore: Repurposing Git Commit Messages as a Structured Knowledge Protocol
> for AI Coding Agents" (Stetsenko, 2026)

---

## Table of Contents

1. [Project Overview](#1-project-overview)
2. [Architecture](#2-architecture)
3. [Data Models](#3-data-models)
4. [Layer A: Git Trailer Protocol](#4-layer-a-git-trailer-protocol)
5. [Layer B: Local Index](#5-layer-b-local-index)
6. [Layer C: Backfill Engine](#6-layer-c-backfill-engine)
7. [Layer D: Agent Adapter](#7-layer-d-agent-adapter)
8. [CLI Interface](#8-cli-interface)
9. [MCP Server Interface](#9-mcp-server-interface)
10. [Stale Detection Algorithm](#10-stale-detection-algorithm)
11. [Relevance Scoring](#11-relevance-scoring)
12. [Configuration](#12-configuration)
13. [AGENTS.md Integration](#13-agentsmd-integration)

---

## 1. Project Overview

### 1.1 Problem Statement

Every git commit captures a code diff but discards the reasoning behind it — the constraints,
rejected alternatives, and forward-looking context that shaped the decision. This discarded
reasoning (the "Decision Shadow") compounds over time, producing codebases where structural
rationale is lost. AI coding agents are both accelerating this loss (by producing commits
without decision context) and suffering from it (by lacking the context needed to make
informed modifications).

### 1.2 Solution

Lory is a Rust-based CLI tool and optional MCP server that:

- **Reads** structured decision context from git commit trailers and git notes
- **Indexes** this context in a local SQLite database for fast, path-scoped queries
- **Writes** Lory-enriched commits with structured trailers
- **Backfills** existing repositories by analyzing historical commits with LLM assistance
- **Detects** stale assumptions and outdated constraints
- **Serves** decision context to AI agents via CLI or MCP protocol

### 1.3 Design Principles

1. **Zero infrastructure**: Works with git alone. No servers, no cloud, no accounts.
2. **Graceful degradation**: Best experience with CLI/MCP → fallback via `git log --trailer=` → no worse than today.
3. **Agent-first, human-readable**: Optimized for machine consumption but always inspectable by humans.
4. **Additive and non-destructive**: Never rewrites git history. Backfill uses git notes.
5. **Context-budget-aware**: All output can be constrained to a token budget.

### 1.4 Technology Stack

| Component | Technology | Rationale |
|-----------|-----------|-----------|
| Language | Rust (MSRV 1.89+, 2024 edition) | Single binary, no runtime, fast git operations |
| Git access | `git2` (libgit2) | Direct repo access without shelling out |
| Database | `rusqlite` (SQLite) | Zero-config embedded DB, single file |
| CLI framework | `clap` v4 | Derive-based, shell completions, rich help |
| Serialization | `serde` + `serde_json` | Standard Rust serialization |
| MCP server | `rmcp` + `tokio` | Rust MCP SDK with async runtime |
| MCP protocol | `rmcp` | Rust MCP SDK |
| HTTP client | `reqwest` | For LLM API calls (backfill) |
| Date/time | `jiff` | Timestamp handling (UTC only, no tz database) |
| Logging | `tracing` | Structured logging with spans |
| Testing | built-in + `tempfile` + `assert_cmd` | Unit + integration + CLI tests |

---

## 2. Architecture

### 2.1 Crate Structure

```
lory/
├── Cargo.toml              # Workspace root
├── crates/
│   ├── lory-core/          # Library crate — all business logic
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── atom.rs         # LoryAtom data model
│   │       ├── trailer.rs      # Trailer parsing and formatting
│   │       ├── git/
│   │       │   ├── mod.rs
│   │       │   ├── parser.rs   # Read commits, trailers, notes, diffs
│   │       │   └── writer.rs   # Create commits, write notes
│   │       ├── index/
│   │       │   ├── mod.rs
│   │       │   ├── store.rs    # SQLite schema and operations
│   │       │   └── sync.rs     # Incremental index updates
│   │       ├── query/
│   │       │   ├── mod.rs
│   │       │   ├── engine.rs   # Path-scoped queries
│   │       │   ├── scoring.rs  # Relevance scoring algorithm
│   │       │   ├── budget.rs   # Token budget management
│   │       │   └── compact.rs  # Query compaction (summary generation)
│   │       ├── author/
│   │       │   ├── mod.rs
│   │       │   ├── builder.rs  # Commit message builder
│   │       │   ├── commit.rs   # Commit execution
│   │       │   └── validator.rs # Commit validation
│   │       ├── review/
│   │       │   ├── mod.rs      # ReviewReport, ReviewFinding, ReviewSeverity
│   │       │   └── checker.rs  # Diff review engine — keyword matching
│   │       ├── stale/
│   │       │   ├── mod.rs
│   │       │   └── detector.rs # Stale detection heuristics
│   │       ├── backfill/
│   │       │   ├── mod.rs
│   │       │   ├── engine.rs   # Orchestration
│   │       │   ├── llm.rs      # LLM API abstraction
│   │       │   └── prompt.rs   # Prompt templates
│   │       ├── config.rs       # Configuration loading
│   │       ├── date.rs         # Date parsing utilities
│   │       ├── init.rs         # Initialization logic, manifest/vocabulary
│   │       ├── output.rs       # Output formatting and sanitization
│   │       ├── preflight.rs    # Pre-PR check orchestration
│   │       └── text.rs         # Text utilities (keyword extraction)
│   │
│   ├── lory-cli/           # CLI binary
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs
│   │       └── commands/
│   │           ├── mod.rs
│   │           ├── context.rs
│   │           ├── constraints.rs
│   │           ├── rejected.rs
│   │           ├── directives.rs
│   │           ├── coverage.rs
│   │           ├── stale.rs
│   │           ├── review.rs
│   │           ├── commit.rs
│   │           ├── validate.rs
│   │           ├── backfill.rs
│   │           ├── doctor.rs
│   │           ├── completions.rs
│   │           ├── export.rs
│   │           ├── preflight.rs
│   │           ├── format/      # Output formatters (atoms, constraints, etc.)
│   │           └── init.rs
│   │
│   └── lory-mcp/           # MCP server binary
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs
│           └── tools/
│               ├── mod.rs
│               ├── query.rs     # lory_context, lory_constraints, etc.
│               ├── analysis.rs  # lory_stale, lory_coverage
│               ├── review.rs    # lory_review
│               └── author.rs    # lory_commit, lory_validate
│
├── crates/lory-cli/tests/   # CLI integration tests
│   ├── fixtures/            # Test repos with known lory
│   └── cli_tests.rs
│
├── crates/lory-mcp/tests/   # MCP integration tests
│   └── mcp_tests.rs
│
└── docs/
    ├── lory-spec.md         # This document
    ├── lory-usage-guide.md  # Usage scenarios, benefits, evaluation framework
    ├── PROTOCOL.md          # Trailer format reference
    └── AGENT_GUIDE.md       # Guide for agent developers
```

### 2.2 Dependency Flow

```
lory-cli ──→ lory-core ──→ git2, rusqlite, serde, jiff, reqwest
lory-mcp ──→ lory-core ──→ (same)
             + rmcp, tokio
```

Both binaries are thin adapters over `lory-core`. All business logic lives in the library crate.

#### TLS Dependencies

lory uses two separate TLS stacks for different transport layers:

- **SSH (git push/fetch via `git2`)** -- uses the system OpenSSL/LibreSSL via `libgit2-sys`.
- **HTTPS (LLM API calls via `reqwest`)** -- uses bundled `rustls` (no OpenSSL dependency).

This split is intentional: `reqwest` is configured with `default-features = false` and
`features = ["rustls-tls"]` to avoid pulling in a second native crypto library (e.g., `ring`
via `quinn`/`hyper`). The result is a smaller dependency tree with no duplicate crypto backends.

---

## 3. Data Models

### 3.1 LoryAtom

The fundamental unit of institutional knowledge. Every query, index operation, and output
revolves around this struct.

```rust
use jiff::Timestamp;
use std::path::PathBuf;
use serde::{Serialize, Deserialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoryAtom {
    /// Full git commit hash
    pub commit_hash: String,

    /// Commit timestamp
    pub timestamp: Timestamp,

    /// Author name and email
    pub author: Author,

    /// Files changed in this commit
    pub files_changed: Vec<PathBuf>,

    /// First line of commit message — the intent (WHY, not WHAT)
    pub intent: String,

    /// Full commit message body (between subject and trailers)
    pub body: Option<String>,

    /// Active constraints that shaped this decision
    pub constraints: Vec<String>,

    /// Alternatives considered and rejected, with reasons
    pub rejected: Vec<Rejection>,

    /// Author's confidence assessment
    pub confidence: Option<Confidence>,

    /// Blast radius assessment
    pub scope_risk: Option<ScopeRisk>,

    /// How easily this change can be undone
    pub reversibility: Option<Reversibility>,

    /// Forward-looking instructions for future modifiers
    pub directives: Vec<String>,

    /// What was verified and how
    pub tested: Vec<String>,

    /// What was NOT verified and why
    pub not_tested: Vec<String>,

    /// Related commits with relationship kind
    pub related: Vec<Relationship>,  // { commit_hash, kind: RelatesTo|Supersedes|Contradicts|Duplicates }

    /// Custom/extension trailers (key-value pairs)
    pub extensions: Vec<(String, String)>,

    /// Where this atom was sourced from
    pub source: AtomSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Author {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rejection {
    pub alternative: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum ScopeRisk {
    Narrow,
    Moderate,
    Wide,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum Reversibility {
    Clean,
    MigrationNeeded,
    Irreversible,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum AtomSource {
    /// Parsed from git commit trailers
    Trailer,
    /// Parsed from git notes
    GitNote,
    /// Generated by backfill engine
    Backfilled,
}
```

### 3.2 Rejection Format

The `Rejected:` trailer uses a pipe-delimited format:

```
Rejected: <alternative> | <reason>
```

Examples:
```
Rejected: Extend token TTL to 24h | security policy violation
Rejected: Background refresh on timer | race condition with concurrent requests
```

Parsing rule: split on first ` | `. If no pipe found, the entire string is the alternative
and the reason is empty.

---

## 4. Layer A: Git Trailer Protocol

### 4.1 Trailer Vocabulary

| Trailer Key | Value Format | Semantics |
|------------|-------------|-----------|
| `Constraint:` | Free text | Rules that shaped this decision and may still be active |
| `Rejected:` | `<alt> \| <reason>` | Alternatives evaluated and dismissed |
| `Confidence:` | `low` / `medium` / `high` | Author's confidence in this approach |
| `Scope-risk:` | `narrow` / `moderate` / `wide` | Blast radius of this change |
| `Reversibility:` | `clean` / `migration-needed` / `irreversible` | How easily undone |
| `Directive:` | Free text | Forward-looking instructions for future modifiers |
| `Tested:` | Free text | What was verified and how |
| `Not-tested:` | Free text | What was NOT verified and why |
| `Related:` | Commit hash (short or full) | Reference to related commits |
| `Supersedes:` | Commit hash (short or full) | This commit replaces the referenced commit's decisions |
| `Contradicts:` | Commit hash (short or full) | This commit intentionally contradicts the referenced commit |
| `Duplicates:` | Commit hash (short or full) | This commit duplicates work in the referenced commit |

### 4.2 Commit Message Format

```
<intent line — WHY this change was made>

<optional body — narrative context, background>

Constraint: <constraint text>
Constraint: <another constraint>
Rejected: <alternative> | <reason>
Confidence: <level>
Scope-risk: <level>
Reversibility: <level>
Directive: <instruction for future modifiers>
Tested: <what was verified>
Not-tested: <what was not verified>
Related: <commit hash>
Supersedes: <commit hash>
```

### 4.3 Parsing Rules

1. Trailers are key-value pairs at the end of a commit message, separated from the body by a blank line.
2. A trailer line matches the pattern: `^([A-Za-z-]+): (.+)$`
3. Multiple trailers with the same key are collected into a list.
4. Unknown trailer keys are stored in `extensions` and preserved on round-trip.
5. Git's native `git interpret-trailers` and `git log --trailer=` work with this format.
6. Git notes are parsed with the same trailer format — the note body is treated as if it were appended to the commit message.

---

## 5. Layer B: Local Index

### 5.1 SQLite Schema

```sql
-- Core atoms table
CREATE TABLE IF NOT EXISTS atoms (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    commit_hash     TEXT NOT NULL UNIQUE,
    timestamp       TEXT NOT NULL,  -- ISO 8601
    author_name     TEXT NOT NULL,
    author_email    TEXT NOT NULL,
    intent          TEXT NOT NULL,
    body            TEXT,
    confidence      TEXT,           -- NULL, 'low', 'medium', 'high'
    scope_risk      TEXT,           -- NULL, 'narrow', 'moderate', 'wide'
    reversibility   TEXT,           -- NULL, 'clean', 'migration-needed', 'irreversible'
    source          TEXT NOT NULL DEFAULT 'trailer',  -- 'trailer', 'git_note', 'backfilled'
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Files changed per atom (for path-scoped queries)
CREATE TABLE IF NOT EXISTS atom_files (
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    file_path   TEXT NOT NULL,
    PRIMARY KEY (atom_id, file_path)
);
CREATE INDEX IF NOT EXISTS idx_atom_files_path ON atom_files(file_path);

-- Constraints
CREATE TABLE IF NOT EXISTS constraints (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content     TEXT NOT NULL,
    content_hash TEXT
);

-- Rejections
CREATE TABLE IF NOT EXISTS rejections (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    alternative TEXT NOT NULL,
    reason      TEXT NOT NULL DEFAULT '',
    content_hash TEXT
);

-- Directives
CREATE TABLE IF NOT EXISTS directives (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content     TEXT NOT NULL,
    content_hash TEXT
);

-- Tested / Not-tested
CREATE TABLE IF NOT EXISTS test_records (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    content     TEXT NOT NULL,
    is_tested   BOOLEAN NOT NULL  -- true = tested, false = not-tested
);

-- Related commit references
CREATE TABLE IF NOT EXISTS related_commits (
    atom_id         INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    related_hash    TEXT NOT NULL,
    kind            TEXT NOT NULL DEFAULT 'relates-to',
    PRIMARY KEY (atom_id, related_hash)
);

-- Extension trailers (custom keys)
CREATE TABLE IF NOT EXISTS extensions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    atom_id     INTEGER NOT NULL REFERENCES atoms(id) ON DELETE CASCADE,
    key         TEXT NOT NULL,
    value       TEXT NOT NULL
);

-- Sync metadata
CREATE TABLE IF NOT EXISTS sync_state (
    id              INTEGER PRIMARY KEY CHECK (id = 1),  -- singleton
    last_commit     TEXT NOT NULL,      -- hash of last indexed commit
    last_sync       TEXT NOT NULL,      -- ISO 8601 timestamp
    total_atoms     INTEGER NOT NULL DEFAULT 0
);
```

### 5.2 Index Lifecycle

1. **Auto-init**: On first `lory` command in a repo, check for `.lory/index.db`. If absent, create it and run full history scan. With `[index] auto_init = false` (Section 12.3), commands that read the index fail with an error telling the user to run `lory init` instead, as long as `lory init` has not completed a scan. `--no-index` still works. `lory backfill` never creates the index; it refreshes an existing one after writing notes, following `auto_init` and `auto_sync` as a query does.
2. **Incremental sync**: On subsequent runs (unless `[index] auto_sync = false`, Section 12.3), and in the MCP server before every tool call that reads the index, read `sync_state.last_commit`, index the commits HEAD reaches but `last_commit` does not, and delete the atoms of commits `last_commit` reaches but HEAD does not. The second set is non-empty after an amend, rebase, reset or branch switch. The index therefore always holds exactly the atoms of HEAD's history, the same set `--no-index` scans. If `last_commit` no longer exists (garbage collected), rebuild from scratch.
3. **Rebuild**: `lory init --rebuild` drops and recreates the index from scratch. `lory init` without `--rebuild` also rescans HEAD's history and drops atoms it does not reach. Indexes written before sync version 1 (`PRAGMA user_version`) only ever added atoms; they are rebuilt once automatically.
4. **Notes integration**: After indexing commit trailers, also scan `refs/notes/lory` for git notes and merge them (source = `git_note`). `sync_state.notes_commit` records the commit `refs/notes/lory` pointed to (empty when the ref did not exist). Writing a note moves that ref even though HEAD stays put, which is what `lory backfill` does, so incremental sync also runs when only the notes ref moved. It compares the two notes trees per annotated commit and reads every commit of HEAD's history whose note was added, changed or removed again, so the index matches `--no-index` after notes change too. A commit that lost its note and has no trailers drops out. If the recorded notes commit no longer exists, or `notes_commit` is NULL because a lory from before this rule wrote the row, the index is rebuilt.

### 5.3 Path-Scoped Queries

The key performance feature. To answer "what constraints apply to `src/auth/`":

```sql
SELECT DISTINCT c.content, a.commit_hash, a.timestamp, a.confidence
FROM constraints c
JOIN atoms a ON c.atom_id = a.id
JOIN atom_files af ON a.id = af.atom_id
WHERE af.file_path LIKE 'src/auth/%'
ORDER BY a.timestamp DESC;
```

This is O(index size) not O(git history), which matters for large repos.

---

## 6. Layer C: Backfill Engine

### 6.1 Purpose

Make Lory useful in existing repositories by analyzing historical commits and generating
structured annotations stored as git notes.

### 6.2 Workflow

```
lory backfill [--range <range>] [--limit <n>] [--dry-run] [--model <model>] [--provider <provider>]
```

1. Walk commits matching the filter criteria.
2. For each commit, extract: diff, original message, file list.
3. Send to LLM with a structured prompt requesting Lory trailers.
4. Parse LLM response into a `LoryAtom`.
5. Store as git note on the commit (`refs/notes/lory`).
6. Update the index.

### 6.3 LLM Prompt Template

The actual template used is `BACKFILL_PROMPT_TEMPLATE` in
`crates/lory-core/src/backfill/prompt.rs`. User-controlled content (commit
messages, diffs, author names) is wrapped in XML delimiter tags to mitigate
prompt injection. Before insertion, all user content is XML-escaped via
`xml_escape()` (replacing `&`, `<`, `>`) so that user text cannot break out of
its enclosing XML tags.

```
You are analyzing a historical git commit to extract decision context.

<commit_metadata>
COMMIT: {commit_hash}
DATE: {timestamp}
AUTHOR: {author}
</commit_metadata>

<commit_message>
{original_message}
</commit_message>

<diff>
{diff}
</diff>

Extract structured decision context from this commit. For each field, only include
it if there is genuine evidence in the diff or message. Do not fabricate.

Respond in exactly this format (omit fields with no evidence):

Constraint: <rule that shaped this change>
Rejected: <alternative considered> | <why it was rejected>
Confidence: <low|medium|high>
Scope-risk: <narrow|moderate|wide>
Reversibility: <clean|migration-needed|irreversible>
Directive: <warning or instruction for future modifiers>
Tested: <what was verified>
Not-tested: <what was not verified>
```

### 6.4 Rate Limiting and Cost Control

- Default batch size: 10 commits per run.
- `--limit <n>` to cap total commits processed.
- `--dry-run` shows what would be annotated without calling the LLM.
- Estimated tokens per commit: ~2000 input + ~500 output.
- Progress bar with estimated cost display.

---

## 7. Layer D: Agent Adapter

### 7.1 Auto-Discovery

When a Lory-enabled repo is entered, agents can discover the tool through:

1. **`.lory/manifest.json`** — created by `lory init`:

```json
{
  "version": "1.0.0",
  "tool": "lory",
  "description": "Institutional knowledge protocol for this repository",
  "commands": {
    "context": "lory context <path> — full decision context for a code region",
    "constraints": "lory constraints <path> — active constraints",
    "rejected": "lory rejected <path> — previously rejected alternatives",
    "directives": "lory directives <path> — forward-looking warnings",
    "coverage": "lory coverage [path] — knowledge coverage map",
    "stale": "lory stale [--older-than-days <days>] — flag outdated assumptions",
    "commit": "lory commit --from-json <json> — create lory-enriched commit",
    "validate": "lory validate [--count <n>] — check recent commits",
    "review": "lory review [--base <ref>|--staged] — check changes against decision context",
    "export": "lory export [paths] [--since <date>] [--trailer-type <type>] — export decision context",
    "preflight": "lory preflight [--strict] — combined pre-PR check (validate+stale+coverage+review)"
  },
  "trailer_vocabulary": {
    "Constraint": "Rules that shaped a decision",
    "Rejected": "Alternatives dismissed (format: alt | reason)",
    "Confidence": "low / medium / high",
    "Scope-risk": "narrow / moderate / wide",
    "Reversibility": "clean / migration-needed / irreversible",
    "Directive": "Instructions for future modifiers",
    "Tested": "What was verified",
    "Not-tested": "What was not verified",
    "Related": "Related commit hash",
    "Supersedes": "Commit hash this decision replaces",
    "Contradicts": "Commit hash this decision intentionally contradicts",
    "Duplicates": "Commit hash this decision duplicates"
  },
  "custom_trailers": {}
}
```

2. **`lory --help`** — standard CLI help output, parseable by any agent.

### 7.2 Token-Budget-Aware Output

All query commands accept `--max-tokens <n>`:

```
lory context src/auth/ --max-tokens 2000
```

The budget algorithm:
1. Retrieve all matching atoms.
2. Score each by relevance (see §11).
3. Sort by score descending.
4. Estimate token count per atom (~4 chars per token).
5. Include atoms until budget is exhausted.
6. If budget allows, append a summary of omitted atoms.

Commands that render first and trim afterwards (`constraints`, `rejected`,
`directives`, `coverage`, `review`) cut human and compact output at a line
boundary and append `... (output truncated to fit token budget)`. JSON is
never cut as text. Trailing list entries are dropped until it fits, and a
`truncated` object reports `{"<list>": {"shown": n, "total": m}}` for every
shortened list. `review` gives findings the budget before `changed_files`.

### 7.3 Agent Output Formats

```
lory context src/auth/ --format human    # default: readable text
lory context src/auth/ --format json     # structured JSON
lory context src/auth/ --format compact  # minimal, high-density text
```

The `compact` format is optimized for agent context windows:

```
[2024-03-15 a1b2c3d] Prevent silent session drops
  C: Auth service does not support token introspection
  C: Must not add latency to non-expired-token paths
  R: Extend token TTL to 24h → security policy violation
  R: Background refresh on timer → race condition
  D: Error handling intentionally broad (all 4xx) — verify upstream before narrowing
  confidence=high scope-risk=narrow reversibility=clean
```

---

## 8. CLI Interface

### 8.1 Command Reference

```
lory — Institutional knowledge from git history

USAGE:
    lory <COMMAND>

COMMANDS:
    init          Initialize lory in a repository
    context       Full lory summary for a code region
    constraints   Active constraints for a path
    rejected      Previously rejected alternatives
    directives    Forward-looking warnings
    coverage      Knowledge coverage map
    stale         Flag outdated assumptions
    review        Check changes against decision context
    commit        Create a lory-enriched commit
    validate      Check recent commits for lory format
    backfill      Annotate historical commits with LLM
    export        Export decision context as JSONL or text
    preflight     Combined pre-PR check (validate+stale+coverage+review)
    doctor        Check health of the lory installation
    completions   Generate shell completions (bash, zsh, fish)
    help          Show help

GLOBAL OPTIONS:
    --no-index              Skip index, query git directly (slower)
    --quiet                 Suppress non-essential output (currently only affects `init`)
NOTE: --format and --max-tokens are per-command options (see individual command docs).
```

### 8.2 Key Command Details

#### `lory init`

```
lory init [--rebuild] [--custom-trailer "Key: description"] [--cursorrules]

Creates .lory/ directory, builds index from git history, writes manifest.json.
If --rebuild is passed, drops existing index and rebuilds from scratch.
Adds .lory/index.db to .gitignore automatically.
Generates CLAUDE.md with self-contained lory instructions for Claude Code integration.

--custom-trailer    Add a custom trailer to manifest.json (format: "Key: description").
                    May be specified multiple times.
--cursorrules       Generate a .cursorrules snippet for Cursor integration.
                    The snippet is wrapped in `# lory:begin` / `# lory:end`
                    markers for idempotent updates.
```

#### `lory context <paths...>`

```
lory context <paths...> [--max-tokens <N>] [--since <date>] [--format <F>]

Aggregates all lory atoms touching the given path.
Atoms are scored by relevance and trimmed to token budget.
Returns: constraints, rejections, directives, test records, metadata.
```

#### `lory commit`

```
lory commit [--from-json <json>] [--interactive]

--interactive: Prompts for each trailer field.
--from-json:   Accepts a JSON LoryAtom and creates a git commit.

The JSON input format:
{
  "intent": "Prevent silent session drops during long-running operations",
  "body": "The auth service returns inconsistent status codes...",
  "constraints": ["Auth service does not support token introspection"],
  "rejected": [{"alternative": "Extend TTL to 24h", "reason": "security policy"}],
  "confidence": "high",
  "scope_risk": "narrow",
  "reversibility": "clean",
  "directives": ["Error handling is intentionally broad..."],
  "tested": ["Single expired token refresh (unit)"],
  "not_tested": ["Auth service cold-start > 500ms behavior"]
}
```

#### `lory stale`

```
lory stale [<paths...>] [--older-than-days <days>] [--threshold <0.0-1.0>] [--format <F>]

Default --threshold: 0.5. Only atoms with constraints, rejections, or
directives are evaluated (atoms without decision content are skipped).

Heuristics applied (see §10 for details):
1. Time-based: constraints older than threshold
2. Contradiction: rejected alternatives later implemented
3. Drift: code changed significantly since constraint was written
```

#### `lory review`

```
lory review [--base <ref>] [--staged] [--strict] [--format <F>] [--max-tokens <N>]

Check a diff against the decision context index and report findings:
- Constraint violations: diff adds code that contradicts a known constraint
- Rejection re-implementations: diff re-implements a previously rejected approach
- Directive warnings: directives that apply to modified files

Records from the commits under review (those HEAD reaches and <ref> does not)
are skipped: they belong to the change itself, so a commit's own Constraint:,
Rejected: and Directive: trailers never count against it.

--base <ref>    Compare HEAD against this ref (default: auto-detect merge base
                with main/master, trying local then origin/remote)
--staged        Review only staged changes (index vs HEAD). Mutually exclusive
                with --base.
--strict        Exit code 1 on warnings too, not just violations.

Exit codes:
  0 — no violations (warnings may be present unless --strict)
  1 — violations found (or warnings with --strict)
  2 — unexpected error (e.g., index corruption, I/O failure)

Matching algorithm:
  Uses keyword extraction and overlap scoring (same approach as stale
  contradiction detection). Keywords are extracted from constraint/rejection
  text (words >= 4 chars, stop words removed). Overlap is computed against
  the added lines in the diff.

  Thresholds:
  - Constraints: flag when >= 40% of keywords match (lower = more sensitive)
  - Rejections: flag when >= 50% of keywords match
  - Minimum 2 extractable keywords required to attempt matching
  - Stale constraints are still checked but annotated in the explanation

Finding cap:
  At most 50 findings are listed: violations first, then by score, with
  deterministic tiebreaks. violation_count, warning_count and
  total_findings count every finding, including those past the cap. When
  findings were dropped, human output says "Review: 50 of N findings shown"
  and ends with "... M more findings not shown", compact output appends
  "(showing 50 of N)", and JSON reports
  "truncated": {"findings": {"shown": 50, "total": N}}.

Designed for CI enforcement: drop `lory review --base main` in GitHub Actions
and every PR is automatically checked against the decision context.
```

---

## 9. MCP Server Interface

### 9.1 Server Configuration

The MCP server runs as a subprocess using stdio transport only:

```
lory-mcp --transport stdio     # for Claude Code, Cursor, etc.
```

### 9.2 Tool Definitions

```json
[
  {
    "name": "lory_context",
    "description": "Get the full decision context (constraints, rejected alternatives, directives) for a code path. Call this BEFORE modifying any file to understand why the code looks the way it does.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string", "description": "File or directory path relative to repo root" },
        "max_tokens": { "type": "integer", "description": "Maximum output tokens (default: 4000, max: 32000)" },
        "since": { "type": "string", "description": "Only include atoms after this ISO date" }
      },
      "required": ["path"]
    }
  },
  {
    "name": "lory_constraints",
    "description": "Get only active constraints for a path. Use before planning changes to understand what rules apply.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string" },
        "include_stale": { "type": "boolean", "default": false },
        "since": { "type": "string", "description": "Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')" }
      },
      "required": ["path"]
    }
  },
  {
    "name": "lory_rejected",
    "description": "Get previously rejected alternatives for a path with reasons. Use to avoid re-exploring dead ends.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string" },
        "keyword": { "type": "string", "description": "Filter rejections by keyword" },
        "since": { "type": "string", "description": "Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')" }
      },
      "required": ["path"]
    }
  },
  {
    "name": "lory_directives",
    "description": "Get forward-looking warnings and instructions left by previous authors for anyone modifying this code.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string" },
        "since": { "type": "string", "description": "Only include records after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')" }
      },
      "required": ["path"]
    }
  },
  {
    "name": "lory_stale",
    "description": "Find constraints and assumptions that may be outdated. Use for knowledge hygiene. Whole-repo scans limited to 1,000 atoms; specify path to narrow scope.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string" },
        "older_than_days": { "type": "integer", "default": 180 }
      }
    }
  },
  {
    "name": "lory_coverage",
    "description": "Show which files/directories have rich decision context and where knowledge gaps exist.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string" }
      }
    }
  },
  {
    "name": "lory_commit",
    "description": "Create a lory-enriched git commit. Pass the structured decision context as JSON. The tool formats it into proper git trailers and creates the commit.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "intent": { "type": "string", "description": "WHY this change was made (first line)" },
        "body": { "type": "string" },
        "constraints": { "type": "array", "items": { "type": "string" } },
        "rejected": { "type": "array", "items": {
          "type": "object",
          "properties": {
            "alternative": { "type": "string" },
            "reason": { "type": "string" }
          }
        }},
        "confidence": { "type": "string", "enum": ["low", "medium", "high"] },
        "scope_risk": { "type": "string", "enum": ["narrow", "moderate", "wide"] },
        "reversibility": { "type": "string", "enum": ["clean", "migration-needed", "irreversible"] },
        "directives": { "type": "array", "items": { "type": "string" } },
        "tested": { "type": "array", "items": { "type": "string" } },
        "not_tested": { "type": "array", "items": { "type": "string" } },
        "files": { "type": "array", "items": { "type": "string" }, "description": "Specific files to commit (default: all staged files)" }
      },
      "required": ["intent"]
    }
  },
  {
    "name": "lory_validate",
    "description": "Check recent commits for proper lory format and quality. Reports missing fields and formatting issues.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "count": { "type": "integer", "default": 5 },
        "strict": { "type": "boolean", "default": false }
      }
    }
  },
  {
    "name": "lory_review",
    "description": "Check current changes against decision context. Reports constraint violations, re-implemented rejections, and relevant directives. Call AFTER making changes to verify you haven't violated known decisions.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "base": { "type": "string", "description": "Base ref to compare against (default: auto-detect merge base)" },
        "staged": { "type": "boolean", "description": "Review staged changes only (default: false)" }
      }
    }
  },
  {
    "name": "lory_preflight",
    "description": "Run the combined pre-PR quality gate: validate, stale, coverage, and review. Returns a structured pass/fail report. Call before opening a pull request.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "strict": { "type": "boolean", "description": "Enable strict mode — treat warnings as failures (default: false)" }
      }
    }
  },
  {
    "name": "lory_export",
    "description": "Export decision context as JSONL (one JSON object per line) or human-readable text. Useful for sharing context, archiving, or piping into external tools.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "path": { "type": "string", "description": "File or directory path relative to repo root (default: entire repo)" },
        "since": { "type": "string", "description": "Only include atoms after this date (e.g. 2024-01-15, yesterday, '2 weeks ago')" },
        "format": { "type": "string", "enum": ["json", "human", "compact"], "description": "Output format: 'json' for JSONL (default), 'human' for readable text, 'compact' for token-efficient output" }
      }
    }
  }
]
```

---

## 10. Stale Detection Algorithm

### 10.1 Heuristics

Atoms without decision content (no constraints, rejections, or directives) are skipped
entirely — there is nothing to go stale. This prevents false positives from pre-trailer
commits that would otherwise score high on code drift.

Each heuristic produces a staleness score between 0.0 and 1.0. The final staleness score
is the maximum of all individual scores.

#### Time-Based Staleness

```
score = min(1.0, days_since_commit / staleness_threshold_days)
```

Default threshold: 180 days. Configurable via `.lory/config.toml`.

#### Contradiction Detection

A constraint or rejection is contradicted if a newer commit implements an approach that was
previously rejected, or removes a condition that was listed as a constraint.

```
For each Rejected{alternative, reason} in atom A:
    For each newer atom B where B.timestamp > A.timestamp:
        If B.intent or B.body contains keywords from alternative:
            flag as CONTRADICTED
            score = 1.0
```

This is keyword-based in v1, with optional LLM-assisted semantic matching in future versions.

#### Code Drift

Measures how much the files referenced by a constraint have changed since the constraint
was written.

```
For each atom A:
    changed_lines = git_diff_stat(A.commit_hash, HEAD, A.files_changed)
    total_lines = sum(line_count(f) for f in A.files_changed)
    drift_ratio = changed_lines / total_lines
    score = min(1.0, drift_ratio / drift_threshold)
```

Default drift threshold: 0.7 (70% of lines changed). Configurable.

### 10.2 Output Format

```
⚠ STALE (0.85): Constraint from a1b2c3d (2024-01-15)
  "Auth service does not support token introspection"
  Reason: 87% of src/auth/interceptor.rs has changed since this constraint was written
  Recommendation: Verify if this constraint still applies

⚠ CONTRADICTED (1.00): Rejection from b2c3d4e (2024-02-20)
  "Background refresh on timer | race condition"
  Contradicted by: c3d4e5f (2024-09-10) "Implement background token refresh"
  Recommendation: Review whether the race condition was resolved
```

---

## 11. Relevance Scoring

When a query returns more atoms than fit the token budget, atoms are ranked by relevance.

### 11.1 Scoring Formula

```
relevance(atom, query_path) =
    recency_weight      * recency_score(atom)
  + scope_risk_weight   * scope_risk_score(atom)
  + confidence_weight   * confidence_score(atom)
  + path_distance_weight * path_distance_score(atom, query_path)
  + staleness_penalty   * (1.0 - staleness_score(atom))
```

### 11.2 Component Scores

| Component | Calculation | Weight (default) |
|-----------|-----------|---------|
| Recency | `1.0 - min(1.0, days_old / 365)` | 0.30 |
| Scope risk | narrow=0.3, moderate=0.6, wide=1.0 | 0.20 |
| Confidence | low=0.3, medium=0.6, high=1.0 | 0.10 |
| Path distance | exact=1.0, sibling(same parent)=0.85, ancestor=0.7, unrelated=0.3 | 0.25 |
| Staleness penalty | Inverted staleness score | 0.15 |

Weights are configurable in `.lory/config.toml`.

### 11.3 Path Distance

```
path_distance_score(atom, query_path):
    for file in atom.files_changed:
        if file starts_with query_path:    return 1.0   (exact match)
        if parent(file) == query_path:     return 0.85
        if query_path starts_with parent(file): return 0.7  (ancestor)
    return 0.3  (same repo, different area)
```

---

## 12. Configuration

### 12.1 File Location

`.lory/config.toml` in the repository root. This file is NOT created by `lory init`
and must be created manually if non-default settings are needed. When absent, all
defaults are used. All fields are optional — missing fields use defaults.

### 12.2 Default Configuration

```toml
[index]
auto_init = true          # Create index on first command
auto_sync = true          # Sync index before each query

[query]
default_max_tokens = 4000

[scoring]
recency_weight = 0.30
scope_risk_weight = 0.20
confidence_weight = 0.10
path_distance_weight = 0.25
staleness_penalty_weight = 0.15

[stale]
staleness_threshold_days = 180
drift_threshold = 0.70

[llm]
model = "claude-sonnet-4-6"
batch_size = 10
```

### 12.3 Field Reference

#### `[index]` — Index behavior

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `auto_init` | bool | `true` | Automatically create `.lory/index.db` on the first lory command. Set to `false` to require an explicit `lory init`: until it has completed a scan, commands that read the index exit with code 2 and an error saying to run `lory init`, and create nothing. The MCP server does not start then either. `--no-index` is unaffected. |
| `auto_sync` | bool | `true` | Bring the index up to date with HEAD and lory notes before each command that reads it (Section 5.2). Set to `false` to refresh it only with `lory init` or `lory init --rebuild`, for example periodically in very large repos. Queries then answer from the index as of the last `lory init`. The index is still built on first use, and an interrupted scan is still redone, unless `auto_init = false`. |

#### `[query]` — Query defaults

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `default_max_tokens` | integer | `4000` | Maximum output tokens for query results. Overridden by `--max-tokens` on the command line. Controls how much decision context is returned. Must be > 0 and <= 128,000. |

#### `[scoring]` — Relevance scoring weights

Controls how atoms are ranked when a query returns more results than the token budget
allows. Weights MUST sum to 1.0 (validated at config load time, tolerance ±0.01).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `recency_weight` | float | `0.30` | Newer atoms rank higher. Score: `1.0 - min(1.0, days_old / 365)`. |
| `scope_risk_weight` | float | `0.20` | Wide-impact atoms rank higher. narrow=0.3, moderate=0.6, wide=1.0. |
| `confidence_weight` | float | `0.10` | High-confidence atoms rank higher. low=0.3, medium=0.6, high=1.0. |
| `path_distance_weight` | float | `0.25` | Atoms closer to the queried path rank higher. Exact match=1.0, parent=0.85, ancestor=0.7, unrelated=0.3. |
| `staleness_penalty_weight` | float | `0.15` | Stale atoms are penalized. Score: `1.0 - staleness_score`. |

#### `[stale]` — Stale detection thresholds

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `staleness_threshold_days` | integer | `180` | Constraints older than this many days are flagged as potentially stale. Set higher for stable codebases, lower for fast-moving ones. |
| `drift_threshold` | float | `0.70` | Code drift ratio above which a constraint is flagged. 0.70 means "70% of the lines referenced by this constraint have changed since it was written." |

#### `[llm]` — LLM-assisted backfill

Backfill requires an API key in the environment: `ANTHROPIC_API_KEY` for Anthropic
models or `OPENAI_API_KEY` for OpenAI models. The key is never stored in the config
file, never logged, and never included in error messages.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `model` | string | `"claude-sonnet-4-6"` | LLM model for backfill. Model name is independent of provider selection — any model string is passed through to the chosen provider's API. Validated: 1-256 chars, no control characters. |
| `batch_size` | integer | `10` | Number of commits to process per `lory backfill` run. Use `--limit` on the CLI to override. Must be 1-500. |
| `api_version` | string | `null` | Anthropic API version header override (e.g., `"2023-06-01"`). Only alphanumeric, hyphens, and dots allowed. |
| `base_url` | string | `null` | Base URL override for LLM API requests. Must start with `https://` or be `http://localhost` (SSRF protection). |

**Note:** The LLM provider is set via the `--provider` CLI flag only (not configurable in the config file).

**Note:** `max_diff_lines` (default: 500) and `rate_limit_ms` (default: 500ms) are
currently hardcoded defaults in `BackfillConfig` and not yet configurable via config file.

**Cost estimation:** Each commit costs approximately 2,000 input tokens + 500 output
tokens. At typical API pricing, backfilling 100 commits costs roughly $0.10-0.50
depending on the model. Use `lory backfill --dry-run` to preview which commits
would be processed before incurring any cost.

---

## 13. AGENTS.md Integration

When `lory init` is run in a repository, it appends a clearly delimited section to
the existing `AGENTS.md` (or creates one if none exists). It also generates a
`CLAUDE.md` file with self-contained lory instructions, so Claude Code reads them
on session start. This section teaches any AI coding agent how to
use lory in that specific repository.

### 13.1 Design Principles

1. **Append, never overwrite.** Repos have their own AGENTS.md with project-specific
   conventions. Lory adds its section at the end, wrapped in clear markers.
2. **Minimal footprint.** Only include what an agent needs to *use* lory — not how
   lory is built, not its architecture, not its dependencies.
3. **Idempotent.** Running `lory init` twice must not duplicate the section. Detect
   the marker and skip if already present.

### 13.2 Appended Section Template

`lory init` appends the following block to `AGENTS.md`:

```markdown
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
```

### 13.3 Detection and Idempotency

`lory init` checks for the marker `<!-- lory:begin` in the existing `AGENTS.md`.
If found, the section between `<!-- lory:begin` and `<!-- lory:end -->` is replaced
with the current template (allowing updates when lory is upgraded). If not found,
the section is appended at the end of the file.

### 13.4 No AGENTS.md Exists

If the repository has no `AGENTS.md`, `lory init` creates one with only the lory
section. It does NOT generate generic project instructions — that is the project
owner's responsibility.

---

## Appendix B: Environment Variables

| Variable | Purpose | Used By |
|----------|---------|---------|
| `ANTHROPIC_API_KEY` | Anthropic API key for backfill | backfill engine |
| `OPENAI_API_KEY` | OpenAI API key for backfill | backfill engine |

**Note:** `LORY_NO_INDEX` and `LORY_FORMAT` are not currently implemented.
Use the CLI flags `--no-index` and `--format` respectively.

---

*End of specification.*
