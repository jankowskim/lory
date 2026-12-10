# Getting Started with Lory — Agent Developer Guide

The fastest way to enable lory in your project is `lory init`. This appends a
section to your `AGENTS.md` that teaches any AI coding agent how to use lory —
no MCP server, no configuration files, no background process required.

## Setup

```bash
lory init
```

This creates a `.lory/` directory (SQLite index + manifest) and appends a lory
section to `AGENTS.md` wrapped in `<!-- lory:begin -->` / `<!-- lory:end -->`
markers. It also generates a `CLAUDE.md` file with self-contained lory instructions, so
Claude Code reads them on session start. Running `lory init`
again updates the section in place (idempotent).

## What the AGENTS.md Section Looks Like

After running `lory init`, your `AGENTS.md` will contain:

```markdown
<!-- lory:begin -->
## Using Lory

This repository uses Lory for structured decision records.

### Quick Reference

lory context <path>        # Full decision context for a file/directory
lory constraints <path>    # Active constraints affecting this code
lory rejected <path>       # Previously rejected alternatives
lory directives <path>     # Forward-looking warnings from past authors
lory stale                 # Detect outdated assumptions
lory review --base main    # Check changes against decision context
lory validate --count 5    # Check recent commits for proper format
lory export [paths]        # Export decision context as JSONL or text
lory preflight             # Combined pre-PR check (validate+stale+coverage+review)

### Before Modifying Code

1. Run `lory context <path>` to understand why the code is shaped this way.
2. Run `lory rejected <path>` to avoid re-exploring dead ends.

### Commit Format

Every commit must explain WHY, not WHAT. Use Lory trailers:

    Prevent silent session drops during long-running LLM calls

    The backfill engine was silently dropping connections after 30s,
    causing partial annotations. Increased timeout and added retry logic.

    Constraint: Must not exceed API rate limits during retry
    Rejected: Global timeout increase | would mask other timeout bugs
    Confidence: high
    Scope-risk: narrow
    Reversibility: clean
    Directive: If adding new HTTP calls, inherit the retry config
    Tested: Unit tests with mock timeout, manual 60s backfill run
    Not-tested: Behavior under concurrent backfill sessions

### Critical Rules

- NEVER commit without trailers. Run `lory validate --count 1` to check.
- ALWAYS check `lory context` before modifying unfamiliar code.
- The first line of the commit message must explain WHY the change was made.
<!-- lory:end -->
```

## Agent Workflow

When an AI coding agent enters a lory-enabled repository, it should follow
this workflow:

1. **Read `AGENTS.md`** — learn the commit format and available lory commands.
2. **Before modifying code** — run `lory context <path>` to understand why the
   code looks the way it does, and `lory rejected <path>` to avoid re-exploring
   dead ends.
3. **When committing** — use `lory commit --from-json <json>` to create a
   Lory-enriched commit with structured trailers, or format trailers manually.
4. **After committing** — run `lory validate --count 1` to check format quality.
5. **Before pushing / in CI** — run `lory review --base main` to verify your
   changes don't violate known constraints or re-implement rejected approaches.

### Creating Commits

Use `lory commit --from-json` to create a Lory-enriched commit with structured
decision context. For human developers, use `lory commit --interactive` to be
prompted for each trailer field. See the
[Usage Guide](lory-usage-guide.md#1-usage-scenarios) for a full interactive
example with sample prompts and responses.

```bash
lory commit --from-json '{
  "intent": "Prevent silent session drops during long-running operations",
  "body": "The auth service returns inconsistent status codes on token refresh...",
  "constraints": [
    "Auth service does not support token introspection",
    "Must not add latency to non-expired-token paths"
  ],
  "rejected": [
    {"alternative": "Extend token TTL to 24h", "reason": "security policy violation"},
    {"alternative": "Background refresh on timer", "reason": "race condition with concurrent requests"}
  ],
  "confidence": "high",
  "scope_risk": "narrow",
  "reversibility": "clean",
  "directives": [
    "Error handling is intentionally broad (all 4xx) — verify upstream before narrowing"
  ],
  "tested": ["Single expired token refresh (unit)"],
  "not_tested": ["Auth service cold-start > 500ms behavior"]
}'
```

### Reviewing Changes

Run `lory review` before pushing to catch constraint violations early:

```bash
lory review --base main              # Compare against main branch
lory review --staged                 # Review only staged changes
lory review --base main --strict     # Fail on warnings too (directives)
lory review --base main --format json  # Structured output for CI parsing
```

`lory review` exits with code 0 on success, 1 when violations or issues are
found, or 2 on unexpected errors. It reports three types of findings:
- **Constraint violations** (exit 1): your diff contradicts a known constraint
- **Rejection re-implementations** (exit 1): your diff re-implements a previously rejected approach
- **Directive warnings** (exit 0, or exit 1 with `--strict`): directives that apply to files you modified

Only decisions recorded before your change count. Trailers in the commits being
reviewed describe the change itself and are not checked against it.

When `--base` is omitted, lory auto-detects the merge base with `main` or `master`.

### Exporting Decision Context

Use `lory export` to export decision context as JSONL (default) or human-readable
text. Useful for sharing context between repos, archiving, or piping into
external tools.

```bash
lory export                              # Export all atoms as JSONL
lory export src/auth/                    # Export atoms for a specific path
lory export --since 2024-01-01           # Only atoms after a date
lory export --since "2 weeks ago"        # Relative dates work too
lory export --trailer-type constraint    # Only atoms with constraints
lory export --trailer-type rejection     # Only atoms with rejections
lory export --trailer-type directive     # Only atoms with directives
lory export --format human               # Human-readable output instead of JSONL
lory export src/ lib/ --since yesterday  # Multiple paths, filtered by date
```

Flags:
- `--since <date>` — Only include atoms after this date (ISO date or relative like `yesterday`, `2 weeks ago`)
- `--trailer-type <type>` — Filter by trailer type: `constraint`, `rejection`, or `directive`
- `--format <fmt>` — Output format: `json` (default, JSONL), `human` (readable text), or `compact`

Each JSONL line is a complete atom object. Human format shows a summary line
per atom with indented trailers (C: constraint, R: rejection, D: directive).

### Pre-PR Preflight Check

Use `lory preflight` to run all checks in one command before opening a PR.
It runs validate, stale, coverage, and review and reports a pass/fail summary.
Each check runs independently — a failure in one does not prevent the others
from executing.

```bash
lory preflight                # Run all checks, human-readable output
lory preflight --strict       # Exit non-zero on any finding (for CI)
lory preflight --format json  # Structured JSON output for CI parsing
```

Flags:
- `--strict` — Exit with non-zero code on any finding (useful for CI gates)
- `--format <fmt>` — Output format: `human` (default) or `json`

The four checks performed:
1. **validate** — Checks last 10 commits for trailers (PASS if all have them, WARN otherwise)
2. **stale** — Detects stale atoms (PASS if none, WARN otherwise)
3. **coverage** — Reports whether any files have decision context (PASS if any files exist, WARN otherwise)
4. **review** — Checks staged changes (or branch diff) for constraint violations (PASS/FAIL)

Example output:

```
=== lory preflight ===

  [PASS] validate: 10/10 recent commits have trailers
  [PASS] stale: 0 stale atoms detected
  [WARN] coverage: 42% of files have decision context
  [PASS] review: 0 findings (0 violations)

  Overall: ISSUES FOUND (1 issue(s))
```

### Periodic Checks

- **Coverage gaps**: `lory coverage src/` — find files with little or no
  decision context.
- **Stale assumptions**: `lory stale` — flag constraints that may be outdated.
  When scanning large repos, results are limited to 1000 atoms; specify a path
  (e.g. `lory stale src/auth/`) to narrow scope.
- **Validation**: `lory validate` — check recent commits for Lory format quality.
- **Review**: `lory review --base main` — check current branch for decision context violations.

## Token Budget

All query commands accept `--max-tokens <N>` to limit output size. Lory scores
atoms by relevance, returns the highest-scoring ones first, and truncates at
the budget. Use this when context window space is limited:

```bash
lory context src/auth/ --max-tokens 2000
```

With `--format json` the output stays valid JSON at any budget. Instead of
cutting the text, lory drops trailing list entries and adds a `truncated`
field naming each shortened list:

```json
"truncated": { "rejected": { "shown": 46, "total": 234 } }
```

The field is absent when nothing was dropped. Counts such as
`violation_count` or `covered_files` always describe the full result.

`lory review` lists at most 50 findings, most severe first. When there are
more, `total_findings` and `truncated.findings` say so even without a token
budget, and the text formats print `showing 50 of N`.

## Output Formats

Three formats are available via `--format`:

| Format    | Flag              | Use case                          |
|-----------|-------------------|-----------------------------------|
| `human`   | `--format human`  | Default, readable text            |
| `json`    | `--format json`   | Structured data for parsing       |
| `compact` | `--format compact`| Minimal text for agent context    |

In JSON, `lory constraints`, `rejected` and `directives` print one object,
`{"path": "...", "constraints": [...]}` (the list is named after the command).
When nothing matches, the list is empty and the object stays the same.
`lory context` and `lory stale` print an array, `[]` when nothing matches.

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

## Advanced: MCP Server

For agents that support the [Model Context Protocol](https://modelcontextprotocol.io),
lory provides a dedicated MCP server with tool-based access. This is optional —
AGENTS.md covers the common case. The MCP server is useful when agents need:

- Token-budget-aware queries with structured JSON responses
- Programmatic tool invocation instead of shell commands
- Deeper integration (e.g., coverage maps, stale detection as tool calls)

### Claude Code

Add to your Claude Code MCP configuration (`.claude/settings.json` or project
settings):

```json
{
  "mcpServers": {
    "lory": {
      "command": "lory-mcp",
      "args": ["--transport", "stdio"]
    }
  }
}
```

This exposes the following MCP tools:

| Tool               | Description                                              |
|--------------------|----------------------------------------------------------|
| `lory_context`     | Full decision context for a code path                    |
| `lory_constraints` | Active constraints only                                  |
| `lory_rejected`    | Previously rejected alternatives with reasons            |
| `lory_directives`  | Forward-looking warnings for a path                      |
| `lory_stale`       | Find potentially outdated constraints (limited to 1000 atoms; specify a path to narrow scope) |
| `lory_coverage`    | Knowledge coverage map                                   |
| `lory_commit`      | Create a lory-enriched commit from structured JSON       |
| `lory_validate`    | Check recent commits for format quality                  |
| `lory_review`      | Check current changes against decision context           |
| `lory_preflight`   | Run combined pre-PR quality gate (validate+stale+coverage+review) |
| `lory_export`      | Export decision context as JSONL or human-readable text   |

Most tools accept a `path` parameter (relative to repo root) and return
structured decision context. `lory_review` accepts `base` (ref) and `staged`
(boolean) parameters instead. See `docs/lory-spec.md` Section 9.2 for full
input schemas.

### Cursor

```bash
lory init --cursorrules
```

This generates a `.cursorrules` snippet that instructs Cursor to query lory
before modifying files. The snippet is wrapped in `# lory:begin` / `# lory:end`
markers, so running the command again updates it in place (idempotent). Cursor
also reads `AGENTS.md`, so `lory init` alone is sufficient for basic integration.

## manifest.json Reference

The `.lory/manifest.json` file carries the trailer vocabulary and command
reference in a structured format. It is generated by `lory init` and is useful
for agents that want to programmatically discover available commands and custom
trailers. However, `AGENTS.md` is the primary discovery mechanism — most agents
will read `AGENTS.md` rather than parsing `manifest.json`.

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
    "review": "lory review [--base <ref>|--staged] — check changes against decision context",
    "commit": "lory commit --from-json <json> — create lory-enriched commit",
    "validate": "lory validate [--count <n>] — check recent commits",
    "export": "lory export [paths] [--since <date>] [--trailer-type <type>] [--format json|human|compact] — export decision context",
    "preflight": "lory preflight [--strict] [--format human|json] — combined pre-PR check"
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

The `custom_trailers` field contains any project-specific trailers added via
`lory init --custom-trailer "Key: description"`.
