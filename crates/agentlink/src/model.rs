//! Shared data types: what the store returns, the wire carries and tools print.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum message body size (spec §7.1).
pub const BODY_CAP: usize = 64 * 1024;

macro_rules! str_enum {
    ($name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$variant),)+ _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(AgentKind { Claude => "claude", Codex => "codex", Other => "other" });
str_enum!(Origin { Live => "live", Launched => "launched" });
str_enum!(MsgType {
    Message => "message",
    Task => "task",
    ReviewRequest => "review_request",
    Status => "status",
    Result => "result",
    Chat => "chat",
});
str_enum!(DeliveryStatus {
    Pending => "pending",
    Assigned => "assigned",
    Launched => "launched",
    Answered => "answered",
    Capped => "capped",
    Failed => "failed",
    Dropped => "dropped",
});
str_enum!(MsgState { Queued => "queued", Delivered => "delivered", Read => "read" });
str_enum!(TaskKind { Task => "task", Review => "review" });
str_enum!(TaskStatus {
    Open => "open",
    Claimed => "claimed",
    InProgress => "in_progress",
    Done => "done",
    Failed => "failed",
    Cancelled => "cancelled",
});
str_enum!(LaunchMode { Review => "review", Write => "write", Read => "read" });
str_enum!(LaunchStatus {
    Queued => "queued",
    Running => "running",
    Exited => "exited",
    Failed => "failed",
    Killed => "killed",
    TimedOut => "timed_out",
});
str_enum!(Verdict { Approve => "approve", Comment => "comment", ChangesRequested => "changes_requested" });

impl TaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub file: String,
    #[serde(default)]
    pub line: Option<u32>,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub verdict: Verdict,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    pub network: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `"{kind}@{repo_name}#{seq}"`, e.g. `claude@agentlink#1`.
    pub id: String,
    pub kind: AgentKind,
    pub repo: String,
    pub origin: Origin,
    pub online: bool,
    /// The tool's own session ID, once a hook (or its launch) told the broker.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: i64,
    pub thread_id: i64,
    pub from: String,
    pub msg_type: MsgType,
    pub subject: Option<String>,
    /// First 200 characters of the body.
    pub preview: String,
    pub task_id: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub thread_id: i64,
    pub from: String,
    /// The bound recipient agent, or `None` while still addressed to a kind.
    pub to: Option<String>,
    pub msg_type: MsgType,
    pub subject: Option<String>,
    pub body: String,
    pub refs: Value,
    pub task_id: Option<i64>,
    pub hop: u32,
    pub state: MsgState,
    pub created_at: i64,
}

impl Message {
    pub fn summary(&self) -> MessageSummary {
        MessageSummary {
            id: self.id,
            thread_id: self.thread_id,
            from: self.from.clone(),
            msg_type: self.msg_type,
            subject: self.subject.clone(),
            preview: preview(&self.body),
            task_id: self.task_id,
            created_at: self.created_at,
        }
    }
}

/// First 200 characters (not bytes) of `body`.
pub fn preview(body: &str) -> String {
    body.chars().take(200).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: i64,
    pub thread_id: i64,
    pub kind: TaskKind,
    pub requester: String,
    pub assignee: Option<String>,
    pub to: String,
    pub title: String,
    pub instructions: String,
    pub write: bool,
    pub pr: Option<String>,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub focus: Option<String>,
    pub status: TaskStatus,
    pub result: Option<Value>,
    pub hop: u32,
    pub created_at: i64,
    pub updated_at: i64,
    /// What the broker fetched for a headless reviewer (PR metadata, diff or a pointer to it).
    #[serde(default)]
    pub context: Option<String>,
}

/// One headless start (or resume) of an agent by the broker (spec §7.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchInfo {
    pub id: i64,
    pub task_id: Option<i64>,
    pub thread_id: i64,
    pub kind: AgentKind,
    pub repo_id: i64,
    pub mode: LaunchMode,
    pub hop: u32,
    pub status: LaunchStatus,
    /// Why it is queued, or why it failed.
    pub reason: Option<String>,
    pub workdir: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub resume_of: Option<i64>,
    /// Who caused it (the task's requester, or the waking sender): gets the status notes.
    pub requester: String,
    pub prompt: String,
    pub pid: Option<u32>,
    pub log_path: Option<PathBuf>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub keep_until: Option<i64>,
    /// A background turn for a group chat (M3): which chat and member.
    #[serde(default)]
    pub chat_id: Option<i64>,
    #[serde(default)]
    pub member_id: Option<i64>,
}

/// A group chat (spec M3 §5.2): an M1 thread with members.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub id: i64,
    pub thread_id: i64,
    pub title: String,
    pub repo_id: i64,
    /// "background turns may edit" (on by default).
    pub may_edit: bool,
    pub closed: bool,
    /// AI-to-AI deliveries since the user last acted (the loop cap).
    pub ai_deliveries: u32,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    pub last_stat: Option<String>,
}

/// One session in a group chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMember {
    pub id: i64,
    pub chat_id: i64,
    /// What others name it by: `@{label}`.
    pub label: String,
    pub kind: AgentKind,
    pub session_id: String,
    pub repo_id: i64,
    /// Where the session last worked.
    pub workdir: PathBuf,
    /// Its session no longer exists.
    pub gone: bool,
    /// Its window has been told it is in the chat.
    pub told: bool,
    /// The user chose to resume it even though it may be open.
    pub released: bool,
}

/// One named member of one post: how it is getting to them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub id: i64,
    pub chat_id: i64,
    pub post_id: i64,
    pub member_id: i64,
    /// Caused by an AI's post (counts toward the cap).
    pub by_ai: bool,
    pub status: DeliveryStatus,
    pub agent_id: Option<String>,
    pub launch_id: Option<i64>,
    pub pushed: bool,
    pub reason: Option<String>,
}

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
