//! `lory commit` — author a Lory-enriched commit.
//!
//! Interactive or JSON-driven commit creation that produces properly formatted
//! commit messages with Lory trailers.
//! See spec Section 8: `lory commit`.

use std::io::{self, BufRead, Read};

use lory_core::author::commit;

/// clap's `ArgGroup` enforces that exactly one of `--from-json` and
/// `--interactive` is present at argument-parse time, so the old
/// runtime "neither specified" branch (which used to return
/// `LoryError::Other("specify --from-json or --interactive")`) is no
/// longer reachable. Missing-argument errors belong to clap, not to
/// `LoryError`.
#[derive(Debug, clap::Args)]
#[command(group = clap::ArgGroup::new("commit_mode")
    .args(["from_json", "interactive"])
    .required(true)
    .multiple(false))]
pub struct Args {
    /// Accept a JSON LoryAtom and create a git commit.
    /// Use '-' to read JSON from stdin.
    #[arg(long)]
    pub from_json: Option<String>,

    /// Prompt interactively for each trailer field
    #[arg(long)]
    pub interactive: bool,
}

pub fn run(args: &Args) -> Result<(), lory_core::LoryError> {
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let parser = lory_core::git::parser::GitParser::open(&cwd)?;
    let repo_root = parser.workdir()?;

    let builder = if let Some(ref json_arg) = args.from_json {
        let json = if json_arg == "-" {
            // Read JSON from stdin with size limit
            let mut buf = Vec::new();
            io::stdin()
                .lock()
                .take(commit::MAX_STDIN_SIZE as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(commit::CommitError::Io)?;
            if buf.len() > commit::MAX_STDIN_SIZE {
                return Err(commit::CommitError::StdinTooLarge {
                    limit: commit::MAX_STDIN_SIZE,
                }
                .into());
            }
            String::from_utf8(buf).map_err(|e| {
                commit::CommitError::Io(io::Error::new(io::ErrorKind::InvalidData, e))
            })?
        } else {
            json_arg.clone()
        };
        commit::from_json(&json)?
    } else if args.interactive {
        // Interactive prompts go to stderr — stdout is reserved for the
        // commit SHA so callers can capture it via redirection like
        // `lory commit --interactive > sha.txt` (lory-ins9). Previously
        // prompts went to stdout and the SHA to stderr, the opposite of
        // Unix convention for interactive I/O.
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let stderr = io::stderr();
        let mut writer = stderr.lock();
        commit::from_interactive(&mut reader, &mut writer)?
    } else {
        // clap's ArgGroup(required = true) makes this branch unreachable;
        // it still exists in the match shape because the `else if` above
        // is syntactically a refutable `if`. A panic here would trip
        // immediately if the ArgGroup guard were ever accidentally
        // removed — cheaper than silently re-adding an untyped error.
        unreachable!("clap ArgGroup should enforce exactly one of --from-json / --interactive");
    };

    // Build the commit message
    let message = builder.build()?;

    // Show preview
    eprintln!("--- Preview ---");
    eprintln!("{message}");
    eprintln!("--- End Preview ---");

    // In interactive mode, ask for confirmation
    if args.interactive {
        eprint!("\nCreate commit? [Y/n]: ");
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(commit::CommitError::Io)?;
        let answer = line.trim().to_lowercase();
        if answer == "n" || answer == "no" {
            eprintln!("Aborted.");
            return Ok(());
        }
    }

    // Create the commit. The SHA goes to stdout so callers can capture
    // it via `lory commit ... > sha.txt` — the rest of the chatter
    // (preview, confirmation prompt, etc.) stayed on stderr (lory-ins9).
    let oid = commit::create_commit(&repo_root, &message, None)?;
    let short = lory_core::output::short_hash(&oid, 7);
    eprintln!("Created commit {short}");
    println!("{oid}");

    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    /// Minimal wrapper to test `Args` parsing via clap.
    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(flatten)]
        args: super::Args,
    }

    #[test]
    fn from_json_flag_accepted() {
        let cli = TestCli::try_parse_from(["test", "--from-json", r#"{"intent":"test"}"#]).unwrap();
        assert_eq!(cli.args.from_json.as_deref(), Some(r#"{"intent":"test"}"#));
        assert!(!cli.args.interactive);
    }

    #[test]
    fn interactive_flag_accepted() {
        let cli = TestCli::try_parse_from(["test", "--interactive"]).unwrap();
        assert!(cli.args.interactive);
        assert!(cli.args.from_json.is_none());
    }

    #[test]
    fn stdin_marker_accepted_for_from_json() {
        let cli = TestCli::try_parse_from(["test", "--from-json", "-"]).unwrap();
        assert_eq!(cli.args.from_json.as_deref(), Some("-"));
    }

    #[test]
    fn no_flags_rejected_at_parse_level() {
        // Regression for AUD-ARCHITECTURE-TG9yeUVy: the missing-argument
        // check used to be a runtime branch inside `run()` that returned
        // `LoryError::Other("specify --from-json or --interactive")`.
        // clap's `ArgGroup(required = true)` now enforces it at parse
        // time, so the error never reaches LoryError at all. This test
        // pins the new boundary: `lory commit` with no flags must fail
        // at parse time with MissingRequiredArgument.
        let result = TestCli::try_parse_from(["test"]);
        let err = result.expect_err("no-flags invocation must fail at parse time");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn both_flags_conflict_at_parse_level() {
        // clap enforces mutual exclusion via conflicts_with.
        let result =
            TestCli::try_parse_from(["test", "--from-json", r#"{"intent":"x"}"#, "--interactive"]);
        assert!(
            result.is_err(),
            "expected parse error when both --from-json and --interactive are given"
        );
    }
}
