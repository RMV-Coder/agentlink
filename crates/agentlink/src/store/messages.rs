use rusqlite::{Row, params};
use serde_json::Value;

use super::{Result, Store, StoreError, not_found};
use crate::model::{
    AgentInfo, AgentKind, BODY_CAP, Message, MessageSummary, MsgState, MsgType, now_ms,
};

/// A message to insert. `to_agent: None` means "the next agent of `to_kind`
/// in `to_repo_id`" (bound later by [`Store::bind_unassigned`]).
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub thread_id: Option<i64>,
    pub from: String,
    pub to_agent: Option<String>,
    pub to_kind: AgentKind,
    pub to_repo_id: i64,
    pub msg_type: MsgType,
    pub subject: Option<String>,
    pub body: String,
    pub refs: Value,
    pub task_id: Option<i64>,
    pub hop: u32,
}

pub(super) const COLS: &str = "id, thread_id, from_agent, to_agent, msg_type, subject, body, refs, task_id, hop, state, created_at";

pub(super) fn row_message(r: &Row<'_>) -> rusqlite::Result<Message> {
    let refs: String = r.get(7)?;
    Ok(Message {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        from: r.get(2)?,
        to: r.get(3)?,
        msg_type: MsgType::parse(&r.get::<_, String>(4)?).unwrap_or(MsgType::Message),
        subject: r.get(5)?,
        body: r.get(6)?,
        refs: serde_json::from_str(&refs).unwrap_or(Value::Null),
        task_id: r.get(8)?,
        hop: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        state: MsgState::parse(&r.get::<_, String>(10)?).unwrap_or(MsgState::Queued),
        created_at: r.get(11)?,
    })
}

impl Store {
    pub(crate) fn new_thread(&self, subject: Option<&str>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO threads(subject, created_at) VALUES(?1, ?2)",
            (subject, now_ms()),
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn insert_message(&self, m: NewMessage) -> Result<Message> {
        if m.body.len() > BODY_CAP {
            return Err(StoreError::BodyTooLarge);
        }
        let thread_id = match m.thread_id {
            Some(t) => t,
            None => self.new_thread(m.subject.as_deref())?,
        };
        self.conn.execute(
            "INSERT INTO messages(thread_id, from_agent, to_agent, to_kind, to_repo_id, msg_type,
                                  subject, body, refs, task_id, hop, state, pushed, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'queued', 0, ?12)",
            params![
                thread_id,
                m.from,
                m.to_agent,
                m.to_kind.as_str(),
                m.to_repo_id,
                m.msg_type.as_str(),
                m.subject,
                m.body,
                m.refs.to_string(),
                m.task_id,
                i64::from(m.hop),
                now_ms()
            ],
        )?;
        self.message(self.conn.last_insert_rowid())
    }

    pub fn message(&self, id: i64) -> Result<Message> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM messages WHERE id = ?1"),
                [id],
                row_message,
            )
            .map_err(not_found)
    }

    pub(super) fn messages_where(
        &self,
        sql_where: &str,
        p: impl rusqlite::Params,
    ) -> Result<Vec<Message>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {COLS} FROM messages WHERE {sql_where}"))?;
        let rows = st
            .query_map(p, row_message)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Messages addressed to `agent_id`, oldest first.
    pub fn inbox(
        &self,
        agent_id: &str,
        unread_only: bool,
        limit: u32,
    ) -> Result<Vec<MessageSummary>> {
        let filter = if unread_only {
            "AND state != 'read'"
        } else {
            ""
        };
        let rows = self.messages_where(
            &format!("to_agent = ?1 AND msg_type != 'chat' {filter} ORDER BY id LIMIT ?2"),
            (agent_id, i64::from(limit)),
        )?;
        Ok(rows.iter().map(Message::summary).collect())
    }

    /// Read one message. Only its sender or recipient may read it; reading as
    /// the recipient marks it read.
    pub fn read_message(&self, id: i64, reader: &str) -> Result<Message> {
        let mut m = self.message(id)?;
        if m.to.as_deref() == Some(reader) {
            if m.state != MsgState::Read {
                self.conn
                    .execute("UPDATE messages SET state = 'read' WHERE id = ?1", [id])?;
                m.state = MsgState::Read;
            }
        } else if m.from != reader {
            return Err(StoreError::NotFound);
        }
        Ok(m)
    }

    /// Mark every message in a thread addressed to `reader` as read.
    pub fn mark_thread_read(&self, thread_id: i64, reader: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET state = 'read' WHERE thread_id = ?1 AND to_agent = ?2",
            (thread_id, reader),
        )?;
        Ok(())
    }

    pub fn thread(&self, thread_id: i64) -> Result<Vec<Message>> {
        self.messages_where("thread_id = ?1 ORDER BY id", [thread_id])
    }

    /// Bind kind-addressed messages waiting in `repo_id` to `agent`. Returns how many.
    pub fn bind_unassigned(&self, agent: &AgentInfo, repo_id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE messages SET to_agent = ?1
             WHERE to_agent IS NULL AND to_kind = ?2 AND to_repo_id = ?3
               AND msg_type != 'chat'",
            (&agent.id, agent.kind.as_str(), repo_id),
        )?)
    }

    /// Give `agent` the unread mail of offline sessions of its kind in its repo
    /// (a session that closed before reading its mail). Returns how many.
    pub fn rebind_from_offline(&self, agent: &AgentInfo, repo_id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE messages SET to_agent = ?1, pushed = 0
             WHERE state != 'read' AND msg_type != 'chat' AND to_agent IN (
                 SELECT id FROM agents
                 WHERE online = 0 AND kind = ?2 AND repo_id = ?3 AND id != ?1)",
            (&agent.id, agent.kind.as_str(), repo_id),
        )?)
    }

    /// The oldest unread message for `agent` not yet surfaced (by a wait or a
    /// Stop-hook push), optionally only in `thread_id` and/or from `from`.
    pub fn next_unsurfaced(
        &self,
        agent_id: &str,
        thread_id: Option<i64>,
        from: Option<&str>,
    ) -> Result<Option<MessageSummary>> {
        let rows = self.messages_where(
            "to_agent = ?1 AND pushed = 0 AND state != 'read' AND msg_type != 'chat'
             AND (?2 IS NULL OR thread_id = ?2) AND (?3 IS NULL OR from_agent = ?3)
             ORDER BY id LIMIT 1",
            (agent_id, thread_id, from),
        )?;
        Ok(rows.first().map(Message::summary))
    }

    /// Record that a message was shown to its recipient: queued → delivered.
    pub fn mark_surfaced(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET pushed = 1,
                 state = CASE WHEN state = 'queued' THEN 'delivered' ELSE state END
             WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    /// Whether `agent` takes part in `thread_id` (sent or received a message
    /// in it, or requested / was assigned its task).
    pub fn in_thread(&self, thread_id: i64, agent_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1
                               AND (from_agent = ?2 OR to_agent = ?2))
                 OR EXISTS(SELECT 1 FROM tasks WHERE thread_id = ?1
                               AND (requester = ?2 OR assignee = ?2))",
            (thread_id, agent_id),
            |r| r.get(0),
        )?)
    }

    /// The message that opened task `task_id` (type task or review_request).
    pub fn task_message(&self, task_id: i64) -> Result<Message> {
        self.messages_where(
            "task_id = ?1 AND msg_type IN ('task','review_request') ORDER BY id LIMIT 1",
            [task_id],
        )?
        .into_iter()
        .next()
        .ok_or(StoreError::NotFound)
    }

    /// Hand a task's messages to a launched agent: the opener (whoever it was
    /// bound to) and the thread's unread mail for that kind in that repo.
    pub fn rebind_task_mail(
        &self,
        opener_id: i64,
        thread_id: i64,
        agent: &crate::model::AgentInfo,
        repo_id: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET to_agent = ?2, pushed = 0, state = 'queued' WHERE id = ?1",
            (opener_id, &agent.id),
        )?;
        self.conn.execute(
            "UPDATE messages SET to_agent = ?2, pushed = 0
             WHERE thread_id = ?1 AND state != 'read' AND to_kind = ?3 AND to_repo_id = ?4
               AND from_agent != ?2 AND from_agent != 'agentlink' AND msg_type != 'chat'",
            (thread_id, &agent.id, agent.kind.as_str(), repo_id),
        )?;
        Ok(())
    }

    /// Bind one still-unaddressed message to `agent_id`.
    pub fn bind_message(&self, id: i64, agent_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET to_agent = ?2 WHERE id = ?1 AND to_agent IS NULL",
            (id, agent_id),
        )?;
        Ok(())
    }

    /// Unread messages to `agent_id` that no hook has pushed yet.
    pub fn unpushed(&self, agent_id: &str) -> Result<Vec<MessageSummary>> {
        let rows = self.messages_where(
            "to_agent = ?1 AND pushed = 0 AND state != 'read' AND msg_type != 'chat' ORDER BY id",
            [agent_id],
        )?;
        Ok(rows.iter().map(Message::summary).collect())
    }

    pub fn mark_pushed(&self, ids: &[i64]) -> Result<()> {
        let mut st = self
            .conn
            .prepare("UPDATE messages SET pushed = 1 WHERE id = ?1")?;
        for id in ids {
            st.execute([id])?;
        }
        Ok(())
    }

    /// All messages with `id > after`, oldest first (for `agentlink tail`).
    pub fn messages_after(&self, after: i64, limit: u32) -> Result<Vec<Message>> {
        self.messages_where("id > ?1 ORDER BY id LIMIT ?2", (after, i64::from(limit)))
    }

    /// The most recent `limit` messages, oldest first (for `agentlink log`).
    pub fn recent_messages(&self, limit: u32) -> Result<Vec<Message>> {
        let mut rows =
            self.messages_where("1 = 1 ORDER BY id DESC LIMIT ?1", [i64::from(limit)])?;
        rows.reverse();
        Ok(rows)
    }
}
