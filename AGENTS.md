# Agent Instructions

## Build & Test

```bash
cargo build --workspace        # Build all crates
cargo test --workspace         # Run all tests
cargo clippy --workspace -- -D warnings  # Lint (must pass before commit)
cargo fmt --check              # Format check
cargo deny check               # License/advisory audit (if deny.toml exists)
```

**Run tests AND clippy before every commit. Both must pass.**

## Project Structure

Three-crate Cargo workspace:
- **lory-core** — Library. ALL business logic lives here.
- **lory-cli** — Binary (`lory`). Thin adapter over lory-core.
- **lory-mcp** — Binary (`lory-mcp`). MCP server, thin adapter over lory-core.

Put logic in `lory-core`, not in the binary crates.

## Rust Conventions

- **Edition**: 2024. **MSRV**: 1.85+.
- **Errors**: `thiserror` in lory-core, `anyhow` in CLI. No `.unwrap()` in library code.
- **Visibility**: Default `pub(crate)`. Only `pub` for lory-core's public API.
- **SQL**: Parameterized queries only. Never interpolate user input.

## Agent Integration

Lory's primary agent integration is via AGENTS.md — see `lory init`. The MCP
server (`lory-mcp`) provides advanced programmatic access but is not required.

## Commit Conventions

This project dogfoods lory. Every commit uses the trailer format:

```
<WHY this change — not WHAT changed>

Constraint: <rule that shaped this decision>
Rejected: <alternative> | <reason>
Confidence: <low|medium|high>
Scope-risk: <narrow|moderate|wide>
Reversibility: <clean|migration-needed|irreversible>
Directive: <instruction for future modifiers>
Tested: <what was verified>
```

## Issue Tracking

This project uses **bd** (beads) for issue tracking. Run `bd onboard` to get started.

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
bd sync               # Sync with git
```

## Session Completion

Work is NOT complete until `git push` succeeds.

```bash
git pull --rebase && bd sync && git push
git status  # MUST show "up to date with origin"
```

<!-- BEGIN BEADS INTEGRATION v:1 profile:full hash:f65d5d33 -->
## Issue Tracking with bd (beads)

**IMPORTANT**: This project uses **bd (beads)** for ALL issue tracking. Do NOT use markdown TODOs, task lists, or other tracking methods.

### Why bd?

- Dependency-aware: Track blockers and relationships between issues
- Git-friendly: Dolt-powered version control with native sync
- Agent-optimized: JSON output, ready work detection, discovered-from links
- Prevents duplicate tracking systems and confusion

### Quick Start

**Check for ready work:**

```bash
bd ready --json
```

**Create new issues:**

```bash
bd create "Issue title" --description="Detailed context" -t bug|feature|task -p 0-4 --json
bd create "Issue title" --description="What this issue is about" -p 1 --deps discovered-from:bd-123 --json
```

**Claim and update:**

```bash
bd update <id> --claim --json
bd update bd-42 --priority 1 --json
```

**Complete work:**

```bash
bd close bd-42 --reason "Completed" --json
```

### Issue Types

- `bug` - Something broken
- `feature` - New functionality
- `task` - Work item (tests, docs, refactoring)
- `epic` - Large feature with subtasks
- `chore` - Maintenance (dependencies, tooling)

### Priorities

- `0` - Critical (security, data loss, broken builds)
- `1` - High (major features, important bugs)
- `2` - Medium (default, nice-to-have)
- `3` - Low (polish, optimization)
- `4` - Backlog (future ideas)

### Workflow for AI Agents

1. **Check ready work**: `bd ready` shows unblocked issues
2. **Claim your task atomically**: `bd update <id> --claim`
3. **Work on it**: Implement, test, document
4. **Discover new work?** Create linked issue:
   - `bd create "Found bug" --description="Details about what was found" -p 1 --deps discovered-from:<parent-id>`
5. **Complete**: `bd close <id> --reason "Done"`

### Quality
- Use `--acceptance` and `--design` fields when creating issues
- Use `--validate` to check description completeness

### Lifecycle
- `bd defer <id>` / `bd supersede <id>` for issue management
- `bd stale` / `bd orphans` / `bd lint` for hygiene
- `bd human <id>` to flag for human decisions
- `bd formula list` / `bd mol pour <name>` for structured workflows

### Auto-Sync

bd automatically syncs via Dolt:

- Each write auto-commits to Dolt history
- Use `bd dolt push`/`bd dolt pull` for remote sync
- No manual export/import needed!

### Important Rules

- ✅ Use bd for ALL task tracking
- ✅ Always use `--json` flag for programmatic use
- ✅ Link discovered work with `discovered-from` dependencies
- ✅ Check `bd ready` before asking "what should I work on?"
- ❌ Do NOT create markdown TODO lists
- ❌ Do NOT use external issue trackers
- ❌ Do NOT duplicate tracking systems

For more details, see README.md and docs/QUICKSTART.md.

## Session Completion

**When ending a work session**, you MUST complete ALL steps below. Work is NOT complete until `git push` succeeds.

**MANDATORY WORKFLOW:**

1. **File issues for remaining work** - Create issues for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **PUSH TO REMOTE** - This is MANDATORY:
   ```bash
   git pull --rebase
   bd dolt push
   git push
   git status  # MUST show "up to date with origin"
   ```
5. **Clean up** - Clear stashes, prune remote branches
6. **Verify** - All changes committed AND pushed
7. **Hand off** - Provide context for next session

**CRITICAL RULES:**
- Work is NOT complete until `git push` succeeds
- NEVER stop before pushing - that leaves work stranded locally
- NEVER say "ready to push when you are" - YOU must push
- If push fails, resolve and retry until it succeeds

<!-- END BEADS INTEGRATION -->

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
