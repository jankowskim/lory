# Lory Trailer Protocol Reference

This document is the complete reference for the Lory git trailer format. It
covers the trailer vocabulary, commit message structure, parsing rules, and
the extension mechanism.

## Trailer Vocabulary

Lory defines a fixed set of trailer keys with specified value formats:

| Trailer Key      | Value Format                        | Semantics                                                |
|------------------|-------------------------------------|----------------------------------------------------------|
| `Constraint:`    | Free text                           | Rules that shaped this decision and may still be active   |
| `Rejected:`      | `<alternative> \| <reason>`         | Alternatives evaluated and dismissed                      |
| `Confidence:`    | `low` / `medium` / `high`           | Author's confidence in this approach                      |
| `Scope-risk:`    | `narrow` / `moderate` / `wide`      | Blast radius of this change                               |
| `Reversibility:` | `clean` / `migration-needed` / `irreversible` | How easily this change can be undone             |
| `Directive:`     | Free text                           | Forward-looking instructions for future modifiers         |
| `Tested:`        | Free text                           | What was verified and how                                 |
| `Not-tested:`    | Free text                           | What was NOT verified and why                             |
| `Related:`       | Commit hash (short or full)         | Reference to related commits                              |
| `Supersedes:`    | Commit hash (short or full)         | This commit replaces the referenced commit's decisions    |
| `Contradicts:`   | Commit hash (short or full)         | This commit intentionally contradicts the referenced commit |
| `Duplicates:`    | Commit hash (short or full)         | This commit duplicates work in the referenced commit      |

### Repeatable vs. Singular Trailers

- **Repeatable** (multiple values per commit): `Constraint`, `Rejected`,
  `Directive`, `Tested`, `Not-tested`, `Related`, `Supersedes`, `Contradicts`,
  `Duplicates`
- **Singular** (one value per commit): `Confidence`, `Scope-risk`,
  `Reversibility`

If a singular trailer appears multiple times, the last occurrence wins.

## Commit Message Format

A Lory-enriched commit message has three sections:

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
```

### Intent Line

The first line of the commit message is the **intent** — a concise statement
of *why* this change was made, not *what* was changed. This line serves as
the primary summary in all Lory output.

### Body

The optional body paragraph provides narrative context and background. It is
separated from the intent line and from the trailers by blank lines.

### Trailers

Trailers appear at the end of the commit message, separated from the body by
a blank line. Each trailer is a single line in `Key: value` format.

## Parsing Rules

1. Trailers are key-value pairs at the end of a commit message, separated from
   the body by a blank line.

2. A trailer line matches the pattern: `^([A-Za-z-]+): (.+)$`

3. Multiple trailers with the same key are collected into a list.

4. Unknown trailer keys are stored in `extensions` and preserved on round-trip.
   This allows projects to add custom trailers without breaking Lory.

5. Git's native `git interpret-trailers` and `git log --trailer=` commands
   work with this format.

6. Git notes are parsed with the same trailer format — the note body is treated
   as if it were appended to the commit message. This is how the backfill
   engine annotates historical commits without rewriting history.

### Parsing Precedence

When both a commit message and a git note contain trailers for the same commit:

- Trailers from both sources are merged.
- Git note trailers supplement (not replace) commit message trailers.
- If a singular trailer appears in both, the commit message value takes
  precedence over the git note value.

## Value Formats

### Rejected Alternatives

The `Rejected:` trailer uses a pipe-separated format:

```
Rejected: <alternative description> | <reason for rejection>
```

Example:

```
Rejected: Use Redis for session storage | adds infrastructure dependency
Rejected: Extend token TTL to 24h | violates security policy
```

### Enumerated Values

Three trailers accept only specific values:

- **Confidence**: `low`, `medium`, `high`
- **Scope-risk**: `narrow`, `moderate`, `wide`
- **Reversibility**: `clean`, `migration-needed`, `irreversible`

Values are case-insensitive during parsing but stored in lowercase.

### Relationship Trailers

Four trailers express relationships between commits. Each accepts either short
or full commit hashes:

```
Related: a1b2c3d
Supersedes: a1b2c3d
Contradicts: a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0
Duplicates: b2c3d4e
```

| Trailer | Meaning |
|---------|---------|
| `Related` | General reference to a related commit |
| `Supersedes` | This commit replaces the referenced commit's decisions |
| `Contradicts` | This commit intentionally contradicts the referenced commit |
| `Duplicates` | This commit duplicates work in the referenced commit |

In compact output, these are abbreviated: `REL`, `SUP`, `CON`, `DUP`.

## Extension Mechanism

Projects can define custom trailers beyond the built-in vocabulary. Custom
trailers:

1. Follow the same `Key: value` format as built-in trailers.
2. Are registered via `lory init --custom-trailer "Key: description"`.
3. Appear in `.lory/manifest.json` under `custom_trailers`.
4. Are stored in the `extensions` field of a LoryAtom.
5. Are preserved on round-trip (parse → store → output).
6. Are queryable via `lory context` like built-in trailers.

Custom trailer keys must:

- Start with an uppercase letter.
- Contain only letters, digits, and hyphens.
- Not conflict with built-in trailer keys.

Example custom trailers:

```
Priority: high
Reviewed-by: alice@example.com
Compliance: SOC2-AC-7
```

## Compact Format Abbreviations

In `--format compact` output, trailer keys are abbreviated:

| Full Key        | Abbreviation |
|-----------------|-------------|
| `Constraint`    | `C`         |
| `Rejected`      | `R`         |
| `Directive`     | `D`         |
| `Tested`        | `T`         |
| `Not-tested`    | `NT`        |

Metadata trailers (`Confidence`, `Scope-risk`, `Reversibility`) are rendered
inline as `key=value` pairs on a single line.

Example:

```
[2024-03-15 a1b2c3d] Prevent silent session drops
  C: Auth service does not support token introspection
  C: Must not add latency to non-expired-token paths
  R: Extend token TTL to 24h → security policy violation
  D: Error handling intentionally broad (all 4xx) — verify upstream before narrowing
  T: Single expired token refresh (unit)
  NT: Auth service cold-start > 500ms behavior
  confidence=high scope-risk=narrow reversibility=clean
```

## Compatibility with Git Tooling

Lory trailers are standard git trailers and work with native git commands:

```bash
# Read trailers from a commit
git log -1 --format='%(trailers)' HEAD

# Filter by trailer key
git log --trailer='Constraint'

# Add trailers programmatically
git interpret-trailers --trailer 'Constraint: Must not block UI thread' \
  --in-place .git/COMMIT_EDITMSG
```

This means Lory-enriched repositories degrade gracefully — even without the
Lory CLI, the decision context is accessible via standard git commands.
