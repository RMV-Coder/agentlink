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
    Daemon {
        /// Data directory (defaults to $AGENTLINK_HOME or the per-user data dir).
        #[arg(long)]
        home: Option<std::path::PathBuf>,
    },
    /// Run the MCP server on stdio (Claude Code / Codex start this).
    Mcp,
    /// Hook entry point for Claude Code / Codex (installed by `agentlink install`).
    Hook {
        event: crate::hooks::HookEvent,
        /// Which tool is calling (used when the session can't be found by process).
        #[arg(long)]
        tool: Option<String>,
    },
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
        Command::Daemon { home: explicit } => match broker::serve(
            explicit.map(Home::at).unwrap_or(home),
            BrokerOpts::default(),
        ) {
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
        Command::Hook { event, tool } => {
            let tool = tool.and_then(|t| crate::model::AgentKind::parse(&t.to_ascii_lowercase()));
            crate::hooks::run(home, event, tool);
            Ok(ExitCode::SUCCESS)
        }
        Command::Mcp => {
            crate::mcp::run(home)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
