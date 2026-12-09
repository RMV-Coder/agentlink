//! Group chats (M3): the chat rows, their members, the posts (chat-type
//! messages in the chat's thread) and the deliveries of posts to named members.

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, Row, params};
use serde_json::json;

use super::messages::{COLS, row_message};
use super::{Result, Store, StoreError, not_found};
use crate::model::{
    AgentKind, BODY_CAP, ChatInfo, ChatMember, Delivery, DeliveryStatus, Message, now_ms,
};

const CHAT_COLS: &str = "id, thread_id, title, repo_id, may_edit, closed, ai_deliveries,
                         worktree, branch, base_commit, last_stat";
const MEMBER_COLS: &str =
    "id, chat_id, label, kind, session_id, repo_id, workdir, gone, told, released";
const DELIVERY_COLS: &str =
    "id, chat_id, post_id, member_id, by_ai, status, agent_id, launch_id, pushed, reason";

fn row_chat(r: &Row<'_>) -> rusqlite::Result<ChatInfo> {
    Ok(ChatInfo {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        title: r.get(2)?,
        repo_id: r.get(3)?,
        may_edit: r.get::<_, i64>(4)? != 0,
        closed: r.get::<_, i64>(5)? != 0,
        ai_deliveries: u32::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
        worktree: r.get::<_, Option<String>>(7)?.map(PathBuf::from),
        branch: r.get(8)?,
        base_commit: r.get(9)?,
        last_stat: r.get(10)?,
    })
}

fn row_member(r: &Row<'_>) -> rusqlite::Result<ChatMember> {
    Ok(ChatMember {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        label: r.get(2)?,
        kind: AgentKind::parse(&r.get::<_, String>(3)?).unwrap_or(AgentKind::Other),
        session_id: r.get(4)?,
        repo_id: r.get(5)?,
        workdir: PathBuf::from(r.get::<_, String>(6)?),
        gone: r.get::<_, i64>(7)? != 0,
        told: r.get::<_, i64>(8)? != 0,
        released: r.get::<_, i64>(9)? != 0,
    })
}

fn row_delivery(r: &Row<'_>) -> rusqlite::Result<Delivery> {
    Ok(Delivery {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        post_id: r.get(2)?,
        member_id: r.get(3)?,
        by_ai: r.get::<_, i64>(4)? != 0,
        status: DeliveryStatus::parse(&r.get::<_, String>(5)?).unwrap_or(DeliveryStatus::Failed),
        agent_id: r.get(6)?,
        launch_id: r.get(7)?,
        pushed: r.get::<_, i64>(8)? != 0,
        reason: r.get(9)?,
    })
}

/// `"web"` from `…/Web`: lowercase, anything but letters and digits becomes `-`.
fn folder_part(workdir: &Path) -> String {
    let name = workdir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "session".into() } else { s }
}

fn path_s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl Store {
    pub fn create_chat(&self, title: &str, repo_id: i64) -> Result<ChatInfo> {
        let thread_id = self.new_thread(Some(title))?;
        self.conn.execute(
            "INSERT INTO chats(thread_id, title, repo_id, created_at) VALUES(?1, ?2, ?3, ?4)",
            (thread_id, title, repo_id, now_ms()),
        )?;
        self.chat(self.conn.last_insert_rowid())
    }

    pub fn chat(&self, id: i64) -> Result<ChatInfo> {
        self.conn
            .query_row(
                &format!("SELECT {CHAT_COLS} FROM chats WHERE id = ?1"),
                [id],
                row_chat,
            )
            .map_err(not_found)
    }

    pub fn chat_by_thread(&self, thread_id: i64) -> Result<Option<ChatInfo>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {CHAT_COLS} FROM chats WHERE thread_id = ?1"),
                [thread_id],
                row_chat,
            )
            .optional()?)
    }

    pub fn list_chats(&self, include_closed: bool) -> Result<Vec<ChatInfo>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {CHAT_COLS} FROM chats WHERE ?1 OR closed = 0 ORDER BY id"
        ))?;
        let rows = st
            .query_map([include_closed], row_chat)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Add a session to a chat. Its label is its kind, or, when that is taken,
    /// `kind-folder`, then `kind-folder-2`, `-3`, …
    pub fn add_member(
        &self,
        chat_id: i64,
        kind: AgentKind,
        session_id: &str,
        repo_id: i64,
        workdir: &Path,
    ) -> Result<ChatMember> {
        let taken: Vec<String> = self
            .members(chat_id)?
            .into_iter()
            .map(|m| m.label)
            .collect();
        let free = |l: &str| !taken.iter().any(|t| t == l);
        let mut label = kind.as_str().to_string();
        if !free(&label) {
            let base = format!("{}-{}", kind.as_str(), folder_part(workdir));
            label = base.clone();
            let mut n = 2;
            while !free(&label) {
                label = format!("{base}-{n}");
                n += 1;
            }
        }
        self.conn.execute(
            "INSERT INTO chat_members(chat_id, label, kind, session_id, repo_id, workdir)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                chat_id,
                label,
                kind.as_str(),
                session_id,
                repo_id,
                path_s(workdir)
            ],
        )?;
        self.member(self.conn.last_insert_rowid())
    }

    pub fn member(&self, id: i64) -> Result<ChatMember> {
        self.conn
            .query_row(
                &format!("SELECT {MEMBER_COLS} FROM chat_members WHERE id = ?1"),
                [id],
                row_member,
            )
            .map_err(not_found)
    }

    pub fn members(&self, chat_id: i64) -> Result<Vec<ChatMember>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {MEMBER_COLS} FROM chat_members WHERE chat_id = ?1 ORDER BY id"
        ))?;
        let rows = st
            .query_map([chat_id], row_member)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The memberships of a session in chats that are still open.
    pub fn member_for_session(&self, session_id: &str) -> Result<Vec<ChatMember>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM chat_members m JOIN chats c ON c.id = m.chat_id
             WHERE m.session_id = ?1 AND c.closed = 0 ORDER BY m.id",
            MEMBER_COLS
                .split(", ")
                .map(|c| format!("m.{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))?;
        let rows = st
            .query_map([session_id], row_member)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Record a post in a chat. `from` is an agent id, `you` or `system`.
    pub fn insert_post(&self, chat_id: i64, from: &str, body: &str) -> Result<Message> {
        self.insert_post_refs(chat_id, from, body, &json!({}))
    }

    /// A member's post: its label is kept in `refs.label`.
    pub fn insert_member_post(
        &self,
        chat_id: i64,
        from: &str,
        label: &str,
        body: &str,
    ) -> Result<Message> {
        self.insert_post_refs(chat_id, from, body, &json!({ "label": label }))
    }

    fn insert_post_refs(
        &self,
        chat_id: i64,
        from: &str,
        body: &str,
        refs: &serde_json::Value,
    ) -> Result<Message> {
        if body.len() > BODY_CAP {
            return Err(StoreError::BodyTooLarge);
        }
        let chat = self.chat(chat_id)?;
        self.conn.execute(
            "INSERT INTO messages(thread_id, from_agent, to_agent, to_kind, to_repo_id, msg_type,
                                  subject, body, refs, task_id, hop, state, pushed, created_at)
             VALUES(?1, ?2, NULL, 'other', ?3, 'chat', NULL, ?4, ?5, NULL, 0, 'read', 1, ?6)",
            params![
                chat.thread_id,
                from,
                chat.repo_id,
                body,
                refs.to_string(),
                now_ms()
            ],
        )?;
        self.message(self.conn.last_insert_rowid())
    }

    /// The chat's posts with `id > after_id`, oldest first.
    pub fn posts_after(&self, chat_id: i64, after_id: i64, limit: u32) -> Result<Vec<Message>> {
        let chat = self.chat(chat_id)?;
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM messages WHERE thread_id = ?1 AND msg_type = 'chat' AND id > ?2
             ORDER BY id LIMIT ?3"
        ))?;
        let rows = st
            .query_map((chat.thread_id, after_id, i64::from(limit)), row_message)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn insert_delivery(
        &self,
        chat_id: i64,
        post_id: i64,
        member_id: i64,
        by_ai: bool,
        status: DeliveryStatus,
    ) -> Result<Delivery> {
        self.conn.execute(
            "INSERT INTO chat_deliveries(chat_id, post_id, member_id, by_ai, status, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                chat_id,
                post_id,
                member_id,
                by_ai,
                status.as_str(),
                now_ms()
            ],
        )?;
        self.delivery(self.conn.last_insert_rowid())
    }

    pub fn delivery(&self, id: i64) -> Result<Delivery> {
        self.conn
            .query_row(
                &format!("SELECT {DELIVERY_COLS} FROM chat_deliveries WHERE id = ?1"),
                [id],
                row_delivery,
            )
            .map_err(not_found)
    }

    pub fn deliveries_with_status(&self, statuses: &[DeliveryStatus]) -> Result<Vec<Delivery>> {
        let list = statuses
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let mut st = self.conn.prepare(&format!(
            "SELECT {DELIVERY_COLS} FROM chat_deliveries WHERE status IN ({list}) ORDER BY id"
        ))?;
        let rows = st
            .query_map([], row_delivery)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_delivery(
        &self,
        id: i64,
        status: DeliveryStatus,
        agent_id: Option<&str>,
        launch_id: Option<i64>,
        reason: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_deliveries SET status = ?2, agent_id = ?3, launch_id = ?4, reason = ?5
             WHERE id = ?1",
            params![id, status.as_str(), agent_id, launch_id, reason],
        )?;
        Ok(())
    }

    pub fn mark_delivery_pushed(&self, ids: &[i64]) -> Result<()> {
        let mut st = self
            .conn
            .prepare("UPDATE chat_deliveries SET pushed = 1 WHERE id = ?1")?;
        for id in ids {
            st.execute([id])?;
        }
        Ok(())
    }

    /// Deliveries handed to `agent_id`'s window that no hook has shown yet.
    pub fn assigned_unpushed(&self, agent_id: &str) -> Result<Vec<Delivery>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {DELIVERY_COLS} FROM chat_deliveries
             WHERE status = 'assigned' AND pushed = 0 AND agent_id = ?1 ORDER BY id"
        ))?;
        let rows = st
            .query_map([agent_id], row_delivery)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// A launch for these deliveries will not run: they wait to be routed again.
    pub fn requeue_launch_deliveries(&self, launch_id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE chat_deliveries SET status = 'pending', launch_id = NULL
             WHERE launch_id = ?1 AND status = 'launched'",
            [launch_id],
        )?)
    }

    /// The member answered: the deliveries it was given are done (a
    /// background turn's, and those a hook showed). Posts that came while it
    /// worked stay for its next turn.
    pub fn answer_deliveries(&self, chat_id: i64, member_id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE chat_deliveries SET status = 'answered'
             WHERE chat_id = ?1 AND member_id = ?2
               AND (status = 'launched' OR (status = 'assigned' AND pushed = 1))",
            (chat_id, member_id),
        )?)
    }

    /// Count one more AI-to-AI delivery; returns the new count.
    pub fn bump_ai_deliveries(&self, chat_id: i64) -> Result<u32> {
        self.conn.execute(
            "UPDATE chats SET ai_deliveries = ai_deliveries + 1 WHERE id = ?1",
            [chat_id],
        )?;
        Ok(self.chat(chat_id)?.ai_deliveries)
    }

    /// The user acted: the cap starts over.
    pub fn reset_ai_deliveries(&self, chat_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET ai_deliveries = 0, capped_noted = 0 WHERE id = ?1",
            [chat_id],
        )?;
        Ok(())
    }

    /// Whether this is the first time the cap was hit since the last reset.
    pub fn set_capped_noted(&self, chat_id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE chats SET capped_noted = 1 WHERE id = ?1 AND capped_noted = 0",
            [chat_id],
        )? == 1)
    }

    pub fn set_chat_worktree(
        &self,
        chat_id: i64,
        worktree: &Path,
        branch: &str,
        base_commit: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET worktree = ?2, branch = ?3, base_commit = ?4 WHERE id = ?1",
            (chat_id, path_s(worktree), branch, base_commit),
        )?;
        Ok(())
    }

    pub fn set_last_stat(&self, chat_id: i64, stat: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET last_stat = ?2 WHERE id = ?1",
            (chat_id, stat),
        )?;
        Ok(())
    }

    pub fn set_may_edit(&self, chat_id: i64, may_edit: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET may_edit = ?2 WHERE id = ?1",
            (chat_id, may_edit),
        )?;
        Ok(())
    }

    /// Close a chat; its worktree (if any) is kept until `keep_until`.
    pub fn close_chat(&self, chat_id: i64, keep_until: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET closed = 1, keep_until = ?2 WHERE id = ?1",
            (chat_id, keep_until),
        )?;
        self.conn.execute(
            "UPDATE chat_deliveries SET status = 'dropped'
             WHERE chat_id = ?1 AND status IN ('pending','assigned')",
            [chat_id],
        )?;
        Ok(())
    }

    /// Closed chats whose worktree is past its keep time.
    pub fn expired_chat_worktrees(&self, now: i64) -> Result<Vec<ChatInfo>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {CHAT_COLS} FROM chats
             WHERE closed = 1 AND worktree IS NOT NULL AND keep_until IS NOT NULL
               AND keep_until <= ?1"
        ))?;
        let rows = st
            .query_map([now], row_chat)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn clear_chat_worktree(&self, chat_id: i64) -> Result<()> {
        self.conn
            .execute("UPDATE chats SET worktree = NULL WHERE id = ?1", [chat_id])?;
        Ok(())
    }

    /// Whether the chat already has this post from `from`.
    pub fn has_post(&self, chat_id: i64, from: &str, body: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages m JOIN chats c ON m.thread_id = c.thread_id
                           WHERE c.id = ?1 AND m.msg_type = 'chat'
                             AND m.from_agent = ?2 AND m.body = ?3)",
            params![chat_id, from, body],
            |r| r.get(0),
        )?)
    }

    pub fn set_member_gone(&self, member_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_members SET gone = 1 WHERE id = ?1",
            [member_id],
        )?;
        Ok(())
    }

    pub fn set_member_told(&self, member_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_members SET told = 1 WHERE id = ?1",
            [member_id],
        )?;
        Ok(())
    }

    pub fn release_member(&self, member_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_members SET released = 1 WHERE id = ?1",
            [member_id],
        )?;
        Ok(())
    }

    /// Point a member at another session (its old one is gone).
    pub fn replace_member_session(
        &self,
        member_id: i64,
        session_id: &str,
        workdir: &Path,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_members SET session_id = ?2, workdir = ?3, gone = 0, told = 0, released = 0
             WHERE id = ?1",
            (member_id, session_id, path_s(workdir)),
        )?;
        Ok(())
    }
}
