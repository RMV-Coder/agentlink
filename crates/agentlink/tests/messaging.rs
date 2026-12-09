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
