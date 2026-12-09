use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Result, Store, not_found};
use crate::model::{AgentKind, TaskInfo, TaskKind, TaskStatus, now_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRole {
    /// Tasks I requested.
    Mine,
    /// Tasks assigned to me.
    AssignedToMe,
}

#[derive(Debug, Clone)]
pub struct NewTask {
    pub thread_id: Option<i64>,
    pub kind: TaskKind,
    pub requester: String,
    /// The address as given (`"codex"`, `"codex@repo"`, an agent id).
    pub to: String,
    pub to_kind: AgentKind,
    pub to_repo_id: i64,
    pub title: String,
    pub instructions: String,
    pub write: bool,
    pub pr: Option<String>,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub focus: Option<String>,
    pub hop: u32,
}

const COLS: &str =
    "id, thread_id, kind, requester, assignee, to_target, title, instructions, write,
                    pr, branch, base_branch, focus, status, result, hop, created_at, updated_at, context";

fn row_task(r: &Row<'_>) -> rusqlite::Result<TaskInfo> {
    let result: Option<String> = r.get(14)?;
    Ok(TaskInfo {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        kind: TaskKind::parse(&r.get::<_, String>(2)?).unwrap_or(TaskKind::Task),
        requester: r.get(3)?,
        assignee: r.get(4)?,
        to: r.get(5)?,
        title: r.get(6)?,
        instructions: r.get(7)?,
        write: r.get::<_, i64>(8)? != 0,
        pr: r.get(9)?,
        branch: r.get(10)?,
        base_branch: r.get(11)?,
        focus: r.get(12)?,
        status: TaskStatus::parse(&r.get::<_, String>(13)?).unwrap_or(TaskStatus::Open),
        result: result.and_then(|s| serde_json::from_str(&s).ok()),
        hop: u32::try_from(r.get::<_, i64>(15)?).unwrap_or(0),
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        context: r.get(18)?,
    })
}

impl Store {
    pub fn insert_task(&self, t: NewTask) -> Result<TaskInfo> {
        let thread_id = match t.thread_id {
            Some(id) => id,
            None => self.new_thread(Some(&t.title))?,
        };
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO tasks(thread_id, kind, requester, assignee, to_target, to_kind, to_repo_id,
                               title, instructions, write, pr, branch, base_branch, focus, status,
                               result, hop, created_at, updated_at)
             VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'open', NULL, ?14, ?15, ?15)",
            params![
                thread_id,
                t.kind.as_str(),
                t.requester,
                t.to,
                t.to_kind.as_str(),
                t.to_repo_id,
                t.title,
                t.instructions,
                i64::from(t.write),
                t.pr,
                t.branch,
                t.base_branch,
                t.focus,
                i64::from(t.hop),
                now
            ],
        )?;
        self.task(self.conn.last_insert_rowid())
    }

    pub fn set_task_context(&self, id: i64, context: &str) -> Result<()> {
        let n = self
            .conn
            .execute("UPDATE tasks SET context = ?2 WHERE id = ?1", (id, context))?;
        if n == 0 {
            return Err(super::StoreError::NotFound);
        }
        Ok(())
    }

    pub fn task(&self, id: i64) -> Result<TaskInfo> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM tasks WHERE id = ?1"),
                [id],
                row_task,
            )
            .map_err(not_found)
    }

    pub fn list_tasks(
        &self,
        agent_id: &str,
        role: TaskRole,
        status: Option<TaskStatus>,
    ) -> Result<Vec<TaskInfo>> {
        let col = match role {
            TaskRole::Mine => "requester",
            TaskRole::AssignedToMe => "assignee",
        };
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM tasks WHERE {col} = ?1 AND (?2 IS NULL OR status = ?2) ORDER BY id"
        ))?;
        let rows = st
            .query_map((agent_id, status.map(TaskStatus::as_str)), row_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Tasks not yet finished, for `agentlink ps`.
    pub fn open_tasks(&self) -> Result<Vec<TaskInfo>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM tasks WHERE status IN ('open','claimed','in_progress') ORDER BY id"
        ))?;
        let rows = st
            .query_map([], row_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Set the status; set the assignee too when `assignee` is `Some`.
    pub fn set_task_status(
        &self,
        id: i64,
        status: TaskStatus,
        assignee: Option<&str>,
    ) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE tasks SET status = ?2, assignee = COALESCE(?3, assignee), updated_at = ?4 WHERE id = ?1",
            (id, status.as_str(), assignee, now_ms()),
        )?;
        if n == 0 {
            Err(super::StoreError::NotFound)
        } else {
            Ok(())
        }
    }

    pub fn set_task_result(&self, id: i64, status: TaskStatus, result: Value) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE tasks SET status = ?2, result = ?3, updated_at = ?4 WHERE id = ?1",
            (id, status.as_str(), result.to_string(), now_ms()),
        )?;
        if n == 0 {
            Err(super::StoreError::NotFound)
        } else {
            Ok(())
        }
    }
}
