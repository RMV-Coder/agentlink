use agentlink::model::*;
use agentlink::store::{NewLaunch, NewMessage, NewTask, Store, StoreError, TaskRole};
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

// ---- milestone 2: launches ----

fn task_in(s: &Store, repo_id: i64) -> TaskInfo {
    s.insert_task(NewTask {
        thread_id: None,
        kind: TaskKind::Task,
        requester: "claude@app#1".into(),
        to: "codex".into(),
        to_kind: AgentKind::Codex,
        to_repo_id: repo_id,
        title: "t".into(),
        instructions: "do it".into(),
        write: false,
        pr: None,
        branch: None,
        base_branch: None,
        focus: None,
        hop: 0,
    })
    .unwrap()
}

fn new_launch(t: &TaskInfo, repo_id: i64) -> NewLaunch {
    NewLaunch {
        task_id: Some(t.id),
        thread_id: t.thread_id,
        kind: AgentKind::Codex,
        repo_id,
        mode: LaunchMode::Read,
        hop: 1,
        prompt: "go".into(),
        resume_of: None,
        workdir: None,
        worktree: None,
        branch: None,
        session_id: None,
        requester: "claude@app#1".into(),
        chat_id: None,
        member_id: None,
    }
}

#[test]
fn launch_lifecycle_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    let l = s.insert_launch(new_launch(&t, r.id)).unwrap();
    assert_eq!(l.status, LaunchStatus::Queued);
    assert_eq!(l.task_id, Some(t.id));
    assert_eq!(s.starts_since(0).unwrap(), 0);
    s.set_launch_queued(l.id, "paused").unwrap();
    assert_eq!(s.launch(l.id).unwrap().reason.as_deref(), Some("paused"));
    let wd = d.path().join("wt");
    s.set_launch_running(
        l.id,
        &wd,
        Some(&wd),
        Some("agentlink/T1"),
        42,
        &d.path().join("log.txt"),
        Some("S1"),
    )
    .unwrap();
    let run = s.launch(l.id).unwrap();
    assert_eq!(run.status, LaunchStatus::Running);
    assert_eq!(run.workdir.as_deref(), Some(wd.as_path()));
    assert_eq!(run.branch.as_deref(), Some("agentlink/T1"));
    assert_eq!(run.session_id.as_deref(), Some("S1"));
    assert!(run.started_at.is_some());
    assert_eq!(run.reason, None);
    assert_eq!(s.starts_since(0).unwrap(), 1);
    assert_eq!(
        s.launches_with_status(LaunchStatus::Running).unwrap().len(),
        1
    );
    s.set_launch_agent(l.id, "codex@app#3").unwrap();
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, Some("S2"), Some(99))
        .unwrap();
    let done = s.launch(l.id).unwrap();
    assert_eq!(done.status, LaunchStatus::Exited);
    assert_eq!(done.session_id.as_deref(), Some("S2"));
    assert_eq!(done.keep_until, Some(99));
    assert_eq!(done.agent_id.as_deref(), Some("codex@app#3"));
    assert!(done.ended_at.is_some());
    assert_eq!(s.launches_for_task(t.id).unwrap().len(), 1);
}

#[test]
fn resumable_launch_respects_keep_until() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    let l = s.insert_launch(new_launch(&t, r.id)).unwrap();
    let now = now_ms();
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, Some("S1"), Some(now + 1))
        .unwrap();
    assert_eq!(
        s.resumable_launch(t.thread_id, now).unwrap().map(|l| l.id),
        Some(l.id)
    );
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, Some("S1"), Some(now - 1))
        .unwrap();
    assert!(s.resumable_launch(t.thread_id, now).unwrap().is_none());
    // A cancelled task is not resumed.
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, Some("S1"), Some(now + 1))
        .unwrap();
    s.set_task_status(t.id, TaskStatus::Cancelled, None)
        .unwrap();
    assert!(s.resumable_launch(t.thread_id, now).unwrap().is_none());
}

#[test]
fn running_launches_fail_on_reopen() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("agentlink.db");
    let (id, queued) = {
        let s = Store::open(&db).unwrap();
        let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
        let t = task_in(&s, r.id);
        let l = s.insert_launch(new_launch(&t, r.id)).unwrap();
        s.set_launch_running(l.id, d.path(), None, None, 7, &d.path().join("log"), None)
            .unwrap();
        let q = s.insert_launch(new_launch(&t, r.id)).unwrap();
        (l.id, q.id)
    };
    let s = Store::open(&db).unwrap();
    let failed = s.fail_running_on_open(Some(123)).unwrap();
    assert_eq!(failed.iter().map(|l| l.id).collect::<Vec<_>>(), [id]);
    let l = s.launch(id).unwrap();
    assert_eq!(l.status, LaunchStatus::Failed);
    assert_eq!(l.reason.as_deref(), Some("broker restarted"));
    assert_eq!(
        l.keep_until,
        Some(123),
        "its worktree is kept like any other"
    );
    assert_eq!(s.launch(queued).unwrap().status, LaunchStatus::Queued);
}

#[test]
fn expired_worktrees_skip_active_ones() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    let wt = d.path().join("wt");
    let old = s.insert_launch(new_launch(&t, r.id)).unwrap();
    s.set_launch_running(old.id, &wt, Some(&wt), None, 1, &d.path().join("l"), None)
        .unwrap();
    s.set_launch_ended(old.id, LaunchStatus::Exited, None, None, Some(10))
        .unwrap();
    assert_eq!(s.expired_worktrees(20).unwrap().len(), 1);
    assert!(s.expired_worktrees(5).unwrap().is_empty());
    // A resume running in the same worktree keeps it.
    let resume = s.insert_launch(new_launch(&t, r.id)).unwrap();
    s.set_launch_running(
        resume.id,
        &wt,
        Some(&wt),
        None,
        2,
        &d.path().join("l2"),
        None,
    )
    .unwrap();
    assert!(s.expired_worktrees(20).unwrap().is_empty());
}

#[test]
fn task_context_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    assert_eq!(t.context, None);
    s.set_task_context(t.id, "PR #4: diff…").unwrap();
    assert_eq!(
        s.task(t.id).unwrap().context.as_deref(),
        Some("PR #4: diff…")
    );
}

#[test]
fn prune_keeps_open_task_threads() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let done = task_in(&s, r.id);
    s.insert_message(NewMessage {
        thread_id: Some(done.thread_id),
        task_id: Some(done.id),
        ..msg("claude@app#1", None, AgentKind::Codex, r.id, "done one")
    })
    .unwrap();
    s.set_task_status(done.id, TaskStatus::Done, None).unwrap();
    let open = task_in(&s, r.id);
    s.insert_message(NewMessage {
        thread_id: Some(open.thread_id),
        task_id: Some(open.id),
        ..msg("claude@app#1", None, AgentKind::Codex, r.id, "open one")
    })
    .unwrap();
    let plain = s
        .insert_message(msg("claude@app#1", None, AgentKind::Codex, r.id, "chat"))
        .unwrap();
    let day = 24 * 60 * 60 * 1000;
    assert_eq!(
        s.prune(now_ms() + 29 * day, 30).unwrap(),
        0,
        "nothing is old yet"
    );
    let pruned = s.prune(now_ms() + 41 * day, 30).unwrap();
    assert_eq!(pruned, 2, "the done-task thread and the plain thread");
    assert!(s.task(done.id).is_err());
    assert!(s.thread(plain.thread_id).unwrap().is_empty());
    assert_eq!(s.thread(open.thread_id).unwrap().len(), 1);
}

#[test]
fn queue_and_start_never_revive_an_ended_launch() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    let l = s.insert_launch(new_launch(&t, r.id)).unwrap();
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, None, None)
        .unwrap();
    s.set_launch_queued(l.id, "paused").unwrap();
    assert_eq!(s.launch(l.id).unwrap().status, LaunchStatus::Exited);
    assert!(!s.mark_launch_started(l.id).unwrap());
    assert_eq!(s.launch(l.id).unwrap().status, LaunchStatus::Exited);
    let q = s.insert_launch(new_launch(&t, r.id)).unwrap();
    assert!(s.mark_launch_started(q.id).unwrap());
}

#[test]
fn prune_keeps_threads_whose_launch_still_holds_a_worktree() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open_in_memory().unwrap();
    let r = s.ensure_repo(&repo_dir(d.path(), "app")).unwrap();
    let t = task_in(&s, r.id);
    s.set_task_status(t.id, TaskStatus::Done, None).unwrap();
    let wt = d.path().join("wt");
    let l = s.insert_launch(new_launch(&t, r.id)).unwrap();
    s.set_launch_running(l.id, &wt, Some(&wt), None, 7, &d.path().join("log"), None)
        .unwrap();
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, None, Some(0))
        .unwrap();
    let day = 24 * 60 * 60 * 1000;
    assert_eq!(
        s.prune(now_ms() + 41 * day, 30).unwrap(),
        0,
        "gc must remove it first"
    );
    s.clear_worktree(&wt).unwrap();
    assert_eq!(s.prune(now_ms() + 41 * day, 30).unwrap(), 1);
}
