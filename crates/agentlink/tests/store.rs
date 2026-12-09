use agentlink::model::*;
use agentlink::store::{NewMessage, NewTask, Store, StoreError, TaskRole};
use serde_json::json;
use std::path::Path;

fn repo_dir(parent: &Path, name: &str) -> std::path::PathBuf {
    let p = parent.join(name);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn msg(
    from: &str,
    to_agent: Option<&str>,
    to_kind: AgentKind,
    repo_id: i64,
    body: &str,
) -> NewMessage {
    NewMessage {
        thread_id: None,
        from: from.into(),
        to_agent: to_agent.map(Into::into),
        to_kind,
        to_repo_id: repo_id,
        msg_type: MsgType::Message,
        subject: Some("hello".into()),
        body: body.into(),
        refs: json!({}),
        task_id: None,
        hop: 0,
    }
}

#[test]
fn repo_name_collision_gets_suffix() {
    let t1 = tempfile::tempdir().unwrap();
    let t2 = tempfile::tempdir().unwrap();
    let p1 = repo_dir(t1.path(), "app");
    let p2 = repo_dir(t2.path(), "app");
    let s = Store::open_in_memory().unwrap();
    let a = s.ensure_repo(&p1).unwrap();
    let b = s.ensure_repo(&p2).unwrap();
    assert_eq!(a.name, "app");
    assert_eq!(b.name, "app~2");
    assert_eq!(s.ensure_repo(&p1).unwrap().id, a.id);
    assert_eq!(s.repo_by_name("app~2").unwrap().unwrap().path, b.path);
}

#[test]
fn agent_ids_are_sequential_per_kind_and_repo() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    let c1 = s
        .create_agent(AgentKind::Claude, r.id, Origin::Live, 10)
        .unwrap();
    let c2 = s
        .create_agent(AgentKind::Claude, r.id, Origin::Live, 11)
        .unwrap();
    let x1 = s
        .create_agent(AgentKind::Codex, r.id, Origin::Live, 12)
        .unwrap();
    assert_eq!(c1.id, "claude@app#1");
    assert_eq!(c2.id, "claude@app#2");
    assert_eq!(x1.id, "codex@app#1");
    assert!(c1.online);
}

#[test]
fn body_over_cap_is_rejected() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    let big = "x".repeat(BODY_CAP + 1);
    let err = s
        .insert_message(msg("claude@app#1", None, AgentKind::Codex, r.id, &big))
        .unwrap_err();
    assert!(matches!(err, StoreError::BodyTooLarge));
    let ok = "x".repeat(BODY_CAP);
    assert!(
        s.insert_message(msg("claude@app#1", None, AgentKind::Codex, r.id, &ok))
            .is_ok()
    );
}

#[test]
fn inbox_and_read_flow() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    let c = s
        .create_agent(AgentKind::Claude, r.id, Origin::Live, 1)
        .unwrap();
    let x = s
        .create_agent(AgentKind::Codex, r.id, Origin::Live, 2)
        .unwrap();
    let m = s
        .insert_message(msg(&c.id, Some(&x.id), AgentKind::Codex, r.id, "hi there"))
        .unwrap();
    let inbox = s.inbox(&x.id, true, 50).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].from, c.id);
    assert_eq!(inbox[0].preview, "hi there");
    let full = s.read_message(m.id, &x.id).unwrap();
    assert_eq!(full.body, "hi there");
    assert_eq!(full.state, MsgState::Read);
    assert!(s.inbox(&x.id, true, 50).unwrap().is_empty());
    assert_eq!(s.inbox(&x.id, false, 50).unwrap().len(), 1);
}

#[test]
fn kind_addressed_mail_binds_to_first_registrant() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    s.insert_message(msg(
        "claude@app#1",
        None,
        AgentKind::Codex,
        r.id,
        "for any codex",
    ))
    .unwrap();
    let x = s
        .create_agent(AgentKind::Codex, r.id, Origin::Live, 2)
        .unwrap();
    assert_eq!(s.bind_unassigned(&x, r.id).unwrap(), 1);
    assert_eq!(s.inbox(&x.id, true, 50).unwrap().len(), 1);
    let x2 = s
        .create_agent(AgentKind::Codex, r.id, Origin::Live, 3)
        .unwrap();
    assert_eq!(s.bind_unassigned(&x2, r.id).unwrap(), 0);
}

#[test]
fn unpushed_then_mark_pushed() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    let x = s
        .create_agent(AgentKind::Codex, r.id, Origin::Live, 2)
        .unwrap();
    s.insert_message(msg(
        "claude@app#1",
        Some(&x.id),
        AgentKind::Codex,
        r.id,
        "ping",
    ))
    .unwrap();
    let un = s.unpushed(&x.id).unwrap();
    assert_eq!(un.len(), 1);
    s.mark_pushed(&[un[0].id]).unwrap();
    assert!(s.unpushed(&x.id).unwrap().is_empty());
    assert_eq!(s.inbox(&x.id, true, 50).unwrap().len(), 1);
}

#[test]
fn task_lifecycle_and_roles() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(t.path(), "app")).unwrap();
    let task = s
        .insert_task(NewTask {
            thread_id: None,
            kind: TaskKind::Task,
            requester: "claude@app#1".into(),
            to: "codex".into(),
            to_kind: AgentKind::Codex,
            to_repo_id: r.id,
            title: "do it".into(),
            instructions: "details".into(),
            write: false,
            pr: None,
            branch: None,
            base_branch: None,
            focus: None,
            hop: 0,
        })
        .unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(
        s.list_tasks("claude@app#1", TaskRole::Mine, None)
            .unwrap()
            .len(),
        1
    );
    s.set_task_status(task.id, TaskStatus::Claimed, Some("codex@app#1"))
        .unwrap();
    let mine = s
        .list_tasks("codex@app#1", TaskRole::AssignedToMe, None)
        .unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].assignee.as_deref(), Some("codex@app#1"));
    s.set_task_result(task.id, TaskStatus::Done, json!({"ok": true}))
        .unwrap();
    let done = s.task(task.id).unwrap();
    assert_eq!(done.status, TaskStatus::Done);
    assert_eq!(done.result, Some(json!({"ok": true})));
}

#[test]
fn flags_roundtrip() {
    let s = Store::open_in_memory().unwrap();
    assert!(!s.get_flag("paused").unwrap());
    s.set_flag("paused", true).unwrap();
    assert!(s.get_flag("paused").unwrap());
}
