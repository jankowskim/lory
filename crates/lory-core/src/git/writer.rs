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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::TestAtomBuilder;
    use std::path::Path;

    /// A temporary git repository for testing.
    struct TestRepo {
        _dir: tempfile::TempDir,
        repo: git2::Repository,
    }

    impl TestRepo {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("failed to create tempdir");
            let repo = git2::Repository::init(dir.path()).expect("failed to init repo");

            let mut config = repo.config().expect("failed to get config");
            config
                .set_str("user.name", "Test Author")
                .expect("failed to set user.name");
            config
                .set_str("user.email", "test@example.com")
                .expect("failed to set user.email");

            Self { _dir: dir, repo }
        }

        fn path(&self) -> &Path {
            self.repo.workdir().expect("not a bare repo")
        }

        /// Write a file to the working directory (without staging).
        fn write_file(&self, rel_path: &str, contents: &str) {
            let full_path = self.path().join(rel_path);
            if let Some(parent) = full_path.parent() {
                std::fs::create_dir_all(parent).expect("failed to create dirs");
            }
            std::fs::write(&full_path, contents).expect("failed to write file");
        }

        /// Create a commit directly (bypassing `create_commit`), for test setup.
        fn seed_commit(&self, message: &str, files: &[(&str, &str)]) -> git2::Oid {
            let mut index = self.repo.index().expect("failed to get index");
            for (path, contents) in files {
                self.write_file(path, contents);
                index
                    .add_path(Path::new(path))
                    .expect("failed to add to index");
            }
            index.write().expect("failed to write index");
            let tree_oid = index.write_tree().expect("failed to write tree");
            let tree = self.repo.find_tree(tree_oid).expect("failed to find tree");
            let sig = self.repo.signature().expect("failed to get signature");
            let parent = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
            let parents: Vec<&git2::Commit<'_>> = parent.as_ref().map_or(vec![], |c| vec![c]);
            self.repo
                .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
                .expect("failed to create commit")
        }
    }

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
