# Lory

Every commit your AI agent produces is a missed opportunity. It generates a diff, writes a message like "refactor: update auth handler," and moves on. The reasoning — the constraints it discovered, the alternatives it considered and rejected, the warnings it wanted to leave for the next developer — all of it vanishes.

This is the **Decision Shadow**: the unrecorded reasoning behind why code looks the way it does. And it's getting worse. Research from GitClear analyzing 153 million changed lines found that AI tools are producing code faster than ever, but the ratio of recorded knowledge to code volume is *decreasing*.

## The Insight

A recent paper by Ivan Stetsenko (["Lore: Repurposing Git Commit Messages as a Structured Knowledge Protocol for AI Coding Agents"](https://arxiv.org/abs/2603.15566)) argues that the solution already exists in every project: the git commit message. The problem isn't that we lack infrastructure — it's that we're using the commit message as a label on a diff instead of as a decision record.

**Lory** is a Rust CLI tool that turns git commit messages into structured decision records for AI coding agents. It reads, indexes, and serves the reasoning behind code changes — the constraints, rejected alternatives, and forward-looking directives that are normally lost after a commit — so that AI agents (and humans) can make better-informed modifications to the codebase.

## Quick Start

### Pre-built binaries

Download the latest release for your platform from
[GitHub Releases](https://github.com/jankowskim/lory/releases/latest),
then extract and move to your PATH:

```bash
# Example: Linux x86_64
curl -LO https://github.com/jankowskim/lory/releases/latest/download/lory-linux-amd64.tar.gz
tar xzf lory-linux-amd64.tar.gz
sudo mv lory lory-mcp /usr/local/bin/
```

Available platforms: Linux (amd64, arm64), macOS (Intel, Apple Silicon), Windows (amd64, arm64), Android/Termux, FreeBSD. See [INSTALL](INSTALL) for all options.

### Build from source

```bash
# Requires Rust 1.88+
git clone https://github.com/jankowskim/lory.git
cd lory && cargo build --release --workspace
sudo cp target/release/lory target/release/lory-mcp /usr/local/bin/
```

### Initialize

```bash
cd your-project
lory init
```

That's it. AI coding agents like Claude Code, Cursor, and Codex will automatically read the `AGENTS.md` section and start using lory — no MCP server, no configuration, no background process needed.

## How It Works

`lory init` does three things:

1. Creates a `.lory/` directory with a SQLite index and `manifest.json`
2. Appends a lory section to your `AGENTS.md` (creating it if needed)
3. Generates a `CLAUDE.md` file with self-contained lory instructions for Claude Code

The `AGENTS.md` section teaches agents the commit format, which lory commands to run before modifying code, and how to create lory-enriched commits. Since every major AI coding agent reads `AGENTS.md` (Claude Code, Cursor, Codex, Windsurf), this works out of the box.

## Agent Integration

### AGENTS.md (default)

`lory init` appends instructions to `AGENTS.md` wrapped in `<!-- lory:begin -->` / `<!-- lory:end -->` markers. Agents read the file, learn the commit format, and call lory CLI commands. This is idempotent — running `lory init` again updates the section in place.

Works with any agent that supports AGENTS.md. No configuration needed.

### Advanced: MCP Server

For agents that support the [Model Context Protocol](https://modelcontextprotocol.io), `lory-mcp` provides tool-based access with token-budget-aware queries and structured JSON output. This is useful for deeper integration but is not required — AGENTS.md covers the common case.

Add to your Claude Code MCP configuration:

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

Available MCP tools:

| Tool | Description |
|------|-------------|
| `lory_context` | Get the full decision context (constraints, rejected alternatives, directives) for a code path. |
| `lory_constraints` | Get only active constraints for a path to understand what rules apply. |
| `lory_rejected` | Get previously rejected alternatives for a path with reasons to avoid re-exploring dead ends. |
| `lory_directives` | Get forward-looking warnings and instructions left by previous authors for a code path. |
| `lory_stale` | Find constraints and assumptions that may be outdated for knowledge hygiene. |
| `lory_coverage` | Show which files/directories have rich decision context and where knowledge gaps exist. |
| `lory_commit` | Create a lory-enriched git commit with structured decision context formatted as git trailers. |
| `lory_validate` | Check recent commits for proper lory format and quality, reporting missing fields and issues. |
| `lory_review` | Check current changes against decision context, reporting constraint violations and relevant directives. |
| `lory_preflight` | Run the combined pre-PR quality gate: validate, stale, coverage, and review. Returns a structured pass/fail report. |
| `lory_export` | Export decision context as JSONL or human-readable text. Useful for sharing context, archiving, or piping into external tools. |

See [`docs/AGENT_GUIDE.md`](docs/AGENT_GUIDE.md) for the full agent developer guide.

## Architecture

Lory is organized as a Cargo workspace with three crates:

| Crate | Type | Purpose |
|-------|------|---------|
| **`lory-core`** | Library | All business logic: git parsing, SQLite indexing, query engine, relevance scoring, backfill engine, stale detection, diff review |
| **`lory-cli`** | Binary (`lory`) | CLI interface using clap v4. Thin adapter over `lory-core` |
| **`lory-mcp`** | Binary (`lory-mcp`) | MCP server for advanced agent integration. Thin adapter over `lory-core` |

Both binaries are thin adapters — all business logic lives in `lory-core`.

## Commands

| Command | Description |
|---------|-------------|
| `lory init` | Initialize lory in a repository (creates `.lory/`, appends to `AGENTS.md`, generates `CLAUDE.md` with self-contained instructions) |
| `lory context <path>` | Query full decision context for a code region |
| `lory constraints <path>` | List active constraints |
| `lory rejected <path>` | Show previously rejected alternatives |
| `lory directives <path>` | Show forward-looking warnings |
| `lory coverage [path]` | Report knowledge coverage statistics |
| `lory export [paths] [--since <date>] [--trailer-type <type>] [--format json\|human\|compact]` | Export decision context as JSONL or text |
| `lory preflight` | Combined pre-PR check (validate + stale + coverage + review) |
| `lory stale [paths] [--older-than-days <days>] [--threshold <0.0-1.0>]` | Detect outdated assumptions |
| `lory review [--base <ref>\|--staged]` | Check changes against decision context and report violations |
| `lory commit --from-json <json> \| --interactive` | Create a lory-enriched commit |
| `lory validate [--count <n>]` | Check recent commits against the protocol |
| `lory backfill [--range <rev>] [--limit <n>] [--model <name>] [--provider <name>] [--dry-run]` | Backfill existing commits via LLM (see [Backfill Setup](#backfill-setup)) |
| `lory doctor` | Diagnose installation health |
| `lory completions <shell>` | Generate shell completions (bash/zsh/fish/elvish/powershell) |

### Backfill Setup

The `backfill` command uses an LLM to generate structured decision trailers for existing commits. It requires an API key set via environment variable:

- **Anthropic** (default): `ANTHROPIC_API_KEY`
- **OpenAI**: `OPENAI_API_KEY`

Copy `.env.example` to `.env` and fill in the appropriate key, or export the variable directly in your shell.

### Global Flags

- `--no-index` — skip persistent index, query git directly (applies to all commands)
- `--quiet` — suppress non-essential output (currently only affects `lory init`)

## Build & Run

Requires Rust 1.88+ (2024 edition).

```bash
# Build all crates
cargo build --workspace

# Run the CLI
cargo run -p lory-cli -- --help

# Run tests
cargo test --workspace

# Check formatting and lints
cargo fmt --check
cargo clippy --workspace -- -D warnings

# Release build (with LTO and stripping)
cargo build --release --workspace
```

## Documentation

- [Technical Specification](docs/lory-spec.md) — full project spec
- [Agent Developer Guide](docs/AGENT_GUIDE.md) — integration guide for AI agents
- [Trailer Protocol Reference](docs/PROTOCOL.md) — git trailer format reference
- [Usage Guide & Evaluation Framework](docs/lory-usage-guide.md)
- [Changelog](CHANGELOG.md) — version history

## Troubleshooting

| Symptom | Fix |
|---------|-----|
| "No lory context found" | Run `lory init` first to create the `.lory/` directory and index. |
| Index out of sync with recent commits | Run `lory init --rebuild` to recreate the index from scratch. |
| Backfill rate limiting (HTTP 429 errors) | Reduce `--limit` or add wait time between runs. |
| General health check | Run `lory doctor` to diagnose installation and index issues. |

## License

[MIT](LICENSE)
