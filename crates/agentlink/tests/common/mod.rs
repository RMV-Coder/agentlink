#![allow(dead_code)]
use std::path::{Path, PathBuf};

use agentlink::broker::{BrokerHandle, BrokerOpts, spawn_in_thread};
use agentlink::client::{Client, error_code};
use agentlink::model::{AgentKind, Origin};
use agentlink::paths::Home;
use agentlink::wire::{ErrorCode, Request};
use serde_json::Value;

pub struct Env {
    pub home: Home,
    pub repo: PathBuf,
    pub broker: Option<BrokerHandle>,
    _home_dir: tempfile::TempDir,
    _repo_dir: tempfile::TempDir,
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(b) = self.broker.take() {
            b.shutdown();
        }
    }
}

/// A broker on a background thread, a tempdir home and a tempdir "repo" named `app`.
/// It never launches agents (no tool counts as installed).
pub fn env() -> Env {
    env_with(BrokerOpts {
        programs_on_path: Some(Vec::new()),
        ..BrokerOpts::default()
    })
}

pub fn env_with(opts: BrokerOpts) -> Env {
    env_with_config(opts, None)
}

/// Like `env_with`, with `agentlink.toml` written before the broker starts.
pub fn env_with_config(opts: BrokerOpts, config: Option<&str>) -> Env {
    let home_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().join("app");
    std::fs::create_dir_all(&repo).unwrap();
    let home = Home::at(home_dir.path().to_path_buf());
    if let Some(text) = config {
        std::fs::write(agentlink::config::config_path(&home), text).unwrap();
    }
    let broker = spawn_in_thread(home.clone(), opts).unwrap();
    Env {
        home,
        repo,
        broker: Some(broker),
        _home_dir: home_dir,
        _repo_dir: repo_dir,
    }
}

pub fn register(env: &Env, kind: AgentKind, pid: u32) -> (Client, String) {
    register_in(env, &env.repo, kind, pid)
}

pub fn register_in(env: &Env, repo: &Path, kind: AgentKind, pid: u32) -> (Client, String) {
    let mut c = Client::connect(&env.home).unwrap();
    let v = c
        .call(&Request::Register {
            kind,
            repo_path: repo.to_path_buf(),
            parent_pid: pid,
            origin: Origin::Live,
            launch_id: None,
            previous_id: None,
        })
        .unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    (c, id)
}

pub fn send(c: &mut Client, to: &str, body: &str) -> Value {
    c.call(&Request::Send {
        to: to.into(),
        body: body.into(),
        subject: Some("subj".into()),
        thread_id: None,
        wake: false,
    })
    .unwrap()
}

pub fn inbox(c: &mut Client) -> Vec<Value> {
    c.call(&Request::Inbox {
        unread_only: true,
        limit: 50,
    })
    .unwrap()
    .as_array()
    .unwrap()
    .clone()
}

pub fn code_of(r: anyhow::Result<Value>) -> ErrorCode {
    error_code(&r.expect_err("expected a broker error")).expect("expected a broker error code")
}
