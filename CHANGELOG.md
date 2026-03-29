# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

### Added
- Structured decision records from git commit trailers
- CLI commands: context, constraints, rejected, directives, coverage, stale, review, commit, validate, backfill, doctor, completions
- MCP server (lory-mcp) with 9 tools for AI agent integration
- SQLite index for fast querying
- LLM-powered backfill engine (Anthropic + OpenAI)
- Git notes support for non-destructive annotation

### Security
- Input sanitization (ANSI, BiDi, C0/C1, null bytes)
- Trailer injection prevention
- XML escape in backfill prompts
- cargo-deny policy enforcement
