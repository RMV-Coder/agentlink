//! The `agentlink` command tree.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::broker::{self, BrokerOpts};
use crate::paths::Home;

#[derive(Parser)]
#[command(
    name = "agentlink",
    version,
    about = "Let Claude Code and Codex message each other, delegate tasks and cross-review PRs."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the broker (started automatically; you rarely need this).
    #[command(hide = true)]
    Daemon,
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("agentlink: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let home = Home::resolve()?;
    match cli.command {
        Command::Daemon => match broker::serve(home, BrokerOpts::default()) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse) =>
            {
                // Another broker won the race: that's fine.
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => Err(e),
        },
    }
}
