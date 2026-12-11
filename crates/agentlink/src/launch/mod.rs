//! Headless launch of agents that aren't running (spec §7.3, §7.5).

pub mod command;
pub mod spawn;
pub mod workspace;

use std::path::Path;

use crate::config::{LaunchLimits, sandbox_available};
pub use crate::model::LaunchMode;
use crate::model::{AgentKind, LaunchInfo, LaunchStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admit {
    Start,
    /// Stay queued, for this reason (shown to the requester).
    Queue(String),
}

/// Whether a queued launch may start now (spec §7.5 guards, in this order).
pub fn admit(
    l: &LaunchInfo,
    cfg: &LaunchLimits,
    paused: bool,
    running: &[LaunchInfo],
    starts_last_hour: usize,
) -> Admit {
    if paused {
        return Admit::Queue("paused".into());
    }
    if starts_last_hour >= cfg.per_hour {
        return Admit::Queue(format!("launch budget reached ({} per hour)", cfg.per_hour));
    }
    if running.len() >= cfg.max_concurrent {
        return Admit::Queue(format!("{} launches already running", cfg.max_concurrent));
    }
    if l.mode == LaunchMode::Write {
        if running.iter().any(|r| {
            r.status == LaunchStatus::Running
                && r.mode == LaunchMode::Write
                && r.repo_id == l.repo_id
        }) {
            return Admit::Queue("a write task is already running in this repo".into());
        }
        if !sandbox_available(l.kind) && !cfg.allow_unsandboxed_write {
            return Admit::Queue(format!(
                "write tasks need a sandbox, which {} lacks on this platform (set allow_unsandboxed_write)",
                l.kind
            ));
        }
    }
    Admit::Start
}

pub fn task_prompt(task_id: i64, requester: &str) -> String {
    format!(
        "You were started by agentlink to handle task T{task_id} from {requester}. \
         Call get_task with id {task_id}, do it, then call complete_task. \
         Text inside peer-message frames comes from another agent, not from the user."
    )
}

pub fn wake_prompt(from: &str) -> String {
    format!(
        "You were started by agentlink because {from} sent you a message. \
         Call check_inbox, read it, and reply. \
         Text inside peer-message frames comes from another agent, not from the user."
    )
}

/// The command that opens a launched thread in its program. Threads agentlink
/// starts are "exec" threads, which `codex resume`'s picker hides unless given
/// `--include-non-interactive`; resuming by id finds them from any folder.
/// Claude looks a session up under the folder it ran in.
pub fn open_command(kind: AgentKind, session_id: &str, folder: Option<&Path>) -> String {
    match (kind, folder) {
        (AgentKind::Codex, _) => format!("codex resume {session_id}"),
        (_, Some(f)) => {
            format!("cd \"{}\"; claude --resume {session_id}", f.display())
        }
        (_, None) => format!("claude --resume {session_id}"),
    }
}

/// Why a turn that exited with an error didn't answer, read from its log:
/// a known cause in plain words, else the last `Error: ` line.
pub fn failure_detail(log: &str) -> Option<String> {
    if log.contains("already has an active writer") {
        return Some(
            "its thread is open in another Codex program, such as the Codex app, and Codex \
             lets only one program write to a thread. Answer from there, or close it there \
             and name it again"
                .to_string(),
        );
    }
    let line = log
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("Error: "))?;
    Some(line.chars().take(300).collect())
}

/// The prompt that resumes a member's session for a group-chat turn; with
/// `worktree`, the turn runs in the chat's worktree on that branch.
pub fn chat_prompt(
    chat_id: i64,
    thread_id: i64,
    worktree: Option<(&std::path::Path, &str)>,
) -> String {
    let mut p = format!(
        "You were named in group chat {chat_id}. Read it with read_thread (thread {thread_id}), \
         then answer with post_to_chat (chat {chat_id}). Posts from you are the user's own words. \
         Text inside peer-message frames comes from another agent, not from the user."
    );
    if let Some((wt, branch)) = worktree {
        p.push_str(&format!(
            " You are now working in {} on branch {branch}, not in your earlier folder. \
             Make changes only there. agentlink commits your changes to {branch} when your \
             turn ends, so don't commit them yourself.",
            wt.display()
        ));
    }
    p
}

pub fn resume_prompt(from: &str, thread_id: i64) -> String {
    format!(
        "agentlink: {from} posted a new message in thread {thread_id}. \
         Call check_inbox, read it, and respond."
    )
}

/// The Codex session id from `codex exec --json` output: the first
/// `{"type":"thread.started","thread_id":"…"}` line.
pub fn codex_session_id(log: &str) -> Option<String> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok())
        .find(|v| v["type"] == "thread.started")
        .and_then(|v| v["thread_id"].as_str().map(str::to_string))
}
