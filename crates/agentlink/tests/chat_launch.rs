//! Group-chat deliveries that go to an open window or to a background turn.
#![cfg(feature = "test-support")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use agentlink::broker::BrokerOpts;
use agentlink::client::Client;
use agentlink::config::LaunchLimits;
use agentlink::hooks::HookEvent;
use agentlink::model::{AgentKind, DeliveryStatus};
use agentlink::runner::FakeRunner;
use agentlink::store::Store;
use agentlink::wire::Request;
use common::fake::*;
use common::*;
use serde_json::Value;

const HELD: &str = "codex may be open in a window agentlink can't identify yet, so the message is held. Send a prompt in that window, or release it from the page.";

fn env(sp: &FakeSpawner) -> (Env, agentlink::sessions::SessionRoots, tempfile::TempDir) {
    chat_env_with(BrokerOpts {
        spawner: Arc::new(sp.clone()),
        git: Arc::new(FakeRunner::default()),
        gh: Arc::new(FakeRunner::default()),
        tick: Duration::from_millis(50),
        limits_override: Some(LaunchLimits::default()),
        programs_on_path: Some(vec![AgentKind::Claude, AgentKind::Codex]),
        idle_after: Duration::from_millis(1000),
        ..BrokerOpts::default()
    })
}

fn store(e: &Env) -> Store {
    Store::open(&e.home.db_path()).unwrap()
}

fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn post(c: &mut Client, chat: i64, body: &str) -> Value {
    c.call(&Request::ChatPost { chat_id: chat, body: body.into() })
        .unwrap()
}

fn system_posts(e: &Env, chat: i64) -> Vec<String> {
    store(e)
        .posts_after(chat, 0, 100)
        .unwrap()
        .into_iter()
        .filter(|p| p.from == "system")
        .map(|p| p.body)
        .collect()
}

/// The launched agent answers in the (only) chat it is in.
fn answer(text: &'static str) -> Script {
    Arc::new(move |c, _| {
        let chats = c.call(&Request::ChatList { include_closed: false }).unwrap();
        let id = chats[0]["id"].as_i64().expect("the launched agent sees its chat");
        post(c, id, text);
        0
    })
}

fn hang_then_answer() -> Script {
    Arc::new(|c, ctl| {
        ctl.hang();
        let chats = c.call(&Request::ChatList { include_closed: false }).unwrap();
        let id = chats[0]["id"].as_i64().unwrap();
        post(c, id, "late answer");
        0
    })
}

fn hang() -> Script {
    Arc::new(|_, ctl| {
        ctl.hang();
        0
    })
}

#[test]
fn closed_member_is_resumed_with_its_session_id() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let mut u = user(&e);
    post(&mut u, id, "@codex and @claude, thoughts?");
    eventually("two launches", || sp.cmds().len() == 2);
    let cmds = sp.cmds();
    let codex = cmds.iter().find(|c| c.program == "codex").unwrap();
    let i = codex.args.iter().position(|a| a == "resume").unwrap();
    assert_eq!(codex.args[i + 1], CODEX_SID);
    let claude = cmds.iter().find(|c| c.program == "claude").unwrap();
    let i = claude.args.iter().position(|a| a == "--resume").unwrap();
    assert_eq!(claude.args[i + 1], CLAUDE_SID);
    let prompt = codex.args.last().unwrap();
    assert!(prompt.starts_with(&format!("You were named in group chat {id}.")), "{prompt}");
    assert_eq!(codex.cwd, e.repo);
    sp.release_all();
}

#[test]
fn launched_member_can_post_and_answers_delivery() {
    let sp = FakeSpawner::new(answer("here is my answer"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex go");
    eventually("the answer", || {
        store(&e)
            .posts_after(id, 0, 10)
            .unwrap()
            .iter()
            .any(|p| p.body == "here is my answer" && p.refs["label"] == "codex")
    });
    let s = store(&e);
    assert_eq!(s.deliveries_with_status(&[DeliveryStatus::Answered]).unwrap().len(), 1);
}

#[test]
fn busy_member_gets_hook_delivery_not_launch() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::PromptSubmit);
    let v = post(&mut user(&e), id, "@codex look");
    assert_eq!(v["named"][0]["state"], "open");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty(), "a busy open window is never resumed");
    let v = set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    let notes: Vec<&str> = v["notes"].as_array().unwrap().iter().filter_map(|n| n.as_str()).collect();
    assert!(notes.iter().any(|n| *n == format!("group chat {id}: you named you")), "{v}");
}

#[test]
fn idle_under_two_minutes_waits() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    let t = Instant::now();
    post(&mut user(&e), id, "@codex later?");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty(), "idle for less than idle_after: wait");
    eventually("the resume once idle long enough", || sp.cmds().len() == 1);
    assert!(t.elapsed() >= Duration::from_millis(950));
    sp.release_all();
}

#[test]
fn prompt_in_idle_window_takes_the_delivery() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    post(&mut user(&e), id, "@codex psst");
    let v = set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::PromptSubmit);
    assert!(v["notes"].to_string().contains("named you"), "{v}");
    std::thread::sleep(Duration::from_millis(1300));
    assert!(sp.cmds().is_empty(), "the window took it: no background turn");
}

#[test]
fn maybe_open_member_is_held_not_resumed() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242); // no session ID known
    let v = post(&mut user(&e), id, "@codex one");
    assert_eq!(v["named"][0]["state"], "held");
    post(&mut user(&e), id, "@codex two");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
    assert_eq!(system_posts(&e, id), [HELD]);
    user(&e)
        .call(&Request::ChatRelease { chat_id: id, label: "codex".into() })
        .unwrap();
    eventually("the released member's resume", || sp.cmds().len() == 1);
    sp.release_all();
}

#[test]
fn post_during_running_turn_starts_no_second_launch() {
    let sp = FakeSpawner::new(hang_then_answer());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let mut u = user(&e);
    post(&mut u, id, "@codex first");
    eventually("the first launch", || sp.cmds().len() == 1);
    let v = post(&mut u, id, "@codex and also this");
    assert_eq!(v["named"][0]["state"], "working");
    sp.release(0);
    eventually("the answer", || {
        store(&e).posts_after(id, 0, 20).unwrap().iter().any(|p| p.body == "late answer")
    });
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(sp.cmds().len(), 1);
}

#[test]
fn wake_and_resume_ignore_chat_launches() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex busy work");
    eventually("the chat launch", || sp.cmds().len() == 1);
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    claude
        .call(&Request::Send {
            to: "codex".into(),
            body: "unrelated".into(),
            subject: None,
            thread_id: None,
            wake: true,
        })
        .unwrap();
    eventually("the wake launch", || sp.cmds().len() == 2);
    sp.release_all();
}

#[test]
fn gone_session_posts_line_and_stops() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    std::fs::remove_dir_all(roots.codex.join("sessions")).unwrap();
    post(&mut user(&e), id, "@codex anyone?");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
    assert_eq!(system_posts(&e, id), ["codex's session is gone. Replace it from the page."]);
    let s = store(&e);
    assert_eq!(s.deliveries_with_status(&[DeliveryStatus::Failed]).unwrap().len(), 1);
    assert!(s.members(id).unwrap().iter().any(|m| m.label == "codex" && m.gone));
}
