mod common;

use std::time::{Duration, Instant};

use agentlink::client::Client;
use agentlink::model::AgentKind;
use agentlink::wire::{ErrorCode, Request};
use common::*;

#[test]
fn send_by_kind_reaches_live_peer() {
    let e = env();
    let (mut claude, cid) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    send(&mut claude, "codex", "hello codex");
    let inb = inbox(&mut codex);
    assert_eq!(inb.len(), 1);
    assert_eq!(inb[0]["from"], cid.as_str());
    assert!(cid.starts_with("claude@app#"));
}

#[test]
fn reply_threads_back() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let sent = send(&mut claude, "codex", "question");
    let mid = inbox(&mut codex)[0]["id"].as_i64().unwrap();
    codex
        .call(&Request::Reply {
            message_id: mid,
            body: "answer".into(),
        })
        .unwrap();
    let thread_id = sent["thread_id"].as_i64().unwrap();
    let t = claude.call(&Request::ReadThread { thread_id }).unwrap();
    let msgs = t.as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["body"], "answer");
    assert_eq!(msgs[1]["thread_id"], thread_id);
}

#[test]
fn unknown_repo_is_rejected() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let r = claude.call(&Request::Send {
        to: "codex@nope".into(),
        body: "x".into(),
        subject: None,
        thread_id: None,
        wake: false,
    });
    assert_eq!(code_of(r), ErrorCode::UnknownRepo);
}

#[test]
fn unknown_agent_id_is_rejected() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let r = claude.call(&Request::Send {
        to: "codex@app#9".into(),
        body: "x".into(),
        subject: None,
        thread_id: None,
        wake: false,
    });
    assert_eq!(code_of(r), ErrorCode::UnknownTarget);
}

#[test]
fn offline_kind_mail_waits_for_registrant() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    send(&mut claude, "codex", "for whoever comes");
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    assert_eq!(inbox(&mut codex).len(), 1);
}

#[test]
fn wait_wakes_on_new_mail() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        send(&mut claude, "codex", "late");
        claude
    });
    let start = Instant::now();
    let got = codex
        .call(&Request::Wait {
            timeout_ms: 5000,
            thread_id: None,
            from: None,
        })
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(got["preview"], "late");
    drop(sender.join().unwrap());
}

#[test]
fn wait_returns_already_queued_mail() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    send(&mut claude, "codex", "early");
    let start = Instant::now();
    let got = codex
        .call(&Request::Wait {
            timeout_ms: 50_000,
            thread_id: None,
            from: None,
        })
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(got["preview"], "early");
}

#[test]
fn wait_times_out_with_none() {
    let e = env();
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let start = Instant::now();
    let got = codex
        .call(&Request::Wait {
            timeout_ms: 300,
            thread_id: None,
            from: None,
        })
        .unwrap();
    assert!(got.is_null());
    assert!(start.elapsed() >= Duration::from_millis(300));
}

#[test]
fn disconnect_marks_offline() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (codex, codex_id) = register(&e, AgentKind::Codex, 200);
    drop(codex);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let v = claude.call(&Request::ListAgents).unwrap();
        let online = v["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == codex_id.as_str());
        if !online {
            break;
        }
        assert!(Instant::now() < deadline, "codex still listed online");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn unregistered_connection_is_refused() {
    let e = env();
    let mut c = Client::connect(&e.home).unwrap();
    let r = c.call(&Request::Inbox {
        unread_only: true,
        limit: 10,
    });
    assert_eq!(code_of(r), ErrorCode::NotRegistered);
}

fn wait(c: &mut Client, ms: u64) -> serde_json::Value {
    c.call(&Request::Wait {
        timeout_ms: ms,
        thread_id: None,
        from: None,
    })
    .unwrap()
}

fn register_again(e: &Env, kind: AgentKind, pid: u32, previous: &str) -> (Client, String) {
    let mut c = Client::connect(&e.home).unwrap();
    let v = c
        .call(&Request::Register {
            kind,
            repo_path: e.repo.clone(),
            parent_pid: pid,
            origin: agentlink::model::Origin::Live,
            launch_task: None,
            previous_id: Some(previous.to_string()),
        })
        .unwrap();
    (c, v["id"].as_str().unwrap().to_string())
}

/// Wait until the broker has noticed `id`'s connection closed.
fn until_offline(e: &Env, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut probe = Client::connect(&e.home).unwrap();
    loop {
        let ps = probe.call(&Request::Ps).unwrap();
        if !ps["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == id)
        {
            return;
        }
        assert!(Instant::now() < deadline, "{id} still online");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn kind_address_excludes_sender() {
    let e = env();
    let (mut a, _) = register(&e, AgentKind::Claude, 100);
    let sent = send(&mut a, "claude", "anyone else?");
    assert!(sent["delivered_to"].is_null(), "sent to itself: {sent}");
    let (_b, b_id) = register(&e, AgentKind::Claude, 200);
    let sent = send(&mut a, "claude", "hi other claude");
    assert_eq!(sent["delivered_to"], b_id.as_str());
}

#[test]
fn reconnect_with_previous_id_keeps_identity_and_mail() {
    let e = env();
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let (claude, claude_id) = register(&e, AgentKind::Claude, 100);
    drop(claude);
    until_offline(&e, &claude_id);
    send(&mut codex, &claude_id, "result for you");
    let (mut again, again_id) = register_again(&e, AgentKind::Claude, 100, &claude_id);
    assert_eq!(again_id, claude_id);
    assert_eq!(inbox(&mut again).len(), 1);
}

#[test]
fn previous_id_of_a_live_agent_is_not_taken() {
    let e = env();
    let (_claude, claude_id) = register(&e, AgentKind::Claude, 100);
    let (_other, other_id) = register_again(&e, AgentKind::Claude, 300, &claude_id);
    assert_ne!(other_id, claude_id);
}

#[test]
fn new_session_inherits_unread_mail_of_closed_session() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (codex1, codex1_id) = register(&e, AgentKind::Codex, 200);
    let sent = send(&mut claude, "codex", "for whichever codex");
    assert_eq!(sent["delivered_to"], codex1_id.as_str());
    drop(codex1);
    until_offline(&e, &codex1_id);
    let (mut codex2, _) = register(&e, AgentKind::Codex, 300);
    let mail = inbox(&mut codex2);
    assert_eq!(mail.len(), 1, "{mail:?}");
}

#[test]
fn wait_does_not_return_the_same_message_twice() {
    let e = env();
    let (mut a, _) = register(&e, AgentKind::Claude, 100);
    let (mut b, _) = register(&e, AgentKind::Codex, 200);
    send(&mut a, "codex", "one");
    send(&mut a, "codex", "two");
    let first = wait(&mut b, 200);
    let second = wait(&mut b, 200);
    assert_ne!(first["id"], second["id"], "{first} / {second}");
    assert!(wait(&mut b, 200).is_null());
    // Still unread: the inbox shows both.
    assert_eq!(inbox(&mut b).len(), 2);
}

#[test]
fn wait_filter_finds_match_beyond_two_hundred_unread() {
    let e = env();
    let (mut a, _) = register(&e, AgentKind::Claude, 100);
    let (mut b, _) = register(&e, AgentKind::Codex, 200);
    for i in 0..205 {
        send(&mut a, "codex", &format!("noise {i}"));
    }
    let target = send(&mut a, "codex", "the one");
    let got = b
        .call(&Request::Wait {
            timeout_ms: 200,
            thread_id: Some(target["thread_id"].as_i64().unwrap()),
            from: None,
        })
        .unwrap();
    assert_eq!(got["id"], target["message_id"]);
}

#[test]
fn cannot_post_into_a_thread_you_are_not_in() {
    let e = env();
    let (mut a, _) = register(&e, AgentKind::Claude, 100);
    let (_b, b_id) = register(&e, AgentKind::Codex, 200);
    let other = tempfile::tempdir().unwrap();
    let web = other.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    let (mut c, _) = register_in(&e, &web, AgentKind::Claude, 300);
    let t = send(&mut a, &b_id, "private")["thread_id"]
        .as_i64()
        .unwrap();
    let r = c.call(&Request::Send {
        to: b_id.clone(),
        body: "let me in".into(),
        subject: None,
        thread_id: Some(t),
        wake: false,
    });
    assert_eq!(code_of(r), ErrorCode::Forbidden);
    assert_eq!(
        code_of(c.call(&Request::ReadThread { thread_id: t })),
        ErrorCode::NotFound
    );
}
