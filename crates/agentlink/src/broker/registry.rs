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
    /// Started headless by the broker for one job: not a target for kind addresses.
    pub launched: bool,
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
        launched: bool,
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
                launched,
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

    /// The most recently active live (interactive, not launched) agent of
    /// `kind` in `repo_id`.
    pub fn live(&self, kind: AgentKind, repo_id: i64, except: &str) -> Option<String> {
        self.live
            .iter()
            .filter(|(id, l)| {
                l.kind == kind && l.repo_id == repo_id && !l.launched && id.as_str() != except
            })
            .max_by_key(|(_, l)| l.last_active)
            .map(|(id, _)| id.clone())
    }

    /// The agent of `kind` (any kind if `None`) whose host is the nearest of
    /// `ancestors`. If several such agents share that host, nobody: guessing
    /// would hand one session's mail to another.
    pub fn by_ancestors(&self, ancestors: &[u32], kind: Option<AgentKind>) -> Option<String> {
        for pid in ancestors {
            let mut hits = self
                .live
                .iter()
                .filter(|(_, l)| l.parent_pid == *pid && kind.is_none_or(|k| l.kind == k));
            match (hits.next(), hits.next()) {
                (Some((id, _)), None) => return Some(id.clone()),
                (Some(_), Some(_)) => return None,
                _ => {}
            }
        }
        None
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
