//! Tasks and review requests (spec §7.1, §7.4).
//!
//! A task is opened by a `task` / `review_request` message to the target.
//! Its recipient claims it (becoming the assignee), the assignee completes
//! it, and the requester may cancel it. Every change notifies the other side.

use serde_json::{Value, json};

use super::State;
use super::handlers::{Fail, Me, Reply, fail, resolve_target, to_value};
use crate::model::{AgentKind, MsgType, ReviewResult, TaskInfo, TaskKind, TaskStatus};
use crate::store::{NewMessage, NewTask};
use crate::wire::{ErrorCode, Request};

pub(super) fn task_op(st: &mut State, me: &Me, req: Request) -> Reply {
    match req {
        Request::DelegateTask {
            to,
            title,
            instructions,
            write,
            repo,
            base_branch,
        } => {
            let to = with_repo(&to, repo.as_deref());
            let refs = json!({ "write": write, "base_branch": base_branch });
            let task = open_task(
                st,
                me,
                &to,
                TaskKind::Task,
                title,
                instructions,
                write,
                None,
                None,
                base_branch,
                None,
                refs,
            )?;
            to_value(&task)
        }
        Request::RequestReview {
            to,
            pr,
            branch,
            focus,
        } => {
            let (title, what) = match (&pr, &branch) {
                (Some(p), None) => (format!("Review PR {p}"), format!("PR {p}")),
                (None, Some(b)) => (format!("Review branch {b}"), format!("branch {b}")),
                _ => return Err(fail(ErrorCode::Invalid, "give exactly one of pr or branch")),
            };
            let instructions = format!(
                "Review {what}.{}\nReturn your review with complete_task: \
                 {{\"verdict\": \"approve\"|\"comment\"|\"changes_requested\", \"summary\": \"…\", \
                 \"findings\": [{{\"file\", \"line\", \"severity\", \"message\"}}]}}",
                focus
                    .as_deref()
                    .map(|f| format!(" Focus: {f}"))
                    .unwrap_or_default()
            );
            let refs = json!({ "pr": pr, "branch": branch, "focus": focus });
            let task = open_task(
                st,
                me,
                &to,
                TaskKind::Review,
                title,
                instructions,
                false,
                pr,
                branch,
                None,
                focus,
                refs,
            )?;
            to_value(&task)
        }
        Request::ListTasks { role, status } => {
            to_value(&st.store.list_tasks(&me.id, role, status)?)
        }
        Request::GetTask { id } => {
            let task = visible_task(st, me, id)?;
            let thread = st.store.thread(task.thread_id)?;
            let launches: Vec<Value> = st
                .store
                .launches_for_task(id)?
                .into_iter()
                .map(|l| {
                    json!({
                        "id": l.id,
                        "kind": l.kind,
                        "mode": l.mode,
                        "status": l.status,
                        "reason": l.reason,
                        "log_path": l.log_path,
                    })
                })
                .collect();
            Ok(json!({ "task": task, "thread": thread, "launches": launches }))
        }
        Request::UpdateTask { id, status, note } => {
            if !matches!(status, TaskStatus::Claimed | TaskStatus::InProgress) {
                return Err(fail(
                    ErrorCode::Invalid,
                    "update_task sets claimed or in_progress; use complete_task or cancel_task to finish",
                ));
            }
            let task = st.store.task(id)?;
            ensure_open(&task)?;
            claim(st, me, &task)?;
            st.store.set_task_status(id, status, Some(&me.id))?;
            notify(
                st,
                me,
                &task,
                &task.requester,
                MsgType::Status,
                status,
                note.unwrap_or_else(|| status.to_string()),
                json!({}),
            )?;
            to_value(&st.store.task(id)?)
        }
        Request::CompleteTask {
            id,
            result,
            outcome,
        } => {
            if !matches!(outcome, TaskStatus::Done | TaskStatus::Failed) {
                return Err(fail(ErrorCode::Invalid, "outcome must be done or failed"));
            }
            let task = st.store.task(id)?;
            ensure_open(&task)?;
            claim(st, me, &task)?;
            let body = if task.kind == TaskKind::Review && outcome == TaskStatus::Done {
                let review: ReviewResult = serde_json::from_value(result.clone()).map_err(|e| {
                    fail(
                        ErrorCode::Invalid,
                        format!("a review result needs verdict, summary, findings: {e}"),
                    )
                })?;
                render_review(&review)
            } else {
                match &result {
                    Value::String(s) => s.clone(),
                    v => serde_json::to_string_pretty(v).unwrap_or_default(),
                }
            };
            st.store.set_task_status(id, outcome, Some(&me.id))?;
            st.store.set_task_result(id, outcome, result.clone())?;
            notify(
                st,
                me,
                &task,
                &task.requester,
                MsgType::Result,
                outcome,
                body,
                json!({ "result": result }),
            )?;
            to_value(&st.store.task(id)?)
        }
        Request::CancelTask { id } => {
            let task = st.store.task(id)?;
            if task.requester != me.id {
                return Err(fail(
                    ErrorCode::Forbidden,
                    "only the requester can cancel a task",
                ));
            }
            ensure_open(&task)?;
            st.store.set_task_status(id, TaskStatus::Cancelled, None)?;
            super::launches::stop_task_launches(st, id)?;
            let opener = st.store.task_message(id)?;
            let target = task.assignee.clone().or(opener.to.clone());
            let body = format!("T{id} was cancelled by {}", me.id);
            match target {
                Some(t) => notify(
                    st,
                    me,
                    &task,
                    &t,
                    MsgType::Status,
                    TaskStatus::Cancelled,
                    body,
                    json!({}),
                )?,
                None => {
                    // Still unbound: drop a note for whoever of that kind registers.
                    let (_, kind, repo_id) =
                        resolve_target(st, &task.requester, opener_repo(st, &opener)?, &task.to)?;
                    insert_note(
                        st,
                        me,
                        &task,
                        None,
                        kind,
                        repo_id,
                        MsgType::Status,
                        TaskStatus::Cancelled,
                        body,
                        json!({}),
                    )?;
                }
            }
            to_value(&st.store.task(id)?)
        }
        _ => Err(fail(ErrorCode::Invalid, "unsupported request")),
    }
}

/// `"codex"` + repo `"web"` → `"codex@web"`; explicit addresses are kept.
fn with_repo(to: &str, repo: Option<&str>) -> String {
    match repo {
        Some(r) if !to.contains('@') && !to.contains('#') => format!("{to}@{r}"),
        _ => to.to_string(),
    }
}

/// `pr`, `branch` and `base_branch` reach git and gh as arguments: a value
/// that looks like an option (`--output=…`) would be read as one.
fn check_ref(name: &str, v: Option<&str>) -> Result<(), Fail> {
    match v {
        Some(v) if v.is_empty() || v.starts_with('-') || v.contains(char::is_whitespace) => {
            Err(fail(
                ErrorCode::Invalid,
                format!("{name} {v:?} is not a valid name"),
            ))
        }
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn open_task(
    st: &State,
    me: &Me,
    to: &str,
    kind: TaskKind,
    title: String,
    instructions: String,
    write: bool,
    pr: Option<String>,
    branch: Option<String>,
    base_branch: Option<String>,
    focus: Option<String>,
    refs: Value,
) -> Result<TaskInfo, Fail> {
    for (name, v) in [
        ("pr", &pr),
        ("branch", &branch),
        ("base_branch", &base_branch),
    ] {
        check_ref(name, v.as_deref())?;
    }
    let (to_agent, to_kind, to_repo_id) = resolve_target(st, &me.id, me.repo_id, to)?;
    let unbound = to_agent.is_none();
    let task = st.store.insert_task(NewTask {
        thread_id: None,
        kind,
        requester: me.id.clone(),
        to: to.to_string(),
        to_kind,
        to_repo_id,
        title: title.clone(),
        instructions: instructions.clone(),
        write,
        pr,
        branch,
        base_branch,
        focus,
        hop: me.hop,
    })?;
    st.store.insert_message(NewMessage {
        thread_id: Some(task.thread_id),
        from: me.id.clone(),
        to_agent,
        to_kind,
        to_repo_id,
        msg_type: if kind == TaskKind::Review {
            MsgType::ReviewRequest
        } else {
            MsgType::Task
        },
        subject: Some(format!("T{}: {title}", task.id)),
        body: instructions,
        refs,
        task_id: Some(task.id),
        hop: me.hop,
    })?;
    if unbound && st.programs.contains(&to_kind) {
        super::launches::enqueue_task(st, &task, to_kind, to_repo_id)?;
    }
    Ok(task)
}

fn ensure_open(task: &TaskInfo) -> Result<(), Fail> {
    if task.status.is_terminal() {
        return Err(fail(
            ErrorCode::Invalid,
            format!("T{} is already {}", task.id, task.status),
        ));
    }
    Ok(())
}

/// Make sure `me` may work on `task`, binding it to `me` if it is still
/// unclaimed and addressed to `me` (or to my kind in my repo, unbound).
fn claim(st: &State, me: &Me, task: &TaskInfo) -> Result<(), Fail> {
    if let Some(a) = &task.assignee {
        return if *a == me.id {
            Ok(())
        } else {
            Err(fail(
                ErrorCode::Forbidden,
                format!("T{} is assigned to {a}", task.id),
            ))
        };
    }
    let opener = st.store.task_message(task.id)?;
    match &opener.to {
        Some(to) if *to == me.id => Ok(()),
        Some(to) => Err(fail(
            ErrorCode::Forbidden,
            format!("T{} was sent to {to}", task.id),
        )),
        None => {
            let (kind, repo_id) = st.store.agent_route(&me.id)?;
            let (_, want_kind, want_repo) =
                resolve_target(st, &task.requester, opener_repo(st, &opener)?, &task.to)?;
            if kind == want_kind && repo_id == want_repo {
                st.store.bind_message(opener.id, &me.id)?;
                Ok(())
            } else {
                Err(fail(
                    ErrorCode::Forbidden,
                    format!("T{} is not addressed to you", task.id),
                ))
            }
        }
    }
}

/// The repo the opener was sent from (for resolving a same-repo kind address).
fn opener_repo(st: &State, opener: &crate::model::Message) -> Result<i64, Fail> {
    Ok(st.store.agent_route(&opener.from)?.1)
}

/// Only the requester, the assignee, or the (pending) recipient may see a task.
fn visible_task(st: &State, me: &Me, id: i64) -> Result<TaskInfo, Fail> {
    let task = st.store.task(id)?;
    if task.requester == me.id || task.assignee.as_deref() == Some(me.id.as_str()) {
        return Ok(task);
    }
    let opener = st.store.task_message(id)?;
    let pending_for_me = match &opener.to {
        Some(to) => *to == me.id,
        None => {
            let (kind, repo_id) = st.store.agent_route(&me.id)?;
            resolve_target(st, &task.requester, opener_repo(st, &opener)?, &task.to)
                .map(|(_, k, r)| k == kind && r == repo_id)
                .unwrap_or(false)
        }
    };
    if pending_for_me {
        Ok(task)
    } else {
        Err(fail(ErrorCode::NotFound, format!("no task T{id}")))
    }
}

#[allow(clippy::too_many_arguments)]
fn notify(
    st: &State,
    me: &Me,
    task: &TaskInfo,
    to_agent: &str,
    msg_type: MsgType,
    status: TaskStatus,
    body: String,
    refs: Value,
) -> Result<(), Fail> {
    let (kind, repo_id) = st.store.agent_route(to_agent)?;
    insert_note(
        st,
        me,
        task,
        Some(to_agent.to_string()),
        kind,
        repo_id,
        msg_type,
        status,
        body,
        refs,
    )
}

#[allow(clippy::too_many_arguments)]
fn insert_note(
    st: &State,
    me: &Me,
    task: &TaskInfo,
    to_agent: Option<String>,
    to_kind: AgentKind,
    to_repo_id: i64,
    msg_type: MsgType,
    status: TaskStatus,
    body: String,
    refs: Value,
) -> Result<(), Fail> {
    st.store.insert_message(NewMessage {
        thread_id: Some(task.thread_id),
        from: me.id.clone(),
        to_agent,
        to_kind,
        to_repo_id,
        msg_type,
        subject: Some(format!("T{}: {status}", task.id)),
        body,
        refs,
        task_id: Some(task.id),
        hop: me.hop,
    })?;
    Ok(())
}

fn render_review(r: &ReviewResult) -> String {
    let mut s = format!("Verdict: {}\n\n{}\n", r.verdict, r.summary);
    if !r.findings.is_empty() {
        s.push_str("\nFindings:\n");
        for f in &r.findings {
            let loc = match f.line {
                Some(l) => format!("{}:{l}", f.file),
                None => f.file.clone(),
            };
            s.push_str(&format!("- [{}] {loc} — {}\n", f.severity, f.message));
        }
    }
    s
}
