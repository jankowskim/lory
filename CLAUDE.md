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


<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:ca08a54f -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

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
