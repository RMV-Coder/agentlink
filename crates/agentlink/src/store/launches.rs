//! Launches: each headless start or resume of an agent (spec §7.3), and the
//! 30-day retention prune (spec §5).

use std::path::{Path, PathBuf};

use rusqlite::{Row, params};

use super::{Result, Store, StoreError, not_found};
use crate::model::{AgentKind, LaunchInfo, LaunchMode, LaunchStatus, now_ms};

#[derive(Debug, Clone)]
pub struct NewLaunch {
    pub task_id: Option<i64>,
    pub thread_id: i64,
    pub kind: AgentKind,
    pub repo_id: i64,
    pub mode: LaunchMode,
    pub hop: u32,
    pub prompt: String,
    pub resume_of: Option<i64>,
    /// Set for resumes, which reuse the earlier launch's directory.
    pub workdir: Option<PathBuf>,
    /// Set for resumes: the earlier launch's worktree and branch.
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    /// Set for resumes, which continue the earlier session.
    pub session_id: Option<String>,
    pub requester: String,
    /// For a group-chat turn (M3): the chat and the member it is for.
    pub chat_id: Option<i64>,
    pub member_id: Option<i64>,
}

const COLS: &str = "id, task_id, thread_id, kind, repo_id, mode, hop, status, reason, workdir,
                    worktree, branch, session_id, agent_id, resume_of, prompt, pid, log_path,
                    created_at, started_at, ended_at, keep_until, requester, chat_id, member_id";

fn path(v: Option<String>) -> Option<PathBuf> {
    v.map(PathBuf::from)
}

fn row_launch(r: &Row<'_>) -> rusqlite::Result<LaunchInfo> {
    Ok(LaunchInfo {
        id: r.get(0)?,
        task_id: r.get(1)?,
        thread_id: r.get(2)?,
        kind: AgentKind::parse(&r.get::<_, String>(3)?).unwrap_or(AgentKind::Other),
        repo_id: r.get(4)?,
        mode: LaunchMode::parse(&r.get::<_, String>(5)?).unwrap_or(LaunchMode::Read),
        hop: u32::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
        status: LaunchStatus::parse(&r.get::<_, String>(7)?).unwrap_or(LaunchStatus::Failed),
        reason: r.get(8)?,
        workdir: path(r.get(9)?),
        worktree: path(r.get(10)?),
        branch: r.get(11)?,
        session_id: r.get(12)?,
        agent_id: r.get(13)?,
        resume_of: r.get(14)?,
        prompt: r.get(15)?,
        pid: r
            .get::<_, Option<i64>>(16)?
            .and_then(|p| u32::try_from(p).ok()),
        log_path: path(r.get(17)?),
        created_at: r.get(18)?,
        started_at: r.get(19)?,
        ended_at: r.get(20)?,
        keep_until: r.get(21)?,
        requester: r.get(22)?,
        chat_id: r.get(23)?,
        member_id: r.get(24)?,
    })
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl Store {
    pub fn insert_launch(&self, l: NewLaunch) -> Result<LaunchInfo> {
        self.conn.execute(
            "INSERT INTO launches(task_id, thread_id, kind, repo_id, mode, hop, status, workdir,
                                  session_id, resume_of, prompt, created_at, requester,
                                  worktree, branch, chat_id, member_id)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                l.task_id,
                l.thread_id,
                l.kind.as_str(),
                l.repo_id,
                l.mode.as_str(),
                i64::from(l.hop),
                l.workdir.as_deref().map(s),
                l.session_id,
                l.resume_of,
                l.prompt,
                now_ms(),
                l.requester,
                l.worktree.as_deref().map(s),
                l.branch,
                l.chat_id,
                l.member_id
            ],
        )?;
        self.launch(self.conn.last_insert_rowid())
    }

    /// Session IDs of sessions agentlink itself started (not chat turns, which
    /// resume the user's own sessions).
    pub fn launched_session_ids(&self) -> Result<std::collections::HashSet<String>> {
        let mut st = self.conn.prepare(
            "SELECT DISTINCT session_id FROM launches
             WHERE chat_id IS NULL AND session_id IS NOT NULL",
        )?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn launch(&self, id: i64) -> Result<LaunchInfo> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM launches WHERE id = ?1"),
                [id],
                row_launch,
            )
            .map_err(not_found)
    }

    fn launches_where<P: rusqlite::Params>(&self, clause: &str, p: P) -> Result<Vec<LaunchInfo>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {COLS} FROM launches WHERE {clause}"))?;
        Ok(st
            .query_map(p, row_launch)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn launches_with_status(&self, status: LaunchStatus) -> Result<Vec<LaunchInfo>> {
        self.launches_where("status = ?1 ORDER BY id", [status.as_str()])
    }

    pub fn launches_for_task(&self, task_id: i64) -> Result<Vec<LaunchInfo>> {
        self.launches_where("task_id = ?1 ORDER BY id", [task_id])
    }

    /// Launches started at or after `ms` (the rolling launch budget).
    pub fn starts_since(&self, ms: i64) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM launches WHERE started_at IS NOT NULL AND started_at >= ?1",
            [ms],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    fn update_launch<P: rusqlite::Params>(&self, sql: &str, p: P) -> Result<()> {
        if self.conn.execute(sql, p)? == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Take a slot: the launch counts as running (and against the budget)
    /// while its workspace is prepared and the process starts.
    pub fn mark_launch_started(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE launches SET status = 'running', reason = NULL, started_at = ?2
             WHERE id = ?1 AND status = 'queued'",
            params![id, now_ms()],
        )? == 1)
    }

    /// Launches still queued or running.
    pub fn active_launches(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM launches WHERE status IN ('queued', 'running')",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Forget a worktree that `gc` removed.
    pub fn clear_worktree(&self, worktree: &Path) -> Result<()> {
        self.conn.execute(
            "UPDATE launches SET worktree = NULL WHERE worktree = ?1",
            [s(worktree)],
        )?;
        Ok(())
    }

    /// Finished launches whose worktree or session is still kept at `now`.
    pub fn kept_launches(&self, now: i64) -> Result<Vec<LaunchInfo>> {
        self.launches_where(
            "status NOT IN ('queued', 'running') AND keep_until > ?1
             AND (worktree IS NOT NULL OR session_id IS NOT NULL) ORDER BY id",
            [now],
        )
    }

    /// Record why a queued launch waits (an ended launch stays ended).
    pub fn set_launch_queued(&self, id: i64, reason: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE launches SET reason = ?2 WHERE id = ?1 AND status = 'queued'",
            params![id, reason],
        )?;
        Ok(())
    }

    /// Record where a launch works as soon as it is prepared, so a launch
    /// that then fails to start still has its worktree found by gc.
    pub fn set_launch_workspace(
        &self,
        id: i64,
        workdir: &Path,
        worktree: Option<&Path>,
        branch: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE launches SET workdir = ?2, worktree = ?3, branch = ?4 WHERE id = ?1",
            params![id, s(workdir), worktree.map(s), branch],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_launch_running(
        &self,
        id: i64,
        workdir: &Path,
        worktree: Option<&Path>,
        branch: Option<&str>,
        pid: u32,
        log_path: &Path,
        session_id: Option<&str>,
    ) -> Result<()> {
        self.update_launch(
            "UPDATE launches SET status = 'running', reason = NULL, workdir = ?2, worktree = ?3,
                    branch = ?4, pid = ?5, log_path = ?6,
                    session_id = COALESCE(?7, session_id), started_at = ?8
             WHERE id = ?1",
            params![
                id,
                s(workdir),
                worktree.map(s),
                branch,
                i64::from(pid),
                s(log_path),
                session_id,
                now_ms()
            ],
        )
    }

    pub fn set_launch_ended(
        &self,
        id: i64,
        status: LaunchStatus,
        reason: Option<&str>,
        session_id: Option<&str>,
        keep_until: Option<i64>,
    ) -> Result<()> {
        self.update_launch(
            "UPDATE launches SET status = ?2, reason = ?3, session_id = COALESCE(?4, session_id),
                    keep_until = ?5, ended_at = ?6
             WHERE id = ?1",
            params![
                id,
                status.as_str(),
                reason,
                session_id,
                keep_until,
                now_ms()
            ],
        )
    }

    pub fn set_launch_agent(&self, id: i64, agent_id: &str) -> Result<()> {
        self.update_launch(
            "UPDATE launches SET agent_id = ?2 WHERE id = ?1",
            params![id, agent_id],
        )
    }

    /// The newest launch on `thread_id` that can still be resumed at `now`.
    pub fn resumable_launch(&self, thread_id: i64, now: i64) -> Result<Option<LaunchInfo>> {
        Ok(self
            .launches_where(
                "thread_id = ?1 AND session_id IS NOT NULL AND keep_until > ?2
                 AND chat_id IS NULL AND status NOT IN ('queued', 'running')
                 AND (task_id IS NULL OR task_id NOT IN
                      (SELECT id FROM tasks WHERE status = 'cancelled'))
                 ORDER BY id DESC LIMIT 1",
                params![thread_id, now],
            )?
            .pop())
    }

    /// Worktrees past their keep time (or whose task was cancelled) that no
    /// queued or running launch is using. A chat's worktree belongs to the
    /// chat (`expired_chat_worktrees`), never to one of its launches.
    pub fn expired_worktrees(&self, now: i64) -> Result<Vec<LaunchInfo>> {
        self.launches_where(
            "worktree IS NOT NULL AND chat_id IS NULL AND status NOT IN ('queued', 'running')
             AND (keep_until IS NULL OR keep_until < ?1
                  OR task_id IN (SELECT id FROM tasks WHERE status = 'cancelled'))
             AND worktree NOT IN (SELECT worktree FROM launches
                                  WHERE worktree IS NOT NULL AND status IN ('queued', 'running'))
             ORDER BY id",
            [now],
        )
    }

    /// After a broker restart, nothing is supervising launches marked running.
    /// Their worktrees are kept until `keep_until`, like any finished launch's.
    pub fn fail_running_on_open(&self, keep_until: Option<i64>) -> Result<Vec<LaunchInfo>> {
        let running = self.launches_with_status(LaunchStatus::Running)?;
        for l in &running {
            self.set_launch_ended(
                l.id,
                LaunchStatus::Failed,
                Some("broker restarted"),
                None,
                keep_until,
            )?;
        }
        running
            .iter()
            .map(|l| self.launch(l.id))
            .collect::<Result<Vec<_>>>()
    }

    /// Delete threads idle for `retention_days` whose tasks are all finished,
    /// with their messages, tasks and launches. Returns the threads deleted.
    pub fn prune(&self, now: i64, retention_days: u64) -> Result<usize> {
        let day: i64 = 24 * 60 * 60 * 1000;
        let cutoff = now - i64::try_from(retention_days).unwrap_or(i64::MAX / day) * day;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS doomed(id INTEGER PRIMARY KEY); DELETE FROM doomed;",
        )?;
        tx.execute(
            "INSERT INTO doomed(id)
             SELECT t.id FROM threads t
             WHERE COALESCE((SELECT MAX(created_at) FROM messages m WHERE m.thread_id = t.id),
                            t.created_at) < ?1
               AND NOT EXISTS (SELECT 1 FROM tasks k WHERE k.thread_id = t.id
                               AND k.status NOT IN ('done', 'failed', 'cancelled'))
               AND NOT EXISTS (SELECT 1 FROM launches l WHERE l.thread_id = t.id
                               AND (l.status IN ('queued', 'running')
                                    OR l.worktree IS NOT NULL))
               AND NOT EXISTS (SELECT 1 FROM chats c WHERE c.thread_id = t.id)",
            [cutoff],
        )?;
        tx.execute(
            "DELETE FROM launches WHERE thread_id IN (SELECT id FROM doomed)",
            [],
        )?;
        tx.execute(
            "DELETE FROM messages WHERE thread_id IN (SELECT id FROM doomed)",
            [],
        )?;
        tx.execute(
            "DELETE FROM tasks WHERE thread_id IN (SELECT id FROM doomed)",
            [],
        )?;
        let n = tx.execute(
            "DELETE FROM threads WHERE id IN (SELECT id FROM doomed)",
            [],
        )?;
        tx.commit()?;
        Ok(n)
    }
}
