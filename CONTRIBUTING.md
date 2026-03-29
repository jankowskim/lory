# Contributing to Lory

## Development Setup

1. Install Rust via [rustup](https://rustup.rs/) (1.85+ required, 2024 edition)
2. Clone the repository and build:

```bash
git clone https://github.com/jankowskim/lory.git
cd lory
cargo build --workspace
```

3. Verify everything works:

```bash
cargo test --workspace
cargo clippy -- -D warnings
cargo fmt --check
```

## Running Tests

```bash
# Run all tests
cargo test --workspace

# Run tests for a specific crate
cargo test -p lory-core
cargo test -p lory-cli
cargo test -p lory-mcp

# Run a specific test
cargo test -p lory-core test_name
```

## Test Writing Standards

### Organization

- **Unit tests** go in the same file under a `#[cfg(test)]` module.
- **Integration tests** go in the `tests/` directory at each crate root.

### Naming Convention

Use the pattern `test_<function>_<scenario>_<expected>`:

```rust
#[test]
fn test_parse_trailer_missing_value_returns_none() { ... }

#[test]
fn test_query_context_no_atoms_returns_empty() { ... }
```

### Fixtures

Use `FixtureRepo` from `tests/common/` for tests that need a git repository. This creates an isolated temp repo with predictable state.

### Coverage

Aim for coverage of core logic paths in `lory-core`. Focus on:
- Parser edge cases (malformed trailers, empty bodies, unusual encodings)
- Query engine filtering and relevance scoring
- Index round-trip correctness (write then read back)

## Code Style

- **Formatting**: Standard `rustfmt` defaults. Run `cargo fmt` before committing.
- **Linting**: All clippy warnings are errors in CI. Run `cargo clippy -- -D warnings`.
- **Comments**: Each module file has a doc comment explaining its purpose and linking to the relevant spec section. Maintain this convention.
- **Error handling**: Use `thiserror` for error types in `lory-core`. Binary crates can use `anyhow` or propagate core errors.
- **Testing**: Unit tests go in the same file (`#[cfg(test)]` module). Integration tests go in `tests/`.

## Development Workflow

Development follows the milestone plan in [`docs/lory-spec.md`](docs/lory-spec.md) Section 13:

1. **M0 — Skeleton** (this milestone): Project structure, CI, empty modules that compile
2. **M1 — Read path**: Trailer parsing, git reading, SQLite index, basic `lory context` query
3. **M2 — Write path**: `lory commit`, `lory validate`, git hooks
4. **M3 — Backfill**: LLM-powered backfill engine, `lory backfill` command
5. **M4 — MCP server**: Full MCP tool implementation via `rmcp`
6. **M5 — Polish**: Stale detection, coverage reporting, shell completions, docs

### PR Guidelines

- One logical change per PR
- All CI checks must pass (fmt, clippy, tests)
- Reference the spec section in PR descriptions when implementing new features
