mod common;

use agentlink::client::Client;
use agentlink::model::{AgentKind, TaskStatus};
use agentlink::store::TaskRole;
use agentlink::wire::{ErrorCode, Request};
use common::*;
use serde_json::{Value, json};

fn delegate(c: &mut Client) -> i64 {
    let v = c
        .call(&Request::DelegateTask {
            to: "codex".into(),
            title: "write tests".into(),
            instructions: "cover the parser".into(),
            write: false,
            repo: None,
            base_branch: None,
        })
        .unwrap();
    v["id"].as_i64().unwrap()
}

fn review(c: &mut Client) -> i64 {
    let v = c
        .call(&Request::RequestReview {
            to: "codex".into(),
            pr: Some("42".into()),
            branch: None,
            focus: None,
        })
        .unwrap();
    v["id"].as_i64().unwrap()
}

fn update(c: &mut Client, id: i64, status: TaskStatus) -> anyhow::Result<Value> {
    c.call(&Request::UpdateTask {
        id,
        status,
        note: None,
    })
}

fn complete(c: &mut Client, id: i64, result: Value) -> anyhow::Result<Value> {
    c.call(&Request::CompleteTask {
        id,
        result,
        outcome: TaskStatus::Done,
    })
}

#[test]
fn delegate_creates_task_and_message() {
    let e = env();
    let (mut claude, cid) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let id = delegate(&mut claude);
    let inb = inbox(&mut codex);
    assert_eq!(inb.len(), 1);
    assert_eq!(inb[0]["msg_type"], "task");
    assert_eq!(inb[0]["task_id"], id);
    let t = codex.call(&Request::GetTask { id }).unwrap();
    assert_eq!(t["task"]["status"], "open");
    assert_eq!(t["task"]["requester"], cid.as_str());
    let mine = claude
        .call(&Request::ListTasks {
            role: TaskRole::Mine,
            status: None,
        })
        .unwrap();
    assert_eq!(mine.as_array().unwrap().len(), 1);
}

#[test]
fn claim_sets_assignee_and_notifies_requester() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, xid) = register(&e, AgentKind::Codex, 200);
    let id = delegate(&mut claude);
    update(&mut codex, id, TaskStatus::Claimed).unwrap();
    let t = claude.call(&Request::GetTask { id }).unwrap();
    assert_eq!(t["task"]["assignee"], xid.as_str());
    let inb = inbox(&mut claude);
    assert_eq!(inb.len(), 1);
    assert_eq!(inb[0]["msg_type"], "status");
    assert_eq!(inb[0]["subject"], format!("T{id}: claimed"));
}

#[test]
fn only_assignee_can_complete() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let (mut codex2, _) = register(&e, AgentKind::Codex, 300);
    let id = delegate(&mut claude);
    // The task went to whichever codex was most recently active; find it.
    let (owner, other) = if inbox(&mut codex).is_empty() {
        (&mut codex2, &mut codex)
    } else {
        (&mut codex, &mut codex2)
    };
    update(owner, id, TaskStatus::Claimed).unwrap();
    assert_eq!(
        code_of(complete(other, id, json!("done"))),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code_of(complete(&mut claude, id, json!("done"))),
        ErrorCode::Forbidden
    );
    complete(owner, id, json!("all done")).unwrap();
    let res: Vec<Value> = inbox(&mut claude)
        .into_iter()
        .filter(|m| m["msg_type"] == "result")
        .collect();
    assert_eq!(res.len(), 1);
}

#[test]
fn review_result_must_match_shape() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let id = review(&mut claude);
    update(&mut codex, id, TaskStatus::InProgress).unwrap();
    assert_eq!(
        code_of(complete(&mut codex, id, json!({"verdict": "meh"}))),
        ErrorCode::Invalid
    );
    complete(
        &mut codex,
        id,
        json!({"verdict": "approve", "summary": "ok", "findings": []}),
    )
    .unwrap();
    let t = claude.call(&Request::GetTask { id }).unwrap();
    assert_eq!(t["task"]["status"], "done");
    assert_eq!(t["task"]["result"]["verdict"], "approve");
}

#[test]
fn review_needs_exactly_one_of_pr_or_branch() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let none = claude.call(&Request::RequestReview {
        to: "codex".into(),
        pr: None,
        branch: None,
        focus: None,
    });
    assert_eq!(code_of(none), ErrorCode::Invalid);
    let both = claude.call(&Request::RequestReview {
        to: "codex".into(),
        pr: Some("1".into()),
        branch: Some("b".into()),
        focus: None,
    });
    assert_eq!(code_of(both), ErrorCode::Invalid);
}

#[test]
fn cancel_by_requester_only() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let id = delegate(&mut claude);
    assert_eq!(
        code_of(codex.call(&Request::CancelTask { id })),
        ErrorCode::Forbidden
    );
    claude.call(&Request::CancelTask { id }).unwrap();
    let t = codex.call(&Request::GetTask { id }).unwrap();
    assert_eq!(t["task"]["status"], "cancelled");
    let statuses: Vec<Value> = inbox(&mut codex)
        .into_iter()
        .filter(|m| m["msg_type"] == "status")
        .collect();
    assert_eq!(statuses.len(), 1);
}

#[test]
fn terminal_status_is_final() {
    let e = env();
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    let (mut codex, _) = register(&e, AgentKind::Codex, 200);
    let id = delegate(&mut claude);
    update(&mut codex, id, TaskStatus::Claimed).unwrap();
    complete(&mut codex, id, json!("done")).unwrap();
    assert_eq!(
        code_of(update(&mut codex, id, TaskStatus::InProgress)),
        ErrorCode::Invalid
    );
    assert_eq!(
        code_of(claude.call(&Request::CancelTask { id })),
        ErrorCode::Invalid
    );
}
