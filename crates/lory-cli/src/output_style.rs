//! Terminal-capability detection for CLI output (lory-vyw6).
//!
//! Today lory emits no ANSI color codes but uses Unicode box-drawing and
//! glyph decorators (═══, ✓, ⚠, ✗, →) unconditionally. Downstream
//! consumers that can't render those — older terminal emulators, CI log
//! viewers, sinks capturing stdout to a file — get mangled output.
//! This module centralises two signals the formatters can consult:
//!
//! - `colors_enabled()` honours `NO_COLOR` (any non-empty value
//!   disables), `CLICOLOR_FORCE` (any non-empty value forces on), and
//!   `is_terminal` for the stream. Used as a gate if/when ANSI colors
//!   are ever added.
//! - `unicode_ok()` returns whether Unicode decorators are safe to
//!   emit. Defers to the same env vars plus an explicit
//!   `LORY_ASCII=1` opt-out for users on ASCII-only terminals.
//!
//! Both are cached in a `OnceLock` so the env + isatty checks run once
//! at startup, not on every format call.
//!
//! The helpers are `#[allow(dead_code)]` today — no formatter consults
//! them yet. Establishing the infrastructure here means the first
//! formatter that needs an ASCII fallback adopts the pattern without
//! relitigating the design; otherwise the same helpers would get
//! reinvented when colors or `LORY_ASCII` support actually lands.
#![allow(dead_code)]

use std::io::IsTerminal;
use std::sync::OnceLock;

fn env_is_set(name: &str) -> bool {
    std::env::var_os(name)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

/// True if the caller's stdout can render ANSI color sequences.
///
/// Honours (in precedence order):
/// 1. `CLICOLOR_FORCE` — always on when set.
/// 2. `NO_COLOR` — always off when set.
/// 3. `!stdout.is_terminal()` — off when piped to a file.
/// 4. Default: on if attached to a terminal.
#[must_use]
pub fn colors_enabled() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        if env_is_set("CLICOLOR_FORCE") {
            return true;
        }
        if env_is_set("NO_COLOR") {
            return false;
        }
        std::io::stdout().is_terminal()
    })
}

/// True if Unicode decorator characters (box-drawing, glyphs) are safe
/// to emit to stdout. `LORY_ASCII=1` forces ASCII fallbacks for users
/// on ASCII-only terminals; otherwise defaults to true.
#[must_use]
pub fn unicode_ok() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| !env_is_set("LORY_ASCII"))
}
