//! Atom-level formatting (human, compact, JSON).

use std::fmt::Write;

use lory_core::LoryAtom;
use lory_core::output::{sanitize, short_hash};
use lory_core::query::engine::ScoredAtom;

use super::Format;

/// Format a slice of scored atom references according to the chosen output format.
///
/// When `ScoredAtom::compacted` is true, a `[compacted]` marker is appended
/// to the header line (human format) or prefix line (compact format).
///
/// Returns a string without trailing newline — callers should use `println!`.
pub fn format_atoms_scored(scored_atoms: &[&ScoredAtom], format: Format) -> String {
    let raw = match format {
        Format::Human => {
            let mut out = String::with_capacity(scored_atoms.len() * 200);
            for (i, sa) in scored_atoms.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                format_human_atom(&mut out, &sa.atom, sa.compacted);
            }
            out
        }
        Format::Json => {
            let atoms: Vec<&LoryAtom> = scored_atoms.iter().map(|sa| &sa.atom).collect();
            serde_json::to_string_pretty(&atoms)
                .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}).to_string())
        }
        Format::Compact => {
            let mut out = String::with_capacity(scored_atoms.len() * 200);
            for sa in scored_atoms {
                format_compact_atom(&mut out, &sa.atom, sa.compacted);
            }
            out
        }
    };
    raw.trim_end().to_string()
}

/// Human-readable format with unicode decorators.
///
/// ```text
/// ═══ a1b2c3d (2024-03-15) ═══
/// Prevent silent session drops
/// Constraints:
///   • Auth service does not support token introspection
/// Rejected alternatives:
///   ✗ Extend token TTL to 24h → security policy violation
/// Directives:
///   ⚠ Error handling is intentionally broad
/// Confidence: high | Scope risk: narrow | Reversibility: clean
/// ```
pub(crate) fn format_human_atom(out: &mut String, atom: &LoryAtom, compacted: bool) {
    let short_hash = short_hash(&atom.commit_hash, 7);
    let date = atom.timestamp.format("%Y-%m-%d");
    let compacted_tag = if compacted { " [compacted]" } else { "" };
    let _ = writeln!(out, "═══ {short_hash} ({date}){compacted_tag} ═══");
    let _ = writeln!(out, "{}", sanitize(&atom.intent));

    if let Some(ref body) = atom.body {
        let _ = writeln!(out, "{}", sanitize(body));
    }

    if !atom.constraints.is_empty() {
        out.push_str("Constraints:\n");
        for c in &atom.constraints {
            let _ = writeln!(out, "  • {}", sanitize(c));
        }
    }

    if !atom.rejected.is_empty() {
        out.push_str("Rejected alternatives:\n");
        for r in &atom.rejected {
            let alt = sanitize(&r.alternative);
            if r.reason.is_empty() {
                let _ = writeln!(out, "  ✗ {alt}");
            } else {
                let _ = writeln!(out, "  ✗ {alt} → {}", sanitize(&r.reason));
            }
        }
    }

    if !atom.directives.is_empty() {
        out.push_str("Directives:\n");
        for d in &atom.directives {
            let _ = writeln!(out, "  ⚠ {}", sanitize(d));
        }
    }

    if !atom.tested.is_empty() {
        out.push_str("Tested:\n");
        for t in &atom.tested {
            let _ = writeln!(out, "  ✓ {}", sanitize(t));
        }
    }

    if !atom.not_tested.is_empty() {
        out.push_str("Not tested:\n");
        for t in &atom.not_tested {
            let _ = writeln!(out, "  ? {}", sanitize(t));
        }
    }

    if !atom.related.is_empty() {
        out.push_str("Related:\n");
        for rel in &atom.related {
            let short = lory_core::output::short_hash(&rel.commit_hash, 7);
            let _ = writeln!(out, "  -> {} ({})", short, rel.kind);
        }
    }

    let mut meta = Vec::new();
    if let Some(ref c) = atom.confidence {
        meta.push(format!("Confidence: {c}"));
    }
    if let Some(ref s) = atom.scope_risk {
        meta.push(format!("Scope risk: {s}"));
    }
    if let Some(ref r) = atom.reversibility {
        meta.push(format!("Reversibility: {r}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "{}", meta.join(" | "));
    }
}

pub(crate) fn format_compact_atom(out: &mut String, atom: &LoryAtom, compacted: bool) {
    let short_hash = short_hash(&atom.commit_hash, 7);
    let date = atom.timestamp.format("%Y-%m-%d");
    let compacted_tag = if compacted { " [compacted]" } else { "" };
    let _ = writeln!(
        out,
        "[{date} {short_hash}]{compacted_tag} {}",
        sanitize(&atom.intent)
    );

    for c in &atom.constraints {
        let _ = writeln!(out, "  C: {}", sanitize(c));
    }

    for r in &atom.rejected {
        let alt = sanitize(&r.alternative);
        if r.reason.is_empty() {
            let _ = writeln!(out, "  R: {alt}");
        } else {
            let _ = writeln!(out, "  R: {alt} → {}", sanitize(&r.reason));
        }
    }

    for d in &atom.directives {
        let _ = writeln!(out, "  D: {}", sanitize(d));
    }

    for t in &atom.tested {
        let _ = writeln!(out, "  T: {}", sanitize(t));
    }
    for t in &atom.not_tested {
        let _ = writeln!(out, "  NT: {}", sanitize(t));
    }

    for rel in &atom.related {
        let short = lory_core::output::short_hash(&rel.commit_hash, 7);
        let _ = writeln!(out, "  {}: {short}", rel.kind.compact_tag());
    }

    let mut meta = Vec::new();
    if let Some(ref c) = atom.confidence {
        meta.push(format!("confidence={c}"));
    }
    if let Some(ref s) = atom.scope_risk {
        meta.push(format!("scope-risk={s}"));
    }
    if let Some(ref r) = atom.reversibility {
        meta.push(format!("reversibility={r}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "  {}", meta.join(" "));
    }
}
