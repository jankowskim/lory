//! `lory completions` — generate shell completions.
//!
//! Outputs shell completion scripts for bash, zsh, fish, elvish, or powershell to stdout.

use clap::CommandFactory;
use clap_complete::{Shell, generate};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Shell to generate completions for
    #[arg(value_enum)]
    pub shell: Shell,
}

pub fn run(args: &Args) {
    let mut cmd = crate::Cli::command();
    generate(args.shell, &mut cmd, "lory", &mut std::io::stdout());
}
