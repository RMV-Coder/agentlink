use rusqlite::Row;

use super::{Result, Store, not_found};
use crate::model::{AgentInfo, AgentKind, Origin, now_ms};

const SELECT: &str = "SELECT a.id, a.kind, r.name, a.origin, a.online, a.session_id
                      FROM agents a JOIN repos r ON r.id = a.repo_id";

fn row_agent(r: &Row<'_>) -> rusqlite::Result<AgentInfo> {
    Ok(AgentInfo {
        id: r.get(0)?,
        kind: AgentKind::parse(&r.get::<_, String>(1)?).unwrap_or(AgentKind::Other),
        repo: r.get(2)?,
        origin: Origin::parse(&r.get::<_, String>(3)?).unwrap_or(Origin::Live),
        online: r.get::<_, i64>(4)? != 0,
        session_id: r.get(5)?,
    })
}

impl Store {
    /// Create a new (online) agent: `kind@repo#seq`, seq counting per kind+repo.
    pub fn create_agent(
        &self,
        kind: AgentKind,
        repo_id: i64,
        origin: Origin,
        parent_pid: u32,
    ) -> Result<AgentInfo> {
        let repo = self.repo(repo_id)?;
        let seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM agents WHERE kind = ?1 AND repo_id = ?2",
            (kind.as_str(), repo_id),
            |r| r.get(0),
        )?;
        let id = format!("{}@{}#{}", kind, repo.name, seq);
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO agents(id, kind, repo_id, seq, origin, parent_pid, online, registered_at, last_seen)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
            (&id, kind.as_str(), repo_id, seq, origin.as_str(), i64::from(parent_pid), now),
        )?;
        Ok(AgentInfo {
            id,
            kind,
            repo: repo.name,
            origin,
            online: true,
            session_id: None,
        })
    }

    /// Record the tool's session ID for an agent.
    pub fn set_agent_session(&self, id: &str, session_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE agents SET session_id = ?2 WHERE id = ?1",
            (id, session_id),
        )?;
        Ok(())
    }

    pub fn agent(&self, id: &str) -> Result<AgentInfo> {
        self.conn
            .query_row(&format!("{SELECT} WHERE a.id = ?1"), [id], row_agent)
            .map_err(not_found)
    }

    /// An agent's kind and repo id, for routing.
    pub fn agent_route(&self, id: &str) -> Result<(AgentKind, i64)> {
        self.conn
            .query_row(
                "SELECT kind, repo_id FROM agents WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        AgentKind::parse(&r.get::<_, String>(0)?).unwrap_or(AgentKind::Other),
                        r.get::<_, i64>(1)?,
                    ))
                },
            )
            .map_err(not_found)
    }

    /// Bring back agent `id` (after a reconnect) if it exists with this kind
    /// and repo: it goes online again under the new host pid.
    pub fn reuse_agent(
        &self,
        id: &str,
        kind: AgentKind,
        repo_id: i64,
        parent_pid: u32,
    ) -> Result<Option<AgentInfo>> {
        let n = self.conn.execute(
            "UPDATE agents SET online = 1, parent_pid = ?4, last_seen = ?5
             WHERE id = ?1 AND kind = ?2 AND repo_id = ?3",
            (id, kind.as_str(), repo_id, i64::from(parent_pid), now_ms()),
        )?;
        if n == 0 {
            return Ok(None);
        }
        self.agent(id).map(Some)
    }

    pub fn set_online(&self, id: &str, online: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE agents SET online = ?2, last_seen = ?3 WHERE id = ?1",
            (id, i64::from(online), now_ms()),
        )?;
        Ok(())
    }

    /// Mark every agent offline (broker start: nothing is connected yet).
    pub fn reset_online(&self) -> Result<()> {
        self.conn.execute("UPDATE agents SET online = 0", [])?;
        Ok(())
    }

    pub fn online_agents(&self) -> Result<Vec<AgentInfo>> {
        let mut st = self
            .conn
            .prepare(&format!("{SELECT} WHERE a.online = 1 ORDER BY a.id"))?;
        let rows = st
            .query_map([], row_agent)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}
