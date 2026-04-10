//! `lory commit` — author a Lory-enriched commit.
//!
//! Interactive or JSON-driven commit creation that produces properly formatted
//! commit messages with Lory trailers.
//! See spec Section 8: `lory commit`.

use std::io::{self, BufRead, Read};

use lory_core::author::commit;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Accept a JSON LoryAtom and create a git commit.
    /// Use '-' to read JSON from stdin.
    #[arg(long, conflicts_with = "interactive")]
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
                return Err(lory_core::LoryError::Other(format!(
                    "stdin input exceeds {} byte limit",
                    commit::MAX_STDIN_SIZE
                )));
            }
            String::from_utf8(buf).map_err(|e| {
                commit::CommitError::Io(io::Error::new(io::ErrorKind::InvalidData, e))
            })?
        } else {
            json_arg.clone()
        };
        commit::from_json(&json)?
    } else if args.interactive {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let stdout = io::stdout();
        let mut writer = stdout.lock();
        commit::from_interactive(&mut reader, &mut writer)?
    } else {
        return Err(lory_core::LoryError::Other(
            "specify --from-json or --interactive\n  \
             lory commit --from-json '{\"intent\": \"...\"}'\n  \
             lory commit --interactive"
                .to_string(),
        ));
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

    // Create the commit
    let oid = commit::create_commit(&repo_root, &message, None)?;
    eprintln!("Created commit {}", &oid[..7.min(oid.len())]);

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
    fn no_flags_parses_successfully() {
        // clap allows no flags — the run() function enforces the requirement.
        // This test verifies the error is a runtime check, not a clap constraint.
        let cli = TestCli::try_parse_from(["test"]).unwrap();
        assert!(cli.args.from_json.is_none());
        assert!(!cli.args.interactive);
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
