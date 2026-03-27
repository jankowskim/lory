//! `lory commit` — author a Lory-enriched commit.
//!
//! Interactive or JSON-driven commit creation that produces properly formatted
//! commit messages with Lory trailers.
//! See spec Section 8: `lory commit`.

use std::io::{self, BufRead, Read};

use clap::Args as ClapArgs;

use lory_core::author::commit;

#[derive(Debug, ClapArgs)]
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
                eprintln!(
                    "error: stdin input exceeds {} byte limit",
                    commit::MAX_STDIN_SIZE
                );
                std::process::exit(1);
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
        eprintln!("error: specify --from-json or --interactive");
        eprintln!("  lory commit --from-json '{{\"intent\": \"...\"}}'");
        eprintln!("  lory commit --interactive");
        std::process::exit(1);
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
