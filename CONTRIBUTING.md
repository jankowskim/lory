# Contributing to Lory

Thanks for your interest in contributing! This guide covers everything you need to get started.

## How to Contribute

1. **Fork** the repository on GitHub
2. **Clone** your fork locally
3. **Create a branch** for your change
4. **Make your changes** and verify they pass all checks
5. **Push** to your fork and open a **Pull Request**

If you're new to this workflow, GitHub has a good guide:
https://docs.github.com/en/get-started/quickstart/contributing-to-projects

## Development Setup

1. Install Rust via [rustup](https://rustup.rs/) (1.88+ required, 2024 edition)
2. Fork the repository
3. Create a feature branch (`git checkout -b feature/my-feature`)
4. Make your changes
5. Add tests for new functionality
6. Run tests and linter locally
7. Commit your changes with clear messages
8. Push to your fork
9. Open a pull request

```bash
git clone https://github.com/jankowskim/lory.git
cd lory
git checkout -b feature/my-feature
cargo build --workspace
```

Verify everything works:

```bash
cargo test --workspace
cargo clippy --workspace -- -D warnings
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

Use the pattern `<function>_<scenario>`:

```rust
#[test]
fn parse_trailer_missing_value_returns_none() { ... }

#[test]
fn query_context_no_atoms_returns_empty() { ... }
```

### Fixtures

Two test fixture helpers exist:

- **`TestRepo`** from `lory-core/src/test_fixtures.rs` — lightweight helper
  for unit tests in `lory-core`. Provides `commit()`, `add_note()`,
  `merge_commit()`, `write_file()`, and `seed_commit()` for building test
  repos with predictable state.
- **`FixtureRepo`** from `lory-cli/tests/common/` — richer helper for
  CLI integration tests. Offers `minimal()` (2 commits, fast), `new()`
  (50 commits, 60% lory density), and `large()` (1000+ commits, for
  performance tests).

Use `TestAtomBuilder` from `test_fixtures.rs` when you need a `LoryAtom`
without a real git repo.

### Coverage

Aim for coverage of core logic paths in `lory-core`. Focus on:
- Parser edge cases (malformed trailers, empty bodies, unusual encodings)
- Query engine filtering and relevance scoring
- Index round-trip correctness (write then read back)
- Stale detection heuristics (time-based, contradiction, code drift)

## Code Style

- **Formatting**: Standard `rustfmt` defaults. Run `cargo fmt` before committing.
- **Linting**: All clippy warnings are errors in CI. Run `cargo clippy --workspace -- -D warnings`.
- **Comments**: Each module file has a doc comment explaining its purpose and linking to the relevant spec section. Maintain this convention.
- **Error handling**: Use `thiserror` for error types in `lory-core`. Binary crates propagate `LoryError` from core.
- **Testing**: Unit tests go in the same file (`#[cfg(test)]` module). Integration tests go in `tests/`.

### Commit Messages

All commits to this repository must use lory trailers. See the commit format
section in `AGENTS.md` for the full template, including required trailers like
`Constraint`, `Confidence`, `Scope-risk`, and `Reversibility`. Run
`lory validate --count 1` after committing to verify format quality.

### PR Guidelines

- One logical change per PR
- All CI checks must pass (fmt, clippy, tests)
- Reference the spec section in PR descriptions when implementing new features
- Link the related issue if there is one (e.g., "Fixes #42")
- Be open to feedback during review

## Reporting Bugs

Open an issue using the **Bug Report** template. Include:
- What you did (steps to reproduce)
- What you expected to happen
- What actually happened
- Your platform and Rust version (`rustc --version`)

## Suggesting Features

Open an issue using the **Feature Request** template. Describe the problem you're trying to solve before jumping to a solution.

## Questions

For questions that aren't bugs or feature requests, open a GitHub Discussion.

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
