//! Git writer — creates Lory-enriched commits and writes git notes.
//!
//! Used by the `author` module to produce commits with structured trailers,
//! and by the `backfill` module to attach notes to existing commits.
//! See spec Section 4 (Layer A) and Section 6 (Layer C: Backfill).
//!
//! **Testing:** `create_commit` and `write_lory_note` are tested indirectly
//! through the lifecycle integration tests and MCP integration tests
//! (`crates/lory-mcp/tests/mcp_tests.rs`) which exercise commit creation
//! and note writing end-to-end.

use crate::atom::LoryAtom;
use crate::author::builder::CommitBuilder;

/// Build a commit message from a `LoryAtom` using `CommitBuilder`.
fn atom_to_message(atom: &LoryAtom) -> Result<String, super::GitError> {
    let mut builder = CommitBuilder::new().intent(&atom.intent);

    if let Some(ref body) = atom.body {
        builder = builder.body(body);
    }
    for c in &atom.constraints {
        builder = builder.constraint(c);
    }
    for r in &atom.rejected {
        builder = builder.rejected(&r.alternative, &r.reason);
    }
    if let Some(c) = atom.confidence {
        builder = builder.confidence(c);
    }
    if let Some(s) = atom.scope_risk {
        builder = builder.scope_risk(s);
    }
    if let Some(r) = atom.reversibility {
        builder = builder.reversibility(r);
    }
    for d in &atom.directives {
        builder = builder.directive(d);
    }
    for t in &atom.tested {
        builder = builder.tested(t);
    }
    for n in &atom.not_tested {
        builder = builder.not_tested(n);
    }
    for r in &atom.related {
        builder = builder.related(&r.commit_hash, r.kind);
    }

    builder
        .build()
        .map_err(|e| git2::Error::from_str(&e.to_string()).into())
}

/// Create a new git commit with Lory-enriched trailers.
///
/// Formats the LoryAtom into a commit message with proper trailers,
/// stages all changes, and creates the commit in the repository.
pub fn create_commit(
    repo: &git2::Repository,
    atom: &LoryAtom,
    files: Option<&[&str]>,
) -> Result<git2::Oid, super::GitError> {
    let message = atom_to_message(atom)?;

    let mut index = repo.index()?;
    match files {
        Some(paths) => {
            for path in paths {
                let p = std::path::Path::new(path);
                if p.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(super::GitError::InvalidPath(format!(
                        "path contains '..': {path}"
                    )));
                }
                if p.is_absolute() {
                    return Err(super::GitError::InvalidPath(format!(
                        "absolute path not allowed: {path}"
                    )));
                }
                index.add_path(p)?;
            }
        }
        None => {
            index.add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)?;
            index.update_all(["*"].iter(), None)?;
        }
    }
    index.write()?;

    let tree_oid = index.write_tree()?;
    let tree = repo.find_tree(tree_oid)?;

    // Check for actual changes vs HEAD (skip for initial commit)
    if let Ok(head) = repo.head() {
        let head_tree = head.peel_to_tree()?;
        let diff = repo.diff_tree_to_tree(Some(&head_tree), Some(&tree), None)?;
        if diff.deltas().count() == 0 {
            return Err(super::GitError::NothingToCommit);
        }
    }

    let sig = repo.signature()?;

    let parents: Vec<git2::Commit<'_>> = match repo.head() {
        Ok(head) => vec![head.peel_to_commit()?],
        Err(_) => vec![],
    };
    let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();

    let oid = repo.commit(Some("HEAD"), &sig, &sig, &message, &tree, &parent_refs)?;
    Ok(oid)
}

/// Write a git note to `refs/notes/lory` for an existing commit.
///
/// The note content is the validated trailer text (not a serialized LoryAtom).
/// Skips without error if a note already exists for this commit.
///
/// Used by the backfill engine to annotate historical commits
/// without rewriting history. See spec Section 6.2.
pub fn write_lory_note(
    repo: &git2::Repository,
    commit_hash: &str,
    note_content: &str,
) -> Result<(), super::GitError> {
    let oid = git2::Oid::from_str(commit_hash)
        .map_err(|_| super::GitError::CommitNotFound(commit_hash.to_string()))?;

    // Skip if a note already exists (never overwrite)
    if repo.find_note(Some(super::LORY_NOTES_REF), oid).is_ok() {
        return Ok(());
    }

    let sig = repo.signature()?;
    repo.note(
        &sig,
        &sig,
        Some(super::LORY_NOTES_REF),
        oid,
        note_content,
        false, // don't force-overwrite
    )?;

    Ok(())
}
