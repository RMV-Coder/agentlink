mod common;

use std::process::Command;

use agentlink::client::Client;
use agentlink::hooks::HookEvent;
use agentlink::model::AgentKind;
use agentlink::wire::Request;
use common::*;
use serde_json::Value;

const EXE: &str = env!("CARGO_BIN_EXE_agentlink");

fn cli(e: &Env, args: &[&str]) -> (bool, String) {
    let out = Command::new(EXE)
        .args(args)
        .env("AGENTLINK_HOME", &e.home.root)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn cli_json(e: &Env, args: &[&str]) -> Value {
    let (ok, out) = cli(e, args);
    assert!(ok, "agentlink {args:?} failed: {out}");
    serde_json::from_str(&out).unwrap_or_else(|_| panic!("not JSON: {out}"))
}

#[test]
fn log_shows_thread() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (_codex, _) = register(&e, AgentKind::Codex, 200);
    let sent = send(&mut claude, "codex", "the body text");
    let all = cli_json(&e, &["log", "--json"]);
    assert!(
        all.as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "the body text")
    );
    let tid = sent["thread_id"].as_i64().unwrap().to_string();
    let thread = cli_json(&e, &["log", "--thread", &tid, "--json"]);
    assert_eq!(thread.as_array().unwrap().len(), 1);
    let (ok, human) = cli(&e, &["log"]);
    assert!(ok);
    assert!(
        human.contains("claude@app#") && human.contains("codex@app#"),
        "{human}"
    );
}

#[test]
fn ps_lists_live_agents() {
    let e = env();
    let (_claude, cid) = register(&e, AgentKind::Claude, 100);
    let v = cli_json(&e, &["ps", "--json"]);
    assert!(
        v["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == cid.as_str())
    );
    assert!(v["open_tasks"].is_array());
}

#[test]
fn pause_then_hook_gets_nothing() {
    let e = env();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    assert!(cli(&e, &["pause"]).0);
    let mut c = Client::connect(&e.home).unwrap();
    let poll = |c: &mut Client| {
        c.call(&Request::HookPoll {
            ancestor_pids: vec![4242],
            cwd: e.repo.clone(),
            event: HookEvent::SessionStart,
            tool: None,
            mark_pushed: false,
            session_id: None,
            launch: None,
        })
        .unwrap()
    };
    assert_eq!(poll(&mut c)["paused"], true);
    assert!(cli(&e, &["resume"]).0);
    assert_eq!(poll(&mut c)["paused"], false);
}

#[test]
fn repos_add_and_rm() {
    let e = env();
    let extra = tempfile::tempdir().unwrap();
    let path = extra.path().join("web");
    std::fs::create_dir_all(&path).unwrap();
    let added = cli_json(&e, &["repos", "add", path.to_str().unwrap(), "--json"]);
    assert_eq!(added["name"], "web");
    let list = cli_json(&e, &["repos", "list", "--json"]);
    assert!(list.as_array().unwrap().iter().any(|r| r["name"] == "web"));
    assert!(cli(&e, &["repos", "rm", "web"]).0);
    let list = cli_json(&e, &["repos", "list", "--json"]);
    assert!(!list.as_array().unwrap().iter().any(|r| r["name"] == "web"));
    assert!(!cli(&e, &["repos", "rm", "web"]).0, "removing twice fails");
}

#[test]
fn repos_set_network() {
    let e = env();
    let extra = tempfile::tempdir().unwrap();
    let path = extra.path().join("api");
    std::fs::create_dir_all(&path).unwrap();
    cli_json(&e, &["repos", "add", path.to_str().unwrap(), "--json"]);
    let on = cli_json(&e, &["repos", "set", "api", "network=on", "--json"]);
    assert_eq!(on["network"], true);
    let off = cli_json(&e, &["repos", "set", "api", "network=off", "--json"]);
    assert_eq!(off["network"], false);
    assert!(!cli(&e, &["repos", "set", "nope", "network=on"]).0);
    assert!(!cli(&e, &["repos", "set", "api", "network=maybe"]).0);
}

#[test]
fn tail_once_prints_new_messages() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (_codex, _) = register(&e, AgentKind::Codex, 200);
    send(&mut claude, "codex", "first");
    send(&mut claude, "codex", "second");
    let v = cli_json(&e, &["tail", "--once", "--json"]);
    let bodies: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["first", "second"]);
}

#[test]
fn repos_add_dot_means_the_callers_directory() {
    let e = env();
    let extra = tempfile::tempdir().unwrap();
    let dir = extra.path().join("mobile");
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(EXE)
        .args(["repos", "add", ".", "--json"])
        .current_dir(&dir)
        .env("AGENTLINK_HOME", &e.home.root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["name"], "mobile", "{v}");
}

#[test]
fn ps_json_shows_queued_launch_with_reason() {
    use agentlink::model::{LaunchMode, LaunchStatus};
    use agentlink::store::{NewLaunch, Store};
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let s = Store::open(&e.home.db_path()).unwrap();
    let repo = s.ensure_repo(&e.repo).unwrap();
    let l = s
        .insert_launch(NewLaunch {
            task_id: None,
            thread_id: 0,
            kind: AgentKind::Codex,
            repo_id: repo.id,
            mode: LaunchMode::Read,
            hop: 1,
            prompt: "p".into(),
            resume_of: None,
            workdir: None,
            worktree: None,
            branch: None,
            session_id: None,
            requester: "claude@app#1".into(),
            chat_id: None,
            member_id: None,
        })
        .unwrap();
    let start = std::time::Instant::now();
    let v = loop {
        let v = cli_json(&e, &["ps", "--json"]);
        if v["launches"][0]["reason"] == "paused" {
            break v;
        }
        assert!(start.elapsed().as_secs() < 10, "{v}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(v["launches"][0]["id"], l.id);
    assert_eq!(v["launches"][0]["status"], LaunchStatus::Queued.as_str());
    let (ok, human) = cli(&e, &["ps"]);
    assert!(ok);
    assert!(
        human.contains("paused") && human.contains(&format!("L{}", l.id)),
        "{human}"
    );
}

#[test]
fn kill_accepts_t_prefix() {
    let e = env();
    let (ok, _) = cli(&e, &["kill", "T999"]);
    assert!(!ok, "no such task");
    let (ok, _) = cli(&e, &["kill", "nonsense"]);
    assert!(!ok);
    let (ok, out) = cli(&e, &["gc"]);
    assert!(ok, "{out}");
}

// ---- group chat (M3) ----

#[test]
fn chats_lists_open_chats() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (ok, out) = cli(&e, &["chats"]);
    assert!(ok, "{out}");
    let line = out
        .lines()
        .find(|l| l.starts_with(&format!("C{id} ")))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("talk"), "{line}");
    assert!(line.contains("@claude, @codex"), "{line}");
    assert!(line.contains("open"), "{line}");
    assert!(line.trim_end().ends_with('-'), "no branch yet: {line}");
}

#[test]
fn chat_close_closes() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (ok, out) = cli(&e, &["chat-close", &id.to_string()]);
    assert!(ok, "{out}");
    assert!(out.contains(&format!("Closed C{id}")), "{out}");
    let (_, open) = cli(&e, &["chats"]);
    assert!(!open.contains(&format!("C{id} ")), "{open}");
    let (_, all) = cli(&e, &["chats", "--all"]);
    let line = all
        .lines()
        .find(|l| l.starts_with(&format!("C{id} ")))
        .unwrap();
    assert!(line.contains("closed"), "{line}");
}

#[test]
fn chats_json_is_array() {
    let (e, roots, _d) = chat_env();
    two_member_chat(&e, &roots);
    let v = cli_json(&e, &["chats", "--json"]);
    let list = v.as_array().expect("an array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["title"], "talk");
    assert_eq!(list[0]["members"].as_array().unwrap().len(), 2);
}
