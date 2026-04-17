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

    builder.build().map_err(super::GitError::Builder)
}

/// Stage changes, validate paths, and create a git commit.
///
/// Shared helper used by both `create_commit` (atom-based, in this module)
/// and `author::commit::create_commit` (message-based).
///
/// When `files` is `Some`, only the listed paths are staged (with validation).
/// When `files` is `None`, all working-tree changes are staged (`git add -A`).
pub(crate) fn stage_and_commit(
    repo: &git2::Repository,
    message: &str,
    files: Option<&[&str]>,
) -> Result<git2::Oid, super::GitError> {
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

    let oid = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)?;
    Ok(oid)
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
    stage_and_commit(repo, &message, files)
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

    // Skip if a note already exists (never overwrite). Match explicitly
    // on `ErrorCode::NotFound` rather than `is_ok()`: the stated contract
    // is "skip if a note exists, proceed if it doesn't", but `is_ok() ==
    // false` catches BOTH "no note ref yet" AND transient errors (corrupt
    // notes index, permission denied). The old code worked only because
    // `repo.note(..., false)` would then surface the real error — which
    // is fragile and unclear. Transient errors now propagate cleanly
    // while the expected "no note" path falls through to the write below
    // (lory-c6f8).
    match repo.find_note(Some(super::LORY_NOTES_REF), oid) {
        Ok(_) => return Ok(()),
        Err(e) if e.code() == git2::ErrorCode::NotFound => {}
        Err(e) => return Err(super::GitError::Git2(e)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{TestAtomBuilder, TestRepo};

    fn minimal_atom(intent: &str) -> LoryAtom {
        TestAtomBuilder::new()
            .commit_hash("")
            .intent(intent)
            .files(&[])
            .days_ago(0)
            .build()
    }

    #[test]
    fn create_commit_succeeds_with_valid_input() {
        let t = TestRepo::new();
        t.write_file("hello.txt", "world");

        let oid = create_commit(
            &t.repo,
            &minimal_atom("add greeting file"),
            Some(&["hello.txt"]),
        );
        assert!(oid.is_ok(), "expected Ok, got {:?}", oid);

        // The returned OID should match HEAD
        let head_oid = t.repo.head().unwrap().peel_to_commit().unwrap().id();
        assert_eq!(oid.unwrap(), head_oid);
    }

    #[test]
    fn create_commit_rejects_path_with_parent_dir() {
        let t = TestRepo::new();
        t.write_file("hello.txt", "world");

        let result = create_commit(
            &t.repo,
            &minimal_atom("sneaky commit"),
            Some(&["../etc/passwd"]),
        );
        assert!(
            matches!(result, Err(super::super::GitError::InvalidPath(ref msg)) if msg.contains("..")),
            "expected InvalidPath with '..', got {:?}",
            result,
        );
    }

    #[test]
    fn create_commit_rejects_absolute_path() {
        let t = TestRepo::new();
        t.write_file("hello.txt", "world");

        let result = create_commit(
            &t.repo,
            &minimal_atom("sneaky commit"),
            Some(&["/etc/passwd"]),
        );
        assert!(
            matches!(result, Err(super::super::GitError::InvalidPath(ref msg)) if msg.contains("absolute")),
            "expected InvalidPath with 'absolute', got {:?}",
            result,
        );
    }

    #[test]
    fn create_commit_returns_nothing_to_commit_when_tree_unchanged() {
        let t = TestRepo::new();
        t.seed_commit("initial", &[("file.txt", "content")]);

        // No new changes staged — should get NothingToCommit
        let result = create_commit(&t.repo, &minimal_atom("empty change"), None);
        assert!(
            matches!(result, Err(super::super::GitError::NothingToCommit)),
            "expected NothingToCommit, got {:?}",
            result,
        );
    }

    #[test]
    fn create_commit_with_specific_files_returns_nothing_when_unchanged() {
        let t = TestRepo::new();
        t.seed_commit("initial", &[("file.txt", "content")]);

        // Specify the file explicitly but don't change it — should get NothingToCommit
        let result = create_commit(&t.repo, &minimal_atom("no-op change"), Some(&["file.txt"]));
        assert!(
            matches!(result, Err(super::super::GitError::NothingToCommit)),
            "expected NothingToCommit, got {:?}",
            result,
        );
    }

    #[test]
    fn write_lory_note_creates_note() {
        let t = TestRepo::new();
        let oid = t.seed_commit("initial commit", &[("a.txt", "a")]);

        let result = write_lory_note(&t.repo, &oid.to_string(), "test note content");
        assert!(result.is_ok(), "expected Ok, got {:?}", result);

        // Verify the note exists and has correct content
        let note = t
            .repo
            .find_note(Some(super::super::LORY_NOTES_REF), oid)
            .expect("note should exist");
        assert_eq!(note.message().unwrap(), "test note content");
    }

    #[test]
    fn write_lory_note_skips_existing_note() {
        let t = TestRepo::new();
        let oid = t.seed_commit("initial commit", &[("a.txt", "a")]);

        write_lory_note(&t.repo, &oid.to_string(), "original note")
            .expect("first write should succeed");

        // Write again — should succeed silently without overwriting
        let result = write_lory_note(&t.repo, &oid.to_string(), "replacement note");
        assert!(result.is_ok(), "expected Ok, got {:?}", result);

        // Verify the original note is still there
        let note = t
            .repo
            .find_note(Some(super::super::LORY_NOTES_REF), oid)
            .expect("note should exist");
        assert_eq!(note.message().unwrap(), "original note");
    }

    // ── Error-path tests ────────────────────────────────────────────

    #[test]
    fn write_lory_note_rejects_invalid_commit_hash() {
        let t = TestRepo::new();
        t.seed_commit("initial", &[("a.txt", "a")]);

        let result = write_lory_note(&t.repo, "not-a-valid-oid", "note content");
        assert!(
            matches!(result, Err(super::super::GitError::CommitNotFound(_))),
            "expected CommitNotFound, got {:?}",
            result,
        );
    }

    #[test]
    fn create_commit_stages_only_specified_files() {
        let t = TestRepo::new();
        t.write_file("a.txt", "aaa");
        t.write_file("b.txt", "bbb");

        // Commit only a.txt
        let oid = create_commit(&t.repo, &minimal_atom("partial stage"), Some(&["a.txt"])).unwrap();

        // Verify b.txt is NOT in the committed tree
        let commit = t.repo.find_commit(oid).unwrap();
        let tree = commit.tree().unwrap();
        assert!(tree.get_name("a.txt").is_some());
        assert!(tree.get_name("b.txt").is_none());
    }

    #[test]
    fn create_commit_with_none_files_stages_all() {
        let t = TestRepo::new();
        t.write_file("a.txt", "aaa");
        t.write_file("b.txt", "bbb");

        let oid = create_commit(&t.repo, &minimal_atom("stage all"), None).unwrap();

        let commit = t.repo.find_commit(oid).unwrap();
        let tree = commit.tree().unwrap();
        assert!(tree.get_name("a.txt").is_some());
        assert!(tree.get_name("b.txt").is_some());
    }

    #[test]
    fn atom_to_message_includes_trailers() {
        let atom = TestAtomBuilder::new()
            .intent("Fix auth flow")
            .constraints(&["Must not break API"])
            .build();
        let msg = atom_to_message(&atom).unwrap();
        assert!(msg.contains("Fix auth flow"));
        assert!(msg.contains("Constraint: Must not break API"));
    }

    #[test]
    fn atom_roundtrip_through_real_commit() {
        // End-to-end "atom -> commit -> atom" round-trip (lory-sul1).
        // The string-level `atom_to_message` / `parse_trailers` paths
        // each had their own tests, but nothing verified that a fully
        // populated atom survives an actual git write + read through
        // GitParser::walk_all.
        //
        // Asserts every trailer-bound field is preserved. `commit_hash`
        // and `timestamp` differ (git assigns those) and are excluded
        // from the comparison.
        use crate::atom::{Confidence, Reversibility, ScopeRisk};
        use crate::git::parser::GitParser;

        let t = TestRepo::new();
        t.write_file("feature.txt", "content");

        let original = TestAtomBuilder::new()
            .intent("Add the feature")
            .body("Longer body explaining why.")
            .constraints(&["Must not break API", "Must preserve backwards compat"])
            .directives(&["Watch the hot path"])
            .tested(&["unit test for happy path", "error path via mock"])
            .not_tested(&["live network conditions"])
            .confidence(Confidence::High)
            .scope_risk(ScopeRisk::Narrow)
            .reversibility(Reversibility::Clean)
            .rejected(&[("Inline cache", "memory footprint")])
            .build();

        let oid = create_commit(&t.repo, &original, Some(&["feature.txt"]))
            .expect("commit should succeed");
        let commit_hash = oid.to_string();

        let parser = GitParser::open(t.path()).expect("open parser");
        let atoms = parser.walk_all().expect("walk succeeds");
        let parsed = atoms
            .iter()
            .find(|a| a.commit_hash == commit_hash)
            .expect("round-tripped atom must appear in walk_all");

        assert_eq!(parsed.intent, original.intent);
        assert_eq!(parsed.body, original.body);
        assert_eq!(parsed.constraints, original.constraints);
        assert_eq!(parsed.directives, original.directives);
        assert_eq!(parsed.tested, original.tested);
        assert_eq!(parsed.not_tested, original.not_tested);
        assert_eq!(parsed.rejected, original.rejected);
        assert_eq!(parsed.confidence, original.confidence);
        assert_eq!(parsed.scope_risk, original.scope_risk);
        assert_eq!(parsed.reversibility, original.reversibility);
    }

    #[test]
    fn create_commit_works_on_initial_commit() {
        // First commit in a repo (no HEAD yet)
        let t = TestRepo::new();
        t.write_file("init.txt", "initial content");

        let result = create_commit(
            &t.repo,
            &minimal_atom("initial commit"),
            Some(&["init.txt"]),
        );
        assert!(
            result.is_ok(),
            "initial commit should succeed: {:?}",
            result
        );
    }
}
