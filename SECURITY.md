# Security Policy

## Supported Versions

| Version | Supported |
|---------|-----------|
| Latest on `main` | Yes |

## Reporting a Vulnerability

If you discover a security vulnerability, please report it responsibly:

1. **GitHub Security Advisory** (preferred): Open a [private security advisory](../../security/advisories/new) on this repository.
2. **Email**: Contact the maintainer via the email on their [GitHub profile](https://github.com/jankowskim).

Please do **not** open a public issue for security vulnerabilities.

We aim to acknowledge reports within 48 hours and provide a fix or mitigation plan within 7 days.

## Security Practices

- **Input validation**: All git trailer values and user-supplied paths are sanitized (ANSI escape sequences, BiDi control characters, C0/C1 control codes, null bytes are stripped or rejected).
- **No eval / no shell injection**: User input is never passed to `eval`, `sh -c`, or equivalent. Subprocess arguments use direct exec, not shell expansion.
- **SQL parameterized queries**: All SQLite queries use parameterized statements; no string interpolation of user input into SQL.
- **Trailer injection prevention**: Multi-line or crafted trailer values cannot inject additional trailers.
- **Dependency auditing**: `cargo-deny` is configured to block known-vulnerable and unmaintained dependencies.
