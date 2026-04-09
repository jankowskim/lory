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
