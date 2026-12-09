//! SQLite-backed store: known repos, agents, threads, messages, tasks, flags.
//!
//! One connection, used behind the broker's mutex. Times are unix millis.

mod agents;
mod chats;
mod launches;
mod messages;
mod repos;
mod tasks;

use std::path::Path;

use rusqlite::Connection;

pub use launches::NewLaunch;
pub use messages::NewMessage;
pub use repos::canonical as canonical_path;
pub use tasks::{NewTask, TaskRole};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("not found")]
    NotFound,
    #[error("message body exceeds 64 KiB")]
    BodyTooLarge,
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub struct Store {
    conn: Connection,
}

const MIGRATIONS: &[&str] = &[
    r"
CREATE TABLE repos (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL UNIQUE,
    network INTEGER NOT NULL DEFAULT 0,
    removed INTEGER NOT NULL DEFAULT 0,
    added_at INTEGER NOT NULL
);
CREATE TABLE agents (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    repo_id INTEGER NOT NULL REFERENCES repos(id),
    seq INTEGER NOT NULL,
    origin TEXT NOT NULL,
    parent_pid INTEGER NOT NULL,
    online INTEGER NOT NULL DEFAULT 1,
    registered_at INTEGER NOT NULL,
    last_seen INTEGER NOT NULL
);
CREATE TABLE threads (
    id INTEGER PRIMARY KEY,
    subject TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL REFERENCES threads(id),
    from_agent TEXT NOT NULL,
    to_agent TEXT,
    to_kind TEXT NOT NULL,
    to_repo_id INTEGER NOT NULL,
    msg_type TEXT NOT NULL,
    subject TEXT,
    body TEXT NOT NULL,
    refs TEXT NOT NULL,
    task_id INTEGER,
    hop INTEGER NOT NULL,
    state TEXT NOT NULL,
    pushed INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX messages_to ON messages(to_agent, state);
CREATE INDEX messages_unbound ON messages(to_kind, to_repo_id) WHERE to_agent IS NULL;
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL REFERENCES threads(id),
    kind TEXT NOT NULL,
    requester TEXT NOT NULL,
    assignee TEXT,
    to_target TEXT NOT NULL,
    to_kind TEXT NOT NULL,
    to_repo_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    instructions TEXT NOT NULL,
    write INTEGER NOT NULL,
    pr TEXT,
    branch TEXT,
    base_branch TEXT,
    focus TEXT,
    status TEXT NOT NULL,
    result TEXT,
    hop INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
",
    r"
CREATE TABLE launches (
    id INTEGER PRIMARY KEY,
    task_id INTEGER REFERENCES tasks(id),
    thread_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    repo_id INTEGER NOT NULL REFERENCES repos(id),
    mode TEXT NOT NULL,
    hop INTEGER NOT NULL,
    status TEXT NOT NULL,
    reason TEXT,
    workdir TEXT,
    worktree TEXT,
    branch TEXT,
    session_id TEXT,
    agent_id TEXT,
    resume_of INTEGER,
    requester TEXT NOT NULL,
    prompt TEXT NOT NULL,
    pid INTEGER,
    log_path TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    ended_at INTEGER,
    keep_until INTEGER
);
CREATE INDEX launches_status ON launches(status);
CREATE INDEX launches_thread ON launches(thread_id);
ALTER TABLE tasks ADD COLUMN context TEXT;
",
    r"
ALTER TABLE agents ADD COLUMN session_id TEXT;
ALTER TABLE launches ADD COLUMN chat_id INTEGER;
ALTER TABLE launches ADD COLUMN member_id INTEGER;
CREATE TABLE chats (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL UNIQUE REFERENCES threads(id),
    title TEXT NOT NULL,
    repo_id INTEGER NOT NULL REFERENCES repos(id),
    may_edit INTEGER NOT NULL DEFAULT 1,
    closed INTEGER NOT NULL DEFAULT 0,
    ai_deliveries INTEGER NOT NULL DEFAULT 0,
    capped_noted INTEGER NOT NULL DEFAULT 0,
    worktree TEXT,
    branch TEXT,
    base_commit TEXT,
    last_stat TEXT,
    keep_until INTEGER,
    created_at INTEGER NOT NULL
);
CREATE TABLE chat_members (
    id INTEGER PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    label TEXT NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT NOT NULL,
    repo_id INTEGER NOT NULL REFERENCES repos(id),
    workdir TEXT NOT NULL,
    gone INTEGER NOT NULL DEFAULT 0,
    told INTEGER NOT NULL DEFAULT 0,
    released INTEGER NOT NULL DEFAULT 0,
    UNIQUE(chat_id, label),
    UNIQUE(chat_id, session_id)
);
CREATE INDEX chat_members_session ON chat_members(session_id);
CREATE TABLE chat_deliveries (
    id INTEGER PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    post_id INTEGER NOT NULL,
    member_id INTEGER NOT NULL REFERENCES chat_members(id),
    by_ai INTEGER NOT NULL,
    status TEXT NOT NULL,
    agent_id TEXT,
    launch_id INTEGER,
    pushed INTEGER NOT NULL DEFAULT 0,
    reason TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX chat_deliveries_status ON chat_deliveries(status);
",
];

impl Store {
    /// Open (creating if needed) the database at `path`, in WAL mode, migrated.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS
            .iter()
            .enumerate()
            .skip(usize::try_from(version).unwrap_or(0))
        {
            conn.execute_batch(sql)?;
            conn.pragma_update(
                None,
                "user_version",
                i64::try_from(i + 1).unwrap_or(i64::MAX),
            )?;
        }
        Ok(Store { conn })
    }

    pub fn get_flag(&self, name: &str) -> Result<bool> {
        let v: Option<String> = self
            .conn
            .query_row("SELECT value FROM settings WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .map(Some)
            .or_else(none_if_missing)?;
        Ok(v.as_deref() == Some("1"))
    }

    pub fn set_flag(&self, name: &str, value: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings(name, value) VALUES(?1, ?2)
             ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            (name, if value { "1" } else { "0" }),
        )?;
        Ok(())
    }
}

fn none_if_missing<T>(e: rusqlite::Error) -> rusqlite::Result<Option<T>> {
    match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        e => Err(e),
    }
}

fn not_found(e: rusqlite::Error) -> StoreError {
    match e {
        rusqlite::Error::QueryReturnedNoRows => StoreError::NotFound,
        e => StoreError::Sqlite(e),
    }
}
