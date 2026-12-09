//! Request dispatch: one function per broker operation.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use super::{Shared, State};
use crate::hooks::{HookEvent, MAX_STOP_PUSHES};
use crate::model::{AgentInfo, AgentKind, MsgType, Origin};
use crate::store::{NewMessage, StoreError};
use crate::wire::{ErrorCode, MAX_WAIT_MS, Request, Response};

/// Per-connection state.
#[derive(Debug)]
pub struct Conn {
    pub id: u64,
    /// Set by `Register`.
    pub agent: Option<Me>,
}

/// The agent a connection registered as.
#[derive(Debug, Clone)]
pub struct Me {
    pub id: String,
    pub kind: AgentKind,
    pub repo_id: i64,
    /// Hop count for anything this agent causes (0 for live sessions).
    pub hop: u32,
}

impl Conn {
    pub fn new(id: u64) -> Conn {
        Conn { id, agent: None }
    }
}

pub(crate) type Fail = (ErrorCode, String);
pub(crate) type Reply = Result<Value, Fail>;

pub(crate) fn fail(code: ErrorCode, msg: impl Into<String>) -> Fail {
    (code, msg.into())
}

impl From<StoreError> for Fail {
    fn from(e: StoreError) -> Fail {
        match e {
            StoreError::NotFound => fail(ErrorCode::NotFound, "not found"),
            StoreError::BodyTooLarge => {
                fail(ErrorCode::BodyTooLarge, "message body exceeds 64 KiB")
            }
            StoreError::Sqlite(rusqlite::Error::SqliteFailure(f, _))
                if f.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                fail(
                    ErrorCode::NotFound,
                    "referenced thread or task does not exist",
                )
            }
            e => fail(ErrorCode::Internal, e.to_string()),
        }
    }
}

pub(crate) fn to_value<T: Serialize>(v: &T) -> Reply {
    serde_json::to_value(v).map_err(|e| fail(ErrorCode::Internal, e.to_string()))
}

fn me(conn: &Conn) -> Result<Me, Fail> {
    conn.agent.clone().ok_or_else(|| {
        fail(
            ErrorCode::NotRegistered,
            "this connection has not registered an agent",
        )
    })
}

pub fn handle(shared: &Shared, conn: &mut Conn, req: Request) -> Response {
    let r = dispatch(shared, conn, req);
    match r {
        Ok(data) => Response::Ok { data },
        Err((code, message)) => Response::Err { code, message },
    }
}

fn dispatch(shared: &Shared, conn: &mut Conn, req: Request) -> Reply {
    match req {
        Request::Ping => Ok(json!({ "pong": true, "version": env!("CARGO_PKG_VERSION") })),
        Request::Shutdown => {
            shared.request_shutdown();
            Ok(json!({ "shutting_down": true }))
        }
        Request::Register {
            kind,
            repo_path,
            parent_pid,
            origin,
            launch_id,
            previous_id,
        } => register(
            shared,
            conn,
            kind,
            &repo_path,
            parent_pid,
            origin,
            launch_id,
            previous_id.as_deref(),
        ),
        Request::HookPoll {
            ancestor_pids,
            cwd,
            event,
            tool,
            mark_pushed,
        } => hook_poll(
            &mut shared.lock(),
            &ancestor_pids,
            &cwd,
            event,
            tool,
            mark_pushed,
        ),
        Request::Log { thread_id, limit } => {
            let st = shared.lock();
            match thread_id {
                Some(t) => to_value(&st.store.thread(t)?),
                None => to_value(&st.store.recent_messages(limit.min(1000))?),
            }
        }
        Request::Tail { after_id, limit } => to_value(
            &shared
                .lock()
                .store
                .messages_after(after_id, limit.min(1000))?,
        ),
        Request::Ps => {
            let st = shared.lock();
            let mut active = st
                .store
                .launches_with_status(crate::model::LaunchStatus::Running)?;
            active.extend(
                st.store
                    .launches_with_status(crate::model::LaunchStatus::Queued)?,
            );
            active.sort_by_key(|l| l.id);
            Ok(json!({
                "agents": st.store.online_agents()?,
                "open_tasks": st.store.open_tasks()?,
                "paused": st.store.get_flag("paused")?,
                "launches": active,
                "kept": st.store.kept_launches(crate::model::now_ms())?,
            }))
        }
        Request::ReposList => to_value(&shared.lock().store.list_repos()?),
        Request::ReposAdd { path } => {
            let st = shared.lock();
            let repo = st
                .store
                .ensure_repo(&path)
                .map_err(|e| fail(ErrorCode::Invalid, format!("{}: {e}", path.display())))?;
            to_value(&repo)
        }
        Request::ReposRm { name } => {
            shared.lock().store.remove_repo(&name)?;
            Ok(json!({ "removed": name }))
        }
        Request::ReposSet { name, network } => {
            to_value(&shared.lock().store.set_repo_network(&name, network)?)
        }
        Request::Kill { task_id } => to_value(&super::launches::kill(shared, task_id)?),
        Request::Gc => super::launches::gc(shared),
        Request::SetPaused { paused } => {
            shared.lock().store.set_flag("paused", paused)?;
            Ok(json!({ "paused": paused }))
        }
        Request::Wait {
            timeout_ms,
            thread_id,
            from,
        } => wait(shared, &me(conn)?, timeout_ms, thread_id, from.as_deref()),
        other => {
            let me = me(conn)?;
            let mut st = shared.lock();
            st.registry.touch(&me.id);
            let r = registered_op(&mut st, &me, other);
            drop(st);
            shared.cond.notify_all();
            r
        }
    }
}

/// Operations that need a registered agent and only the state lock.
fn registered_op(st: &mut State, me: &Me, req: Request) -> Reply {
    match req {
        Request::Whoami => to_value(&st.store.agent(&me.id)?),
        Request::ListAgents => {
            let agents = st.store.online_agents()?;
            Ok(json!({ "agents": agents, "launchable": st.programs }))
        }
        Request::Send {
            to,
            body,
            subject,
            thread_id,
            wake,
        } => {
            if let Some(t) = thread_id
                && !st.store.in_thread(t, &me.id)?
            {
                return Err(fail(
                    ErrorCode::Forbidden,
                    format!("you are not part of thread {t}"),
                ));
            }
            let (to_agent, to_kind, to_repo_id) = resolve_target(st, &me.id, me.repo_id, &to)?;
            let m = st.store.insert_message(NewMessage {
                thread_id,
                from: me.id.clone(),
                to_agent: to_agent.clone(),
                to_kind,
                to_repo_id,
                msg_type: MsgType::Message,
                subject,
                body,
                refs: json!({}),
                task_id: None,
                hop: me.hop,
            })?;
            let resumed = thread_id.is_some()
                && super::launches::maybe_resume(st, &me.id, me.hop, &m, to_kind, to_repo_id)?;
            if wake && !resumed && to_agent.is_none() && st.programs.contains(&to_kind) {
                super::launches::enqueue_wake(
                    st,
                    &me.id,
                    me.hop,
                    m.thread_id,
                    to_kind,
                    to_repo_id,
                )?;
            }
            Ok(json!({ "message_id": m.id, "thread_id": m.thread_id, "delivered_to": to_agent }))
        }
        Request::Inbox { unread_only, limit } => {
            to_value(&st.store.inbox(&me.id, unread_only, limit.min(200))?)
        }
        Request::ReadMessage { id } => to_value(&st.store.read_message(id, &me.id)?),
        Request::ReadThread { thread_id } => {
            let msgs = st.store.thread(thread_id)?;
            let mine = msgs
                .iter()
                .any(|m| m.from == me.id || m.to.as_deref() == Some(&me.id));
            if !mine {
                return Err(fail(ErrorCode::NotFound, "no such thread"));
            }
            st.store.mark_thread_read(thread_id, &me.id)?;
            to_value(&st.store.thread(thread_id)?)
        }
        Request::Reply { message_id, body } => {
            let orig = st.store.read_message(message_id, &me.id)?;
            let other = if orig.to.as_deref() == Some(me.id.as_str()) {
                orig.from.clone()
            } else {
                orig.to
                    .clone()
                    .ok_or_else(|| fail(ErrorCode::Invalid, "that message has no recipient yet"))?
            };
            let (to_kind, to_repo_id) = st.store.agent_route(&other)?;
            let m = st.store.insert_message(NewMessage {
                thread_id: Some(orig.thread_id),
                from: me.id.clone(),
                to_agent: Some(other),
                to_kind,
                to_repo_id,
                msg_type: MsgType::Message,
                subject: orig.subject.clone(),
                body,
                refs: json!({}),
                task_id: orig.task_id,
                hop: me.hop,
            })?;
            super::launches::maybe_resume(st, &me.id, me.hop, &m, to_kind, to_repo_id)?;
            Ok(json!({ "message_id": m.id, "thread_id": m.thread_id }))
        }
        other => super::tasks::task_op(st, me, other),
    }
}

/// Resolve an address to `(bound agent, kind, repo id)`:
/// `"codex"` (same repo), `"codex@repo"` (a known repo) or an agent id.
/// Kind addresses never resolve to `sender` itself.
pub(crate) fn resolve_target(
    st: &State,
    sender: &str,
    sender_repo_id: i64,
    to: &str,
) -> Result<(Option<String>, AgentKind, i64), Fail> {
    if to.contains('#') {
        let (kind, repo_id) = st
            .store
            .agent_route(to)
            .map_err(|_| fail(ErrorCode::UnknownTarget, format!("no agent called {to}")))?;
        return Ok((Some(to.to_string()), kind, repo_id));
    }
    let (kind_s, repo) = match to.split_once('@') {
        Some((k, r)) => (k, Some(r)),
        None => (to, None),
    };
    let kind = AgentKind::parse(kind_s)
        .filter(|k| *k != AgentKind::Other)
        .ok_or_else(|| {
            fail(
                ErrorCode::UnknownTarget,
                format!("unknown agent kind {kind_s:?} (use claude or codex)"),
            )
        })?;
    let repo_id = match repo {
        None => sender_repo_id,
        Some(name) => {
            st.store
                .repo_by_name(name)?
                .ok_or_else(|| {
                    fail(
                        ErrorCode::UnknownRepo,
                        format!("{name:?} is not a known repo"),
                    )
                })?
                .id
        }
    };
    Ok((st.registry.live(kind, repo_id, sender), kind, repo_id))
}

#[allow(clippy::too_many_arguments)]
fn register(
    shared: &Shared,
    conn: &mut Conn,
    kind: AgentKind,
    repo_path: &Path,
    parent_pid: u32,
    origin: Origin,
    launch_id: Option<i64>,
    previous_id: Option<&str>,
) -> Reply {
    let mut st = shared.lock();
    if let Some(me) = &conn.agent {
        return to_value(&st.store.agent(&me.id)?);
    }
    // A launched agent belongs to its launch's repo, wherever it started.
    let launch = match launch_id {
        Some(id) => Some(
            st.store
                .launch(id)
                .map_err(|_| fail(ErrorCode::NotFound, format!("no launch L{id}")))?,
        ),
        None => None,
    };
    let task_launch = launch.as_ref().and_then(|l| l.task_id);
    let (repo, hop, origin) = match &launch {
        Some(l) => (st.store.repo(l.repo_id)?, l.hop, Origin::Launched),
        None => {
            let repo = st.store.ensure_repo(repo_path).map_err(|e| {
                fail(
                    ErrorCode::Invalid,
                    format!("repo path {}: {e}", repo_path.display()),
                )
            })?;
            (repo, 0, origin)
        }
    };
    // After a reconnect, the session keeps its id (and so its mail and tasks)
    // unless another live connection holds it.
    // A resumed launch continues its session, so it keeps that agent's id too.
    let resumed_id = match launch.as_ref().and_then(|l| l.resume_of) {
        Some(prev) => st.store.launch(prev)?.agent_id,
        None => None,
    };
    let reused = match previous_id.or(resumed_id.as_deref()) {
        Some(prev) if st.registry.get(prev).is_none() => {
            st.store.reuse_agent(prev, kind, repo.id, parent_pid)?
        }
        _ => None,
    };
    let agent: AgentInfo = match reused {
        Some(a) => a,
        None => {
            let a = st.store.create_agent(kind, repo.id, origin, parent_pid)?;
            if task_launch.is_none() {
                st.store.rebind_from_offline(&a, repo.id)?;
            }
            a
        }
    };
    st.registry.bind(
        &agent.id,
        conn.id,
        kind,
        repo.id,
        parent_pid,
        launch.is_some(),
    );
    if let Some(l) = &launch {
        st.store.set_launch_agent(l.id, &agent.id)?;
        if let Some(t) = l.task_id {
            let task = st.store.task(t)?;
            if task.status == crate::model::TaskStatus::Open && task.assignee.is_none() {
                let opener = st.store.task_message(t)?;
                st.store
                    .rebind_task_mail(opener.id, task.thread_id, &agent, repo.id)?;
            }
        }
    }
    // A task launch takes only its task's mail; others take what is waiting.
    if task_launch.is_none() {
        st.store.bind_unassigned(&agent, repo.id)?;
    }
    conn.agent = Some(Me {
        id: agent.id.clone(),
        kind,
        repo_id: repo.id,
        hop,
    });
    drop(st);
    shared.cond.notify_all();
    to_value(&agent)
}

fn wait(
    shared: &Shared,
    me: &Me,
    timeout_ms: u64,
    thread_id: Option<i64>,
    from: Option<&str>,
) -> Reply {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(MAX_WAIT_MS));
    let mut st = shared.lock();
    st.registry.touch(&me.id);
    loop {
        if let Some(m) = st.store.next_unsurfaced(&me.id, thread_id, from)? {
            st.store.mark_surfaced(m.id)?;
            return to_value(&m);
        }
        let now = Instant::now();
        if now >= deadline || shared.is_shutting_down() {
            return Ok(Value::Null);
        }
        st = shared
            .cond
            .wait_timeout(st, deadline - now)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

fn hook_poll(
    st: &mut State,
    ancestors: &[u32],
    cwd: &Path,
    event: HookEvent,
    tool: Option<AgentKind>,
    mark_pushed: bool,
) -> Reply {
    let paused = st.store.get_flag("paused")?;
    let agent = st.registry.by_ancestors(ancestors, tool).or_else(|| {
        let kind = tool?;
        let repo = st.store.repo_for_path(cwd).ok()??;
        st.registry.sole(kind, repo.id)
    });
    let Some(agent) = agent else {
        return Ok(json!({ "agent_id": null, "mail": [], "paused": paused }));
    };
    let mut mail = Vec::new();
    if !paused {
        match event {
            HookEvent::Stop => {
                let pushes = st.registry.get(&agent).map_or(0, |l| l.stop_pushes);
                if pushes < MAX_STOP_PUSHES {
                    mail = st.store.unpushed(&agent)?;
                    if mark_pushed && !mail.is_empty() {
                        let ids: Vec<i64> = mail.iter().map(|m| m.id).collect();
                        st.store.mark_pushed(&ids)?;
                        if let Some(l) = st.registry.get_mut(&agent) {
                            l.stop_pushes += 1;
                        }
                    }
                }
            }
            HookEvent::PromptSubmit | HookEvent::SessionStart => {
                if event == HookEvent::PromptSubmit
                    && let Some(l) = st.registry.get_mut(&agent)
                {
                    l.stop_pushes = 0;
                }
                mail = st.store.inbox(&agent, true, 200)?;
            }
        }
    }
    Ok(json!({ "agent_id": agent, "mail": mail, "paused": paused }))
}

/// Called once when a connection closes: the agent goes offline.
pub fn disconnect(shared: &Shared, conn: &Conn) {
    let mut st = shared.lock();
    if let Some(id) = st.registry.unbind_conn(conn.id) {
        let _ = st.store.set_online(&id, false);
    }
}
