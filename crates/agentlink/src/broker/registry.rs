//! Live agents, each bound to the broker connection that registered it.

use std::collections::HashMap;
use std::time::Instant;

use crate::model::AgentKind;

#[derive(Debug, Clone)]
pub struct Live {
    pub conn_id: u64,
    pub parent_pid: u32,
    pub kind: AgentKind,
    pub repo_id: i64,
    pub last_active: Instant,
    /// Consecutive Stop-hook pushes since the last prompt (hooks).
    pub stop_pushes: u32,
}

#[derive(Debug, Default)]
pub struct Registry {
    live: HashMap<String, Live>,
}

impl Registry {
    pub fn bind(
        &mut self,
        agent_id: &str,
        conn_id: u64,
        kind: AgentKind,
        repo_id: i64,
        parent_pid: u32,
    ) {
        self.live.insert(
            agent_id.to_string(),
            Live {
                conn_id,
                parent_pid,
                kind,
                repo_id,
                last_active: Instant::now(),
                stop_pushes: 0,
            },
        );
    }

    /// Drop the agent bound to `conn_id`, returning its id.
    pub fn unbind_conn(&mut self, conn_id: u64) -> Option<String> {
        let id = self
            .live
            .iter()
            .find(|(_, l)| l.conn_id == conn_id)
            .map(|(id, _)| id.clone())?;
        self.live.remove(&id);
        Some(id)
    }

    pub fn touch(&mut self, agent_id: &str) {
        if let Some(l) = self.live.get_mut(agent_id) {
            l.last_active = Instant::now();
        }
    }

    /// The most recently active live agent of `kind` in `repo_id`.
    pub fn live(&self, kind: AgentKind, repo_id: i64) -> Option<String> {
        self.live
            .iter()
            .filter(|(_, l)| l.kind == kind && l.repo_id == repo_id)
            .max_by_key(|(_, l)| l.last_active)
            .map(|(id, _)| id.clone())
    }

    /// The agent whose host is the nearest of `ancestors`.
    pub fn by_ancestors(&self, ancestors: &[u32]) -> Option<String> {
        ancestors.iter().find_map(|pid| {
            self.live
                .iter()
                .find(|(_, l)| l.parent_pid == *pid)
                .map(|(id, _)| id.clone())
        })
    }

    /// The only live agent of `kind` in `repo_id`, if exactly one.
    pub fn sole(&self, kind: AgentKind, repo_id: i64) -> Option<String> {
        let mut it = self
            .live
            .iter()
            .filter(|(_, l)| l.kind == kind && l.repo_id == repo_id);
        match (it.next(), it.next()) {
            (Some((id, _)), None) => Some(id.clone()),
            _ => None,
        }
    }

    pub fn get(&self, agent_id: &str) -> Option<&Live> {
        self.live.get(agent_id)
    }

    pub fn get_mut(&mut self, agent_id: &str) -> Option<&mut Live> {
        self.live.get_mut(agent_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Live)> {
        self.live.iter()
    }
}
