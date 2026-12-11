#![allow(dead_code)]

#[cfg(feature = "test-support")]
pub mod fake;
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

// ---- M3 group chat helpers ----

pub const CLAUDE_SID: &str = "c1a0de00-0000-4000-8000-000000000001";
pub const CODEX_SID: &str = "c0de0000-0000-4000-8000-000000000002";

/// Session files the way Claude Code / Codex write them (the parts agentlink reads).
pub fn write_session(
    roots: &agentlink::sessions::SessionRoots,
    kind: AgentKind,
    id: &str,
    cwd: &Path,
) {
    let cwd_s = cwd.to_string_lossy();
    let (path, lines) = match kind {
        AgentKind::Claude => (
            roots
                .claude
                .join("projects")
                .join("p")
                .join(format!("{id}.jsonl")),
            vec![serde_json::json!({"type":"user","cwd":cwd_s,"sessionId":id,
                "message":{"role":"user","content":"hello"}})],
        ),
        _ => (
            roots
                .codex
                .join("sessions/2026/12/09")
                .join(format!("rollout-2026-12-09T00-00-00-{id}.jsonl")),
            vec![
                serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd_s,
                    "originator":"Codex Desktop"}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"hello"}}),
            ],
        ),
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    std::fs::write(path, text.join("\n") + "\n").unwrap();
}

/// A broker whose session roots are a temp dir (returned, keep it alive).
pub fn chat_env_with(
    mut opts: BrokerOpts,
) -> (Env, agentlink::sessions::SessionRoots, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let roots = agentlink::sessions::SessionRoots {
        claude: dir.path().join("claude"),
        codex: dir.path().join("codex"),
    };
    opts.session_roots = roots.clone();
    (env_with(opts), roots, dir)
}

/// Starts nothing: a chat test without a fake agent must never run the real
/// `claude` or `codex`.
pub struct NoSpawner;

impl agentlink::launch::spawn::Spawner for NoSpawner {
    fn spawn(
        &self,
        _cmd: &agentlink::launch::command::LaunchCmd,
        _log: &Path,
    ) -> std::io::Result<Box<dyn agentlink::launch::spawn::Child>> {
        Err(std::io::Error::other("tests start no real agent"))
    }
}

pub fn chat_env() -> (Env, agentlink::sessions::SessionRoots, tempfile::TempDir) {
    chat_env_with(BrokerOpts {
        spawner: std::sync::Arc::new(NoSpawner),
        programs_on_path: Some(Vec::new()),
        ..BrokerOpts::default()
    })
}

/// A connection with the user role.
pub fn user(env: &Env) -> Client {
    let mut c = Client::connect(&env.home).unwrap();
    c.call(&Request::ChatOpen {
        ancestor_pids: vec![],
    })
    .unwrap();
    c
}

/// Tell the broker (as a hook would) which session the agent on `pid` is.
pub fn set_session(
    env: &Env,
    pid: u32,
    kind: AgentKind,
    sid: &str,
    event: agentlink::hooks::HookEvent,
) -> Value {
    Client::connect(&env.home)
        .unwrap()
        .call(&Request::HookPoll {
            ancestor_pids: vec![pid],
            cwd: env.repo.clone(),
            event,
            tool: Some(kind),
            mark_pushed: event == agentlink::hooks::HookEvent::Stop,
            session_id: Some(sid.into()),
            launch: None,
        })
        .unwrap()
}

/// A chat with a Claude session and a Codex session in the test repo.
pub fn two_member_chat(env: &Env, roots: &agentlink::sessions::SessionRoots) -> Value {
    write_session(roots, AgentKind::Claude, CLAUDE_SID, &env.repo);
    write_session(roots, AgentKind::Codex, CODEX_SID, &env.repo);
    user(env)
        .call(&Request::ChatCreate {
            title: "talk".into(),
            members: vec![
                agentlink::wire::MemberSpec {
                    kind: AgentKind::Claude,
                    session_id: CLAUDE_SID.into(),
                },
                agentlink::wire::MemberSpec {
                    kind: AgentKind::Codex,
                    session_id: CODEX_SID.into(),
                },
            ],
        })
        .unwrap()
}
