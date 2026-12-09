//! The broker wire protocol: length-prefixed JSON frames carrying a
//! [`Request`] one way and a [`Response`] back.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hooks::HookEvent;
use crate::model::{AgentKind, Origin, TaskStatus};
use crate::store::TaskRole;

/// Largest frame either side accepts (1 MiB).
pub const MAX_FRAME_LEN: u32 = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Shutdown,
    /// Bind this connection to a new agent (an MCP session).
    Register {
        kind: AgentKind,
        repo_path: PathBuf,
        parent_pid: u32,
        origin: Origin,
        /// Set by a launched agent (`$AGENTLINK_LAUNCH`): the launch it belongs to.
        #[serde(default)]
        launch_id: Option<i64>,
        /// The id this session had before a reconnect: reused if that agent is offline.
        #[serde(default)]
        previous_id: Option<String>,
    },
    Whoami,
    ListAgents,
    Send {
        to: String,
        body: String,
        #[serde(default)]
        subject: Option<String>,
        #[serde(default)]
        thread_id: Option<i64>,
        #[serde(default)]
        wake: bool,
    },
    Inbox {
        #[serde(default = "yes")]
        unread_only: bool,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    ReadMessage {
        id: i64,
    },
    ReadThread {
        thread_id: i64,
    },
    Reply {
        message_id: i64,
        body: String,
    },
    /// Block until matching unread mail exists or the timeout (max 50 s) runs out.
    Wait {
        timeout_ms: u64,
        #[serde(default)]
        thread_id: Option<i64>,
        #[serde(default)]
        from: Option<String>,
    },
    DelegateTask {
        to: String,
        title: String,
        instructions: String,
        #[serde(default)]
        write: bool,
        #[serde(default)]
        repo: Option<String>,
        #[serde(default)]
        base_branch: Option<String>,
    },
    RequestReview {
        to: String,
        #[serde(default)]
        pr: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        focus: Option<String>,
    },
    ListTasks {
        role: TaskRole,
        #[serde(default)]
        status: Option<TaskStatus>,
    },
    GetTask {
        id: i64,
    },
    UpdateTask {
        id: i64,
        status: TaskStatus,
        #[serde(default)]
        note: Option<String>,
    },
    CompleteTask {
        id: i64,
        result: Value,
        outcome: TaskStatus,
    },
    CancelTask {
        id: i64,
    },
    /// From `agentlink hook`: which agent is this, and what mail should be shown?
    HookPoll {
        ancestor_pids: Vec<u32>,
        cwd: PathBuf,
        event: HookEvent,
        #[serde(default)]
        tool: Option<AgentKind>,
        mark_pushed: bool,
        /// The host's session ID, from the hook's stdin.
        #[serde(default)]
        session_id: Option<String>,
        /// `$AGENTLINK_LAUNCH`: the hook runs inside this background launch.
        #[serde(default)]
        launch: Option<i64>,
    },
    /// Claim the user role on this connection (`agentlink chat`, `chat-close`).
    /// Refused when `ancestor_pids` include a live agent's host.
    ChatOpen {
        ancestor_pids: Vec<u32>,
    },
    /// (user) Recent Claude Code and Codex sessions, to start a chat with.
    ChatSessions,
    /// (user) Start a group chat with these sessions.
    ChatCreate {
        title: String,
        members: Vec<MemberSpec>,
    },
    /// Post in a chat: as the user from a user connection, else as the agent.
    ChatPost {
        chat_id: i64,
        body: String,
    },
    /// Chats: all of them for the user, an agent's own for an agent.
    ChatList {
        #[serde(default)]
        include_closed: bool,
    },
    /// A chat's posts after `after_id` and its members' states; waits up to
    /// `wait_ms` (max 25 s) for a new post when there is none.
    ChatView {
        chat_id: i64,
        #[serde(default)]
        after_id: i64,
        #[serde(default)]
        wait_ms: u64,
    },
    /// (user) Turn "background turns may edit" on or off.
    ChatSetEdit {
        chat_id: i64,
        may_edit: bool,
    },
    /// (user) Resume a member held as maybe-open anyway.
    ChatRelease {
        chat_id: i64,
        label: String,
    },
    /// (user) Point a member at another session.
    ChatReplace {
        chat_id: i64,
        label: String,
        session_id: String,
    },
    /// (user) Close a chat.
    ChatClose {
        chat_id: i64,
    },
    /// (agent) Start a group chat with the user and `with` ("claude", "codex" or a session ID).
    StartGroupChat {
        with: String,
        #[serde(default)]
        title: Option<String>,
    },
    /// (agent) Wait up to `timeout_ms` (max 50 s) for a post after `after_id`
    /// from one of `from_labels`.
    WaitChat {
        chat_id: i64,
        after_id: i64,
        from_labels: Vec<String>,
        timeout_ms: u64,
    },
    /// Pause or resume hook pushes (and, in milestone 2, launches).
    SetPaused {
        paused: bool,
    },
    /// Human CLI: stop a task's launches (and fail the task).
    Kill {
        task_id: i64,
    },
    /// Human CLI: remove expired worktrees, prune old threads.
    Gc,
    /// Human CLI: recent messages, or one thread.
    Log {
        #[serde(default)]
        thread_id: Option<i64>,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    /// Human CLI: messages with id > `after_id`.
    Tail {
        after_id: i64,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    /// Human CLI: live agents and unfinished tasks.
    Ps,
    ReposList,
    ReposAdd {
        path: PathBuf,
    },
    ReposRm {
        name: String,
    },
    ReposSet {
        name: String,
        network: bool,
    },
}

fn yes() -> bool {
    true
}

fn default_limit() -> u32 {
    50
}

/// Longest a single `Wait` may block (below Codex's 60 s tool timeout).
pub const MAX_WAIT_MS: u64 = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotRegistered,
    UnknownTarget,
    UnknownRepo,
    BodyTooLarge,
    NotFound,
    Forbidden,
    Invalid,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRegistered => "not_registered",
            Self::UnknownTarget => "unknown_target",
            Self::UnknownRepo => "unknown_repo",
            Self::BodyTooLarge => "body_too_large",
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::Invalid => "invalid",
            Self::Internal => "internal",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    Ok { data: Value },
    Err { code: ErrorCode, message: String },
}

/// Write one frame: u32 big-endian length, then the JSON bytes.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    let len = u32::try_from(bytes.len())
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
    let mut frame = Vec::with_capacity(4 + bytes.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&bytes);
    w.write_all(&frame)?;
    w.flush()
}

/// Read one frame. `Ok(None)` on a clean EOF before the header. A declared
/// length over [`MAX_FRAME_LEN`] is refused before anything is allocated.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<Option<T>> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_be_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes refused"),
        ));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// A session to put in a group chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberSpec {
    pub kind: AgentKind,
    pub session_id: String,
}
