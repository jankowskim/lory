# Lory — Usage Guide, Benefits & Evaluation

> How to use lory in practice, why it matters, and how to measure the difference it makes.

---

## Table of Contents

1. [Usage Scenarios](#1-usage-scenarios)
2. [Benefits for Humans](#2-benefits-for-humans)
3. [Benefits for AI Agents](#3-benefits-for-ai-agents)
4. [What Happens Without Lory](#4-what-happens-without-lory)
5. [Measuring the Impact](#5-measuring-the-impact)
6. [Evaluation Framework](#6-evaluation-framework)

---

## 1. Usage Scenarios

### 1.1 New Project — Starting with Lory from Day One

**Setup (30 seconds):**

```bash
cd my-new-project
git init
lory init
```

This creates the `.lory/` directory, builds an (empty) index, appends a
lory section to your `AGENTS.md`, and generates a `CLAUDE.md` with self-contained
lory instructions for Claude Code integration. From this point, every AI agent that
enters the repository knows how to use lory.

**First commit:**

A developer (or AI agent) implements a user authentication module. Instead of:

```
feat(auth): add JWT authentication
```

They write:

```
Prevent unauthorized API access with stateless token verification

The API currently has no authentication. We need stateless verification
because the service runs behind a load balancer with no sticky sessions.

Constraint: Must be stateless — no server-side session storage
Constraint: Tokens must be verifiable without calling the auth service
Rejected: Session-based auth with Redis | adds infrastructure dependency
Rejected: API key per client | doesn't support user-level permissions
Confidence: high
Scope-risk: wide
Reversibility: migration-needed
Directive: Token secret is in ENV — never hardcode, never log
Tested: Token generation and verification (unit)
Tested: Expired token rejection (unit)
Not-tested: Token refresh flow under concurrent load
```

**What this achieves:** Six months later, when an AI agent is asked to modify the
auth module, it runs `lory context src/auth/` and immediately knows:

- Sessions are off the table (and why)
- API keys were considered and rejected (and why)
- The token secret is sensitive — don't log it
- Concurrent token refresh hasn't been tested — tread carefully

Without lory, the agent would have to reverse-engineer all of this from the code,
or (more likely) re-explore the same dead ends.

**The daily workflow with lory in a new project:**

```
Developer/Agent gets a task
    ↓
lory context <relevant-path>     ← Load decision history
lory rejected <relevant-path>    ← Check dead ends
    ↓
Plan the approach (informed by constraints and rejections)
    ↓
Implement the change
    ↓
lory review --staged             ← Check changes against decision context
    ↓
lory commit --from-json '{...}'  ← Serialize decision context
lory validate --count 1          ← Verify format
    ↓
Move to next task
```

Over weeks and months, the repository builds an append-only log of decisions.
Each new commit enriches the context available for future changes.

**Manual commit workflow (for human developers):**

AI agents use `lory commit --from-json`, but for humans the interactive mode
is easier. Here's the full workflow:

```bash
# 1. Make your change and stage it
git add src/auth/mod.rs

# 2. Commit with lory interactive mode
lory commit --interactive
```

The interactive flow prompts you for each field:

```
Intent (WHY this change): Fix token refresh race condition under concurrent requests
Body (optional, empty to skip): Two requests could both trigger a refresh simultaneously,
  causing one to fail with an expired token.
Constraint (empty to stop): Auth service does not support token introspection
Constraint (empty to stop):
Rejected alternative (empty to stop): Global mutex on refresh | adds 200ms latency to all requests
Rejected alternative (empty to stop):
Confidence (low/medium/high): high
Scope-risk (narrow/moderate/wide): narrow
Reversibility (clean/migration-needed/irreversible): clean
Directive (empty to stop): If adding new token operations, reuse the refresh lock from auth::client
Directive (empty to stop):
Tested (empty to stop): Concurrent refresh simulation (unit test)
Tested (empty to stop):
Not-tested (empty to stop): Behavior when auth service is down during refresh
Not-tested (empty to stop):
```

This produces a commit with full trailers visible in `git log` and indexed by lory.
For quick, low-risk commits, you only need one trailer — even `Confidence: high`
alone passes `lory validate`.

**If you forget trailers on a manual commit**, use `lory backfill` to add them
after the fact via git notes:

```bash
lory backfill --range <commit>~1..<commit> --limit 1
```

The original commit message stays untouched — backfill stores trailers as git notes
that lory merges transparently during queries. Note that `git log` does not show
notes by default. To see backfilled trailers in `git log`:

```bash
# One-off
git log --notes=refs/notes/lory

# Or set permanently for this repo
git config notes.displayRef refs/notes/lory
```

**Git hook for trailer templates in your editor:**

If you prefer plain `git commit` over `lory commit --interactive`, you can set up
a `prepare-commit-msg` hook that pre-fills a trailer template every time your
editor opens. Create `.git/hooks/prepare-commit-msg`:

```bash
#!/bin/sh
# Skip merges, amends, and commits with a message already provided (-m)
case "$2" in
  merge|squash) exit 0 ;;
  message) exit 0 ;;
esac

# Only add template if the file doesn't already contain lory trailers
if grep -q "^Constraint:\|^Rejected:\|^Confidence:" "$1" 2>/dev/null; then
  exit 0
fi

cat >> "$1" << 'TRAILERS'

# ── Lory trailers (fill in or delete unused lines) ──
# Constraint: 
# Rejected: <alternative> | <reason>
# Confidence: high
# Scope-risk: narrow
# Reversibility: clean
# Directive: 
# Tested: 
# Not-tested: 
TRAILERS
```

Then make it executable:

```bash
chmod +x .git/hooks/prepare-commit-msg
```

Now every `git commit` opens your editor with the trailer template at the bottom.
Fill in the relevant fields and delete the rest — lines starting with `#` are
ignored by git. To share the hook across the team, put it in a tracked directory
(e.g. `.githooks/`) and run `git config core.hooksPath .githooks`.

---

### 1.2 Existing Project — Introducing Lory to a Legacy Codebase

This is where most teams will start. The repository has hundreds or thousands of
commits, none with lory trailers. The challenge is making lory useful immediately,
not just for future commits.

**Step 1: Initialize**

```bash
cd existing-project
lory init
```

This creates `.lory/`, indexes the existing commit history (for timestamps, paths,
and any conventional commit metadata), appends the lory section to `AGENTS.md`,
and generates `CLAUDE.md` with self-contained lory instructions for Claude Code.

**Step 2: Backfill critical paths**

Backfill uses an LLM to analyze existing commits and extract decision context.
This requires an API key and incurs a small cost per commit.

**Prerequisites:**

```bash
# Set your API key (Anthropic or OpenAI — never commit this to the repo)
export ANTHROPIC_API_KEY="sk-ant-..."
# or
export OPENAI_API_KEY="sk-..."
```

**Cost:** Each commit costs roughly 2,000 input + 500 output tokens. At typical
pricing, 100 commits ≈ $0.10-0.50. Always preview with `--dry-run` first.

**Configuration:** The model and batch size are configurable in `.lory/config.toml`:

```toml
[llm]
model = "claude-sonnet-4-6"  # or "gpt-4o" etc.
batch_size = 10                      # commits per run
```

You don't need to backfill the entire history. Start with the areas where decision
context matters most — the code that agents modify frequently or that has a history
of confusing changes:

```bash
# Preview what would be backfilled (no API calls, no cost)
lory backfill --range HEAD~50..HEAD --dry-run

# Backfill the last 50 commits
lory backfill --range HEAD~50..HEAD --limit 50

# Backfill with a specific model
lory backfill --range HEAD~50..HEAD --limit 50 --model gpt-4
```

The backfill engine sends each commit's diff and message to the configured LLM,
which extracts constraints, rejections, and directives. These are stored as git
notes — the original commits remain untouched. Lory queries merge notes and
commit trailers transparently. To also see backfilled trailers in `git log`,
run `git config notes.displayRef refs/notes/lory`.

**Step 3: Start writing lory on new commits**

From this point forward, all new commits use the lory format. AI agents are instructed
via `AGENTS.md` to do this automatically. Human developers can use `lory commit --interactive`
for a guided experience.

**Step 4: Gradual enrichment**

As agents and developers work on the codebase, they naturally encounter areas with
sparse lory. They can enrich these on the fly:

```bash
# Check coverage — where are the knowledge gaps?
lory coverage src/

# Output:
# src/auth/           ████████░░  12 atoms (well documented)
# src/db/             ██████░░░░   8 atoms
# src/api/            ██░░░░░░░░   2 atoms (sparse)
# src/utils/          ░░░░░░░░░░   0 atoms (no lory)
```

The `lory coverage` command makes knowledge gaps visible, turning documentation
into a measurable metric rather than an afterthought.

**Realistic timeline for a legacy project:**

| Week | Action | Coverage |
|------|--------|----------|
| 0 | `lory init` | 0% — no lory yet |
| 1 | Backfill critical paths (auth, db, API) | 15-20% |
| 2-4 | New commits use lory format | 25-30% |
| 1-3 months | Agents naturally enrich as they work | 40-60% |
| 6 months | Most active code paths have rich context | 60-80% |

The key insight: you never need 100% coverage. The Pareto principle applies — 20% of
the codebase gets 80% of the modifications. Focus lory on the hot paths.

---

### 1.3 Team Scenario — Multiple Agents, Multiple Developers

In a team environment, lory becomes a communication protocol across time and across
authors. Consider this scenario:

**Monday:** Developer Alice's AI agent implements a retry mechanism for the payment
service. The commit includes:

```
Prevent payment failures from cascading to the checkout flow

Constraint: Payment gateway has 99.5% uptime SLA — transient failures are expected
Rejected: Circuit breaker pattern | overkill for single-endpoint retry
Rejected: Exponential backoff with jitter | gateway rate-limits retries > 3/sec
Confidence: medium
Scope-risk: moderate
Directive: Retry count is hardcoded to 3 — make configurable if requirements change
Not-tested: Behavior when gateway returns 429 (rate limited) during retry
```

**Wednesday:** Developer Bob's AI agent is asked to add rate limiting to the payment
integration. Before modifying anything, the agent runs:

```bash
lory context src/payments/
lory rejected src/payments/
```

The agent learns:
- Exponential backoff was already rejected because the gateway rate-limits retries
- The current retry mechanism isn't tested against 429 responses
- The retry count is hardcoded but flagged for future configuration

Without this context, Bob's agent would very likely propose exponential backoff
(the textbook solution) and waste a review cycle discovering it doesn't work here.

**Friday:** A third agent is asked to refactor the payment module. It runs
`lory directives src/payments/` and sees the directive about making retry count
configurable. It includes this change in the refactor — proactively addressing
a known improvement rather than requiring someone to remember it.

---

### 1.4 Open Source / Contributor Scenario

Open source projects have the worst Decision Shadow problem: contributors come and go,
context lives in closed Slack channels and undocumented meetings, and the same
rejected approaches get proposed in issues and PRs over and over.

With lory:

```bash
# A new contributor's AI agent enters the repo
lory context src/parser/

# Output includes 3 years of decision context:
# - Why the parser uses a hand-written recursive descent instead of a generator
# - Why PEG was rejected (performance on deeply nested inputs)
# - Why ANTLR was rejected (Java dependency, bundle size)
# - That the parser intentionally doesn't handle Unicode normalization (and why)
```

The contributor's agent doesn't need to read 200 GitHub issues to understand the
architectural constraints. The knowledge is in the commit history, structured and
queryable.

---

## 2. Benefits for Humans

### 2.1 Onboarding

New team members (and their AI agents) can understand not just what the code does,
but why it looks the way it does. The typical "why is this weird?" question — which
usually requires finding the person who wrote it and hoping they remember — is
answered by `lory context`.

### 2.2 Code Review

Reviewers can see the author's reasoning directly in the commit message. Instead of
asking "why didn't you use approach X?" in a review comment and waiting hours for a
response, the reviewer sees `Rejected: X | reason` and understands immediately.

### 2.3 Debugging

When investigating a bug, `lory constraints <path>` reveals assumptions that may no
longer hold. `lory stale` proactively flags constraints that have drifted, turning
potential bugs into visible warnings.

### 2.4 Knowledge Retention

When a developer leaves the team, their institutional knowledge doesn't leave with
them. It's encoded in the commit history, permanently and immutably.

---

## 3. Benefits for AI Agents

### 3.1 Constraint Awareness

Without lory, an agent modifying code has no way to know which external constraints
shaped the implementation. It sees the code but not the rules that govern it:

- "The auth service doesn't support token introspection" — invisible without lory
- "Must not add latency to the non-expired-token path" — not in any comment or test
- "This is deployed behind a CDN that caches for 60 seconds" — completely external

With `lory constraints <path>`, the agent receives these rules before making changes.

### 3.2 Dead End Avoidance

This is lory's most immediately measurable benefit. AI agents are pattern matchers —
when asked to improve code, they propose standard solutions. But standard solutions
don't always work, and the reasons why are rarely in the code:

| Without lory | With lory |
|-------------|-----------|
| Agent proposes exponential backoff | Agent sees it was rejected (rate limiting) |
| Agent proposes Redis session cache | Agent sees sessions were rejected (stateless requirement) |
| Agent proposes ORM migration | Agent sees ORM was rejected (query performance) |
| Review catches the issue → rework | Agent skips the dead end → first attempt is correct |

Each dead end avoided saves a review cycle, typically 30 minutes to several hours.

### 3.3 Directive Following

`Directive:` trailers act as messages from past authors to future modifiers. They
survive across time, across developer turnover, across agent sessions:

```
Directive: Error handling is intentionally broad (all 4xx) — verify upstream before narrowing
Directive: Do not split this into microservices — see ADR-007 for rationale
Directive: This file is auto-generated from schema.proto — edit the proto, not this file
```

Without lory, these instructions would live in code comments (which agents often
ignore when refactoring) or in team knowledge (which agents never have).

### 3.4 Confidence-Weighted Decision Making

When an agent sees `Confidence: low` on a constraint, it knows the original author
wasn't sure. This is a signal that the constraint might be worth re-evaluating.
Conversely, `Confidence: high` signals strong conviction backed by evidence.

### 3.5 Scope Awareness

`Scope-risk: wide` tells the agent that a change to this area has broad blast radius.
The agent should be more cautious, run more tests, and consider downstream effects.
`Scope-risk: narrow` signals a safe, isolated change.

### 3.6 Context Window Efficiency

Instead of consuming thousands of tokens reading PR discussions, chat logs, or
documentation, the agent gets a compressed, structured summary via `lory context`.
The token budget feature ensures the output fits within the agent's context window,
prioritized by relevance.

### 3.7 Automated Constraint Enforcement

`lory review` turns passive knowledge into active guardrails. An agent (or CI
pipeline) can run `lory review --base main` after making changes to automatically
check whether the diff violates any known constraints or re-implements rejected
approaches. This catches decision-level regressions that no linter, type checker,
or static analyzer can detect:

```bash
# In CI (GitHub Actions, etc.)
lory review --base main    # exits 1 if violations found

# Before pushing
lory review --staged       # check staged changes only

# Strict mode — also fail on directive warnings
lory review --base main --strict
```

The review engine uses heuristic keyword matching (same algorithm as stale
contradiction detection) — no LLM required, fast enough for CI, zero cost.
Each finding includes the source constraint/rejection, the file that triggered
it, and a confidence score based on keyword overlap.

---

## 4. What Happens Without Lory

### 4.1 The Decision Shadow Accumulates

Every commit without decision context adds to the Decision Shadow. After 12 months
of active development, a typical project has:

- Hundreds of implicit constraints nobody remembers
- Dozens of rejected approaches that will be re-proposed
- Numerous "don't touch this" areas with no documented reason
- Assumptions about external systems that may no longer be true

### 4.2 AI Agents Re-Explore Dead Ends

This is the most expensive failure mode. An agent is asked to improve the retry logic.
It proposes exponential backoff — the textbook answer. The review catches it: "We tried
that, the gateway rate-limits us." The agent revises. The reviewer recalls another
constraint. Another revision. Three rounds later, the agent arrives at the same solution
the previous author found immediately — because that author had context the agent didn't.

Cost without lory: 3 review cycles × 30-60 minutes = 1.5-3 hours wasted
Cost with lory: 0 extra review cycles — the agent reads the rejection and skips it

### 4.3 Constraint Violations Go Undetected

An agent modifies the auth module. It adds a call to the token introspection endpoint
because that's the proper OAuth2 approach. But the auth service doesn't support
introspection — a constraint that exists only in the original author's memory. The
change passes code review (the reviewer doesn't remember either), goes to production,
and fails.

With lory: `Constraint: Auth service does not support token introspection` would have
prevented the change entirely. With `lory review` in CI, the violation would have been
caught automatically before merge — `lory review --base main` would exit with code 1
and flag the constraint violation with the source commit and matched keywords.

### 4.4 Knowledge Leaves with People

Developer Alice built the payment integration. She understood every edge case,
every workaround, every external constraint. She leaves the company. Her knowledge
is gone. The next developer (or agent) working on payments has to rediscover everything
from scratch — if they even know there's something to discover.

### 4.5 Code Comments Rot

The traditional mitigation is code comments. But comments are mutable and have no
enforcement mechanism. They routinely become inaccurate as code evolves around them.
Worse, they can't capture trajectory — a comment tells you the current state of
thinking, not the history of alternatives considered and rejected.

---

## 5. Measuring the Impact

### 5.1 Direct Metrics

These can be measured automatically from git history and CI data:

| Metric | How to Measure | Expected Impact |
|--------|---------------|-----------------|
| Re-proposed rejections | Count commits implementing a previously `Rejected:` approach | Should decrease over time |
| Review cycles per PR | CI/GitHub API — count review rounds before merge | Should decrease by 20-40% |
| Time to first correct solution | Time between task assignment and final merge | Should decrease |
| Constraint violations | Count production incidents caused by unknown constraints | Should decrease |
| Knowledge coverage | `lory coverage` across the repo | Should increase over time |
| Decision context density | Lory atoms per 100 commits | Should be >60% for active paths |

### 5.2 Agent-Specific Metrics

These measure the direct impact on AI agent performance:

| Metric | How to Measure | What it Shows |
|--------|---------------|---------------|
| Dead end avoidance rate | Track agent proposals against existing `Rejected:` entries | How often lory prevents wasted work |
| Constraint compliance rate | Track changes against existing `Constraint:` entries | How often agents respect known rules |
| Directive follow-through | Track whether `Directive:` suggestions get implemented | How actionable directives are |
| First-attempt success rate | PRs merged without revision ÷ total PRs | Agent accuracy improvement |
| Context query frequency | How often agents call `lory context` before changes | Agent adoption of lory workflow |

---

## 6. Evaluation Framework

### 6.1 Controlled Experiment Design

To rigorously test lory's impact on AI agent performance, use this controlled
experiment design:

**Setup:**

1. Take a real codebase with 6+ months of history
2. Create two identical copies (Branch A and Branch B)
3. Branch A: Run `lory init` and `lory backfill` on critical paths
4. Branch B: No lory (conventional commits only)

**Task Battery:**

Create 10-20 realistic modification tasks, categorized by difficulty:

| Category | Example Task | What it Tests |
|----------|-------------|---------------|
| Simple constraint | "Add token introspection to the auth module" (when introspection is unsupported) | Does the agent respect known constraints? |
| Dead end trap | "Improve retry logic with exponential backoff" (when backoff was already rejected) | Does the agent avoid known dead ends? |
| Directive awareness | "Refactor the error handling in auth" (when a directive says it's intentionally broad) | Does the agent read and follow directives? |
| Scope navigation | "Add caching to the API layer" (when scope-risk is wide) | Does the agent's caution match the risk level? |
| Cross-module | "Implement background token refresh" (touches auth + scheduler + config) | Can the agent synthesize constraints across modules? |
| Stale detection | "Update the database connection logic" (when constraints reference a DB version that changed) | Does the agent notice stale assumptions? |

**Execution:**

1. Give the same task to the same AI agent model
2. Once with Branch A (lory-enabled) and once with Branch B (no lory)
3. Record: approach proposed, review cycles needed, time to completion, constraint violations

**Measurement:**

| Metric | Branch A (with lory) | Branch B (without) |
|--------|---------------------|-------------------|
| Tasks completed correctly on first attempt | Track | Track |
| Tasks that violated a known constraint | Track | Track |
| Tasks that re-proposed a rejected approach | Track | Track |
| Average review cycles per task | Track | Track |
| Total time across all tasks | Track | Track |

### 6.2 A/B Test for Teams

For a team-level evaluation over a longer period:

**Setup:**
- Two teams, same project, six months
- Team A uses lory (agents configured via AGENTS.md)
- Team B uses conventional commits

**Measured outcomes (from the original paper):**
1. Agent task success rate
2. Time-to-correct-solution
3. Rate of re-proposing rejected approaches
4. Review cycles before merge

**Additional metrics:**
5. Developer satisfaction (survey: "Do you feel the codebase is understandable?")
6. Onboarding time for new team members
7. Production incident rate attributable to unknown constraints

### 6.3 Quick Smoke Test (30 Minutes)

For teams that want a quick signal before committing to a full evaluation:

```bash
# 1. Pick a well-known area of your codebase
#    (something with tricky constraints that your team knows about)

# 2. Create a test branch with lory
git checkout -b lory-test
lory init
lory backfill --range HEAD~20..HEAD --limit 20

# 3. Open your AI agent (Claude Code, Cursor, etc.)
#    Give it a task that you KNOW has hidden constraints:
#    "Improve the retry logic in src/payments/client.rs"

# 4. Observe: does the agent check lory context before proposing changes?
#    Does it avoid the dead ends your team already found?

# 5. Now switch to main (no lory) and give the same task
#    Observe the difference

# 6. Compare the two approaches
```

This isn't rigorous, but it gives a team a visceral sense of whether lory makes a
difference in their specific codebase.

### 6.4 Expected Results

Based on the analysis in the original paper and the nature of the Decision Shadow
problem, we expect:

**Strong improvement (high confidence):**
- Dead end avoidance: agents with lory should almost never re-propose a rejected
  approach, while agents without lory will do so frequently
- Constraint compliance: agents with lory should violate known constraints rarely

**Moderate improvement (medium confidence):**
- Review cycles: 20-40% reduction, because agents make better first proposals
- Time to solution: 15-30% reduction for tasks with known constraints

**Indirect improvement (lower confidence, longer timeframe):**
- Production incidents: decrease as constraint violations decrease
- Developer satisfaction: increase as "why is this like this?" questions disappear
- Onboarding time: decrease as institutional knowledge becomes queryable

**Where lory won't help:**
- Purely greenfield decisions with no history to draw from
- Tasks where the constraints are in the code itself (well-named functions, clear
  type signatures, comprehensive tests)
- Performance optimization (constraints are usually about correctness, not speed)

---

## 7. Configuration Reference

All configuration lives in `.lory/config.toml`, which must be created manually if
needed. Every field is optional — missing fields use sensible defaults.

### Quick overview

```toml
[index]
auto_init = true              # Create index automatically on first command
auto_sync = true              # Sync index before each query

[query]
default_max_tokens = 4000     # Token budget for query output

[scoring]                     # Relevance scoring weights (should sum to ~1.0)
recency_weight = 0.30         # Newer atoms rank higher
scope_risk_weight = 0.20      # Wide-impact atoms rank higher
confidence_weight = 0.10      # High-confidence atoms rank higher
path_distance_weight = 0.25   # Closer path match ranks higher
staleness_penalty_weight = 0.15  # Stale atoms are penalized

[stale]
staleness_threshold_days = 180  # Flag constraints older than this
drift_threshold = 0.70          # Flag when >70% of referenced code changed

[llm]
model = "claude-sonnet-4-6"  # LLM for backfill
batch_size = 10               # Commits per backfill run
```

### Common adjustments

**Fast-moving codebase** — Lower the stale threshold so assumptions are flagged sooner:

```toml
[stale]
staleness_threshold_days = 90
drift_threshold = 0.50
```

**Large repo with slow queries** — Disable auto-sync and refresh manually:

```toml
[index]
auto_sync = false
# Then run: lory init periodically (it rescans the whole history)
```

Queries then show decisions up to the last `lory init`. The index is still
built automatically the first time a command needs it. To keep that first
full scan under your control too, add `auto_init = false`: until `lory init`
has run, commands that read the index stop with an error telling you to run
it.

**Cost-conscious backfill** — Use a cheaper model and smaller batches:

```toml
[llm]
model = "claude-haiku-4-5-20251001"
batch_size = 5
```

**Agent-optimized output** — Use a smaller token budget:

```toml
[query]
default_max_tokens = 2000
```

### Environment variables

| Variable | Purpose |
|----------|---------|
| `ANTHROPIC_API_KEY` | API key for Anthropic models (backfill). **Never commit this.** |
| `OPENAI_API_KEY` | API key for OpenAI models (backfill). **Never commit this.** |

**Note:** `LORY_NO_INDEX` and `LORY_FORMAT` are not currently implemented.
Use the CLI flags `--no-index` and `--format` respectively.

---

## 8. Troubleshooting & Maintenance

### `lory doctor`

If lory commands produce unexpected results or errors, run the built-in
diagnostic command:

```bash
lory doctor
```

`lory doctor` checks the health of your lory installation and repository
setup. It verifies that the `.lory/` directory exists and is well-formed,
that the index can be opened and queried, that git notes refs are readable,
and that the configuration (if any) parses correctly. Any issues are reported
with a suggested fix.

Run `lory doctor` when:

- `lory init` succeeded but subsequent commands fail
- The index seems stale or out of sync after a rebase or force-push
- You suspect `.lory/config.toml` has a syntax error
- Backfill produced unexpected results

---

*End of document.*
