//! The `agentlink` command tree.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::broker::{self, BrokerOpts};
use crate::paths::Home;
use crate::{human, install};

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
    /// Register agentlink with Claude Code and Codex (MCP server + hooks).
    Install {
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
        /// Only show what would change.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove everything `install` added.
    Uninstall {
        #[arg(long)]
        yes: bool,
    },
    /// Check that everything is wired up.
    Doctor,
    /// Show recent messages (or one thread).
    Log {
        #[arg(long)]
        thread: Option<i64>,
        #[arg(short = 'n', default_value_t = 50)]
        n: u32,
        #[arg(long)]
        json: bool,
    },
    /// Watch messages as they arrive.
    Tail {
        /// Print everything so far and exit.
        #[arg(long, hide = true)]
        once: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show live agents and open tasks.
    Ps {
        #[arg(long)]
        json: bool,
    },
    /// Stop hooks delivering anything until `resume`.
    Pause,
    /// Undo `pause`.
    Resume,
    /// Manage known repos (agents can only address known repos).
    Repos {
        #[command(subcommand)]
        action: ReposCmd,
    },
    /// Show the launch limits and permission profiles in effect (agentlink.toml).
    Config,
    /// Stop a task's headless launches and fail the task.
    Kill {
        /// The task: `T12` or `12`.
        task: String,
    },
    /// Remove expired launch worktrees and prune threads past retention.
    Gc,
    /// Open the group-chat page in your browser (a local web page).
    Chat {
        /// Open this chat (`C3` or `3`).
        chat: Option<String>,
        /// Print the link without opening a browser.
        #[arg(long)]
        no_open: bool,
        /// Listen on this port instead of a random one.
        #[arg(long)]
        port: Option<u16>,
    },
    /// List group chats (open ones; `--all` adds closed ones).
    Chats {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Close a group chat: its background turns stop; its branch stays.
    ChatClose {
        /// The chat: `C3` or `3`.
        chat: String,
    },
    /// Hook entry point for Claude Code / Codex (installed by `agentlink install`).
    Hook {
        event: crate::hooks::HookEvent,
        /// Which tool is calling (used when the session can't be found by process).
        #[arg(long)]
        tool: Option<String>,
    },
}

#[derive(Subcommand)]
enum ReposCmd {
    /// List known repos.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Make a repo known so agents can address it.
    Add {
        path: std::path::PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Forget a known repo.
    Rm { name: String },
    /// Change a repo setting: `network=on` or `network=off` (headless agents only).
    Set {
        name: String,
        setting: String,
        #[arg(long)]
        json: bool,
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
            // Ends the process itself (see `hooks::end_process`).
            crate::hooks::run(home, event, tool)
        }
        Command::Install { yes, dry_run } => {
            let paths = install::Paths::detect()?;
            println!("agentlink install will:");
            for line in install::plan(&paths) {
                println!("  - {line}");
            }
            if dry_run || !(yes || confirm("Proceed?")?) {
                return Ok(ExitCode::SUCCESS);
            }
            install::install(&paths, &install::runner::RealRunner)?;
            println!(
                "
Done. Next:"
            );
            println!("  - Restart any open Claude Code / Codex sessions so they load agentlink.");
            println!(
                "  - In Codex, run /hooks once and trust the agentlink hooks (Codex skips untrusted hooks)."
            );
            println!("  - Run `agentlink doctor` to check everything.");
            Ok(ExitCode::SUCCESS)
        }
        Command::Uninstall { yes } => {
            let paths = install::Paths::detect()?;
            if !(yes || confirm("Remove agentlink from Claude Code and Codex?")?) {
                return Ok(ExitCode::SUCCESS);
            }
            install::uninstall(&paths, &install::runner::RealRunner)?;
            println!("Removed. Backups of the edited files are next to them (*.agentlink-bak).");
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor => {
            let paths = install::Paths::detect()?;
            let checks = install::doctor(&paths, &install::runner::RealRunner, &home, None);
            let mut failed = false;
            for c in &checks {
                let mark = if c.ok {
                    "✓"
                } else if c.required {
                    "✗"
                } else {
                    "!"
                };
                println!("{mark} {:<32} {}", c.name, c.detail);
                failed |= c.required && !c.ok;
            }
            Ok(if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Log { thread, n, json } => human::log(&home, thread, n, json),
        Command::Tail { once, json } => human::tail(&home, once, json),
        Command::Ps { json } => human::ps(&home, json),
        Command::Pause => human::set_paused(&home, true),
        Command::Resume => human::set_paused(&home, false),
        Command::Repos { action } => match action {
            ReposCmd::List { json } => human::repos_list(&home, json),
            ReposCmd::Add { path, json } => human::repos_add(&home, &path, json),
            ReposCmd::Rm { name } => human::repos_rm(&home, &name),
            ReposCmd::Set {
                name,
                setting,
                json,
            } => human::repos_set(&home, &name, &setting, json),
        },
        Command::Config => human::config(&home),
        Command::Kill { task } => human::kill(&home, &task),
        Command::Gc => human::gc(&home),
        Command::Chat {
            chat,
            no_open,
            port,
        } => human::chat_page(&home, chat.as_deref(), no_open, port),
        Command::Chats { all, json } => human::chats(&home, all, json),
        Command::ChatClose { chat } => human::chat_close(&home, &chat),
        Command::Mcp => {
            crate::mcp::run(home)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn confirm(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES"))
}
