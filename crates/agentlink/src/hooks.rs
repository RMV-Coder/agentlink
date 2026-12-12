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
//!   `{"hookSpecificOutput":{"hookEventName":…,"additionalContext":…}}`;
//! - UserPromptSubmit: `{"decision":"block","reason":…}` drops the prompt
//!   (Codex since its hooks engine; checked against openai/codex main).
//!
//! Codex runs a non-managed hook only after the user trusts it (`/hooks`).
//!
//! Because the Stop reason becomes a prompt, it carries **no peer-written
//! text**: only message ids, types and senders. The agent reads the content
//! through the MCP tools, where it is framed as peer content.
//!
//! A hook must never break its host: it never starts a broker, gives up after
//! 2 s, and on any error prints nothing and exits 0.

use std::io::{Read, Write};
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

/// The hook's stdout, or `None` for no output.
///
/// - `mail`: unread peer mail (listed by id, type and sender only);
/// - `notes`: agentlink's own lines (group-chat notices), never peer text;
/// - `block`: a PromptSubmit that must not run (a background group-chat turn
///   is running in this session). Both Claude Code and Codex drop the prompt
///   and show the reason.
///
/// `_tool` is which program called; the output is the same for both today.
pub fn render(
    event: HookEvent,
    _tool: Option<AgentKind>,
    mail: &[MessageSummary],
    notes: &[String],
    block: Option<&str>,
) -> Option<String> {
    if event == HookEvent::PromptSubmit
        && let Some(b) = block
    {
        return Some(json!({ "decision": "block", "reason": b }).to_string());
    }
    if mail.is_empty() && notes.is_empty() {
        return None;
    }
    let n = mail.len();
    let v = match event {
        HookEvent::Stop => {
            let mut reason = String::new();
            if n > 0 {
                reason.push_str(&format!(
                    "agentlink: {n} new message(s) from peer agents:
"
                ));
                for m in mail {
                    reason.push_str(&format!(
                        "- [M{}] {} from {}{}
",
                        m.id,
                        m.msg_type,
                        m.from,
                        m.task_id
                            .map(|t| format!(" (task T{t})"))
                            .unwrap_or_default()
                    ));
                }
            }
            if !notes.is_empty() {
                reason.push_str(
                    "agentlink group chat:
",
                );
                for note in notes {
                    reason.push_str(&format!(
                        "- {note}
"
                    ));
                }
            }
            reason.push_str(if n > 0 {
                "Use read_message / get_task to read them, then continue."
            } else {
                "Read the chat with read_thread and answer with post_to_chat, then continue."
            });
            return Some(json!({ "decision": "block", "reason": reason }).to_string());
        }
        HookEvent::SessionStart | HookEvent::PromptSubmit => {
            let mut lines: Vec<String> = notes.to_vec();
            if n > 0 {
                lines.push(format!(
                    "agentlink: you have {n} unread message(s) from peer agents (check_inbox)."
                ));
            }
            lines.join(
                "
",
            )
        }
    };
    Some(context(event, v))
}

fn context(event: HookEvent, text: String) -> String {
    let name = if event == HookEvent::SessionStart {
        "SessionStart"
    } else {
        "UserPromptSubmit"
    };
    json!({ "hookSpecificOutput": {
        "hookEventName": name,
        "additionalContext": text,
    }})
    .to_string()
}

#[derive(Deserialize, Default)]
struct HookInput {
    cwd: Option<PathBuf>,
    /// Set by the host when this Stop follows a continuation a Stop hook asked for.
    #[serde(default)]
    stop_hook_active: bool,
    /// The host's session ID.
    #[serde(default)]
    session_id: Option<String>,
}

fn poll(
    home: &Home,
    event: HookEvent,
    tool: Option<AgentKind>,
    input: &HookInput,
) -> Option<String> {
    let mut client = Client::connect(home).ok()?;
    let cwd = input.cwd.clone().or_else(|| std::env::current_dir().ok())?;
    // Spec §7.2: never extend a turn that a Stop hook already extended; the
    // mail stays unpushed for the next ordinary Stop. The broker still hears
    // that the turn ended (`mark_pushed: false`), and nothing is printed.
    let extended = event == HookEvent::Stop && input.stop_hook_active;
    let v: Value = client
        .call(&Request::HookPoll {
            ancestor_pids: procs::ancestors(std::process::id(), 16),
            cwd,
            event,
            tool,
            mark_pushed: event == HookEvent::Stop && !extended,
            // (`false`: the broker marks nothing; the turn still ends.)
            session_id: input.session_id.clone(),
            launch: std::env::var("AGENTLINK_LAUNCH")
                .ok()
                .and_then(|l| l.parse().ok()),
        })
        .ok()?;
    if extended {
        return None;
    }
    let mail: Vec<MessageSummary> = serde_json::from_value(v["mail"].clone()).ok()?;
    let notes: Vec<String> = serde_json::from_value(v["notes"].clone()).unwrap_or_default();
    render(event, tool, &mail, &notes, v["block"].as_str())
}

/// Run a hook: print the response (if any), then end the process with exit
/// code 0. It gives up waiting after [`DEADLINE`], even if stdin is never
/// closed, and the process is gone by [`WATCHDOG`] whatever happens.
pub fn run(home: Home, event: HookEvent, tool: Option<AgentKind>) -> ! {
    std::thread::spawn(|| {
        std::thread::sleep(WATCHDOG);
        end_process();
    });
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut raw = String::new();
        let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut raw);
        let input: HookInput = serde_json::from_str(&raw).unwrap_or_default();
        let _ = tx.send(poll(&home, event, tool, &input));
    });
    if let Ok(Some(out)) = rx.recv_timeout(DEADLINE) {
        // Not `println!`: it panics (exit code 101) if the host closed the pipe.
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{out}");
        let _ = stdout.flush();
    }
    end_process()
}

/// The hook process's whole life, from `main` to exit.
const WATCHDOG: Duration = Duration::from_secs(5);

/// End this process now, with exit code 0.
///
/// On Windows this skips the normal exit path. A hook once stayed alive for
/// two hours after its host gave up on it (2026-12-10), and nothing before
/// exit can block that long. The likely cause is the normal exit itself
/// deadlocking: it cuts off the thread still talking to the broker, then runs
/// library shutdown that may need a lock that thread held. `TerminateProcess`
/// runs none of that. Everything written to stdout has been flushed by then.
fn end_process() -> ! {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
        // closing; terminating our own process has no other precondition.
        unsafe {
            TerminateProcess(GetCurrentProcess(), 0);
        }
    }
    std::process::exit(0)
}
