mod common;

use std::time::Duration;

use agentlink::broker::chat::mentions;
use agentlink::client::Client;
use agentlink::hooks::HookEvent;
use agentlink::model::{AgentKind, DeliveryStatus};
use agentlink::store::Store;
use agentlink::wire::{ErrorCode, Request};
use common::*;
use serde_json::Value;

fn store(e: &Env) -> Store {
    Store::open(&e.home.db_path()).unwrap()
}

fn post(c: &mut Client, chat: i64, body: &str) -> Value {
    c.call(&Request::ChatPost {
        chat_id: chat,
        body: body.into(),
    })
    .unwrap()
}

fn deliveries(s: &Store, status: DeliveryStatus) -> usize {
    s.deliveries_with_status(&[status]).unwrap().len()
}

#[test]
fn mentions_cases() {
    let l: Vec<String> = vec!["claude".into(), "codex".into()];
    let l2: Vec<String> = vec!["claude".into(), "claude-api".into()];
    assert_eq!(mentions("@claude and @CODEX", &l), ["claude", "codex"]);
    assert_eq!(mentions("mail me@claude", &l), Vec::<String>::new());
    assert_eq!(mentions("@claude-api please", &l2), ["claude-api"]);
    assert_eq!(mentions("@claude, @claude", &l), ["claude"]);
    assert_eq!(mentions("(@codex) then @claude.", &l), ["codex", "claude"]);
    assert_eq!(mentions("@claudette", &l), Vec::<String>::new());
}

#[test]
fn user_post_names_member_creates_delivery() {
    let (e, roots, _d) = chat_env();
    let chat = two_member_chat(&e, &roots);
    let id = chat["id"].as_i64().unwrap();
    let mut u = user(&e);
    let v = post(&mut u, id, "@codex what do you think?");
    assert_eq!(v["post"]["from"], "you");
    assert_eq!(v["named"][0]["label"], "codex");
    let s = store(&e);
    // Nobody has codex open, so its turn is resumed in the background.
    let d = s
        .deliveries_with_status(&[DeliveryStatus::Launched])
        .unwrap();
    assert_eq!(d.len(), 1);
    assert!(!d[0].by_ai);
    assert_eq!(s.member(d[0].member_id).unwrap().label, "codex");
}

#[test]
fn unnamed_post_creates_no_delivery() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "just a note");
    assert_eq!(deliveries(&store(&e), DeliveryStatus::Pending), 0);
    assert_eq!(store(&e).posts_after(id, 0, 10).unwrap().len(), 1);
}

#[test]
fn agent_cannot_post_to_chat_it_is_not_in() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (mut other, _) = register(&e, AgentKind::Claude, 900);
    set_session(
        &e,
        900,
        AgentKind::Claude,
        "99999999-0000-4000-8000-000000000009",
        HookEvent::SessionStart,
    );
    let r = other.call(&Request::ChatPost {
        chat_id: id,
        body: "hi".into(),
    });
    assert_eq!(code_of(r), ErrorCode::Forbidden);
}

#[test]
fn codex_and_claude_ping_pong_stops_at_cap() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(
        &e,
        100,
        AgentKind::Claude,
        CLAUDE_SID,
        HookEvent::SessionStart,
    );
    set_session(
        &e,
        4242,
        AgentKind::Codex,
        CODEX_SID,
        HookEvent::SessionStart,
    );
    for i in 0..6 {
        if i % 2 == 0 {
            post(&mut claude, id, "@codex your turn");
        } else {
            post(&mut codex, id, "@claude your turn");
        }
    }
    let s = store(&e);
    let all = s
        .deliveries_with_status(&[
            DeliveryStatus::Pending,
            DeliveryStatus::Answered,
            DeliveryStatus::Capped,
        ])
        .unwrap();
    assert_eq!(
        all.iter()
            .filter(|d| d.status != DeliveryStatus::Capped)
            .count(),
        4
    );
    assert_eq!(
        all.iter()
            .filter(|d| d.status == DeliveryStatus::Capped)
            .count(),
        2
    );
    let notes: Vec<_> = s
        .posts_after(id, 0, 50)
        .unwrap()
        .into_iter()
        .filter(|p| p.from == "system")
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].body, "waiting for you (4 exchanges)");
    post(&mut user(&e), id, "@claude carry on");
    post(&mut codex, id, "@claude one more");
    let capped = deliveries(&s, DeliveryStatus::Capped);
    assert_eq!(
        capped, 2,
        "after the user's post the next AI naming is delivered"
    );
}

#[test]
fn chat_open_refused_from_agent_descendant() {
    let (e, _roots, _d) = chat_env();
    let (_a, _) = register(&e, AgentKind::Claude, 777);
    let mut c = Client::connect(&e.home).unwrap();
    let r = c.call(&Request::ChatOpen {
        ancestor_pids: vec![1, 777],
    });
    assert_eq!(code_of(r), ErrorCode::Forbidden);
}

#[test]
fn user_only_requests_refused_for_plain_and_agent_conns() {
    let (e, roots, _d) = chat_env();
    write_session(&roots, AgentKind::Claude, CLAUDE_SID, &e.repo);
    let req = || Request::ChatCreate {
        title: "t".into(),
        members: vec![agentlink::wire::MemberSpec {
            kind: AgentKind::Claude,
            session_id: CLAUDE_SID.into(),
        }],
    };
    let mut plain = Client::connect(&e.home).unwrap();
    assert_eq!(code_of(plain.call(&req())), ErrorCode::Forbidden);
    let (mut agent, _) = register(&e, AgentKind::Claude, 100);
    assert_eq!(code_of(agent.call(&req())), ErrorCode::Forbidden);
    assert!(user(&e).call(&req()).is_ok());
}

#[test]
fn start_group_chat_needs_known_session() {
    let (e, roots, _d) = chat_env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let start = || Request::StartGroupChat {
        with: "codex".into(),
        title: None,
    };
    let r = claude.call(&start());
    let err = r.expect_err("no session yet");
    assert!(
        err.to_string()
            .contains("send any prompt in this window first"),
        "{err}"
    );
    write_session(&roots, AgentKind::Claude, CLAUDE_SID, &e.repo);
    write_session(&roots, AgentKind::Codex, CODEX_SID, &e.repo);
    set_session(
        &e,
        100,
        AgentKind::Claude,
        CLAUDE_SID,
        HookEvent::PromptSubmit,
    );
    let v = claude.call(&start()).unwrap();
    let labels: Vec<&str> = v["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["claude", "codex"]);
    assert_eq!(v["chat"]["title"], "chat with codex");
}

#[test]
fn member_can_read_chat_thread() {
    let (e, roots, _d) = chat_env();
    let chat = two_member_chat(&e, &roots);
    let thread = chat["thread_id"].as_i64().unwrap();
    post(&mut user(&e), chat["id"].as_i64().unwrap(), "hello all");
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    set_session(
        &e,
        100,
        AgentKind::Claude,
        CLAUDE_SID,
        HookEvent::SessionStart,
    );
    let v = claude
        .call(&Request::ReadThread { thread_id: thread })
        .unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1);
    let (mut other, _) = register(&e, AgentKind::Codex, 555);
    assert_eq!(
        code_of(other.call(&Request::ReadThread { thread_id: thread })),
        ErrorCode::NotFound
    );
}

#[test]
fn wait_chat_returns_named_answer() {
    let (e, roots, _d) = chat_env();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(
        &e,
        100,
        AgentKind::Claude,
        CLAUDE_SID,
        HookEvent::SessionStart,
    );
    set_session(
        &e,
        4242,
        AgentKind::Codex,
        CODEX_SID,
        HookEvent::SessionStart,
    );
    let asked = post(&mut claude, id, "@codex ready?");
    let after = asked["post"]["id"].as_i64().unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        post(&mut codex, id, "ready");
    });
    let v = claude
        .call(&Request::WaitChat {
            chat_id: id,
            after_id: after,
            from_labels: vec!["codex".into()],
            timeout_ms: 5000,
        })
        .unwrap();
    t.join().unwrap();
    assert_eq!(v["body"], "ready");
    assert_eq!(v["refs"]["label"], "codex");
}
