//! `agentlink hook <event>`: called by Claude Code / Codex hooks to deliver
//! agentlink mail into a live session (spec §7.2).
//!
//! Both tools use the same hook I/O (checked against Claude Code 2.1 and the
//! Codex hooks docs, learn.chatgpt.com/docs/hooks, for Codex 0.147):
//! - stdin: one JSON object with `cwd`, `session_id`, `hook_event_name`, and
//!   for Stop `stop_hook_active`;
//! - Stop: stdout `{"decision":"block","reason":…}` keeps the agent going,
//!   with `reason` as its next prompt (Codex treats it as a new user prompt);
//! - SessionStart / UserPromptSubmit: stdout
//!   `{"hookSpecificOutput":{"hookEventName":…,"additionalContext":…}}`.
//!
//! Codex runs a non-managed hook only after the user trusts it (`/hooks`).
//!
//! Because the Stop reason becomes a prompt, it carries **no peer-written
//! text**: only message ids, types and senders. The agent reads the content
//! through the MCP tools, where it is framed as peer content.
//!
//! A hook must never break its host: it never starts a broker, gives up after
//! 2 s, and on any error prints nothing and exits 0.

use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::Client;
use crate::model::{AgentKind, MessageSummary};
use crate::paths::Home;
use crate::procs;
use crate::wire::Request;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    Stop,
    SessionStart,
    PromptSubmit,
}

/// After this many Stop pushes in a row without a user prompt, Stop pushes
/// nothing until the next prompt.
pub const MAX_STOP_PUSHES: u32 = 10;

const DEADLINE: Duration = Duration::from_secs(2);

/// The hook's stdout for `mail`, or `None` for no output.
pub fn render(event: HookEvent, mail: &[MessageSummary]) -> Option<String> {
    if mail.is_empty() {
        return None;
    }
    let n = mail.len();
    let v = match event {
        HookEvent::Stop => {
            let mut reason = format!("agentlink: {n} new message(s) from peer agents:\n");
            for m in mail {
                reason.push_str(&format!(
                    "- [M{}] {} from {}{}\n",
                    m.id,
                    m.msg_type,
                    m.from,
                    m.task_id
                        .map(|t| format!(" (task T{t})"))
                        .unwrap_or_default()
                ));
            }
            reason.push_str("Use read_message / get_task to read them, then continue.");
            json!({ "decision": "block", "reason": reason })
        }
        HookEvent::SessionStart | HookEvent::PromptSubmit => {
            let name = if event == HookEvent::SessionStart {
                "SessionStart"
            } else {
                "UserPromptSubmit"
            };
            json!({ "hookSpecificOutput": {
                "hookEventName": name,
                "additionalContext": format!(
                    "agentlink: you have {n} unread message(s) from peer agents (check_inbox)."
                ),
            }})
        }
    };
    Some(v.to_string())
}

#[derive(Deserialize, Default)]
struct HookInput {
    cwd: Option<PathBuf>,
    /// Set by the host when this Stop follows a continuation a Stop hook asked for.
    #[serde(default)]
    stop_hook_active: bool,
}

fn poll(
    home: &Home,
    event: HookEvent,
    tool: Option<AgentKind>,
    input: &HookInput,
) -> Option<String> {
    // Spec §7.2: never extend a turn that a Stop hook already extended; the
    // mail stays unpushed for the next ordinary Stop.
    if event == HookEvent::Stop && input.stop_hook_active {
        return None;
    }
    let mut client = Client::connect(home).ok()?;
    let cwd = input.cwd.clone().or_else(|| std::env::current_dir().ok())?;
    let v: Value = client
        .call(&Request::HookPoll {
            ancestor_pids: procs::ancestors(std::process::id(), 16),
            cwd,
            event,
            tool,
            mark_pushed: event == HookEvent::Stop,
        })
        .ok()?;
    let mail: Vec<MessageSummary> = serde_json::from_value(v["mail"].clone()).ok()?;
    render(event, &mail)
}

/// Run a hook: print the response (if any). Always succeeds, within
/// [`DEADLINE`] of starting, even if stdin is never closed.
pub fn run(home: Home, event: HookEvent, tool: Option<AgentKind>) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut raw = String::new();
        let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut raw);
        let input: HookInput = serde_json::from_str(&raw).unwrap_or_default();
        let _ = tx.send(poll(&home, event, tool, &input));
    });
    if let Ok(Some(out)) = rx.recv_timeout(DEADLINE) {
        println!("{out}");
    }
}
