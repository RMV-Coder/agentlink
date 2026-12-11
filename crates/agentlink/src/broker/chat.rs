//! Group chats (M3): creating them, posting, naming members (`@label`), the
//! loop cap, and the requests the page and the agents use.
//!
//! A chat is an M1 thread whose posts are `chat`-type messages; who must
//! answer a post is recorded as deliveries, which [`route`] moves on.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::handlers::{Conn, Fail, Reply, fail, me, to_value};
use super::registry::Turn;
use super::{Shared, State};
use crate::launch::workspace;
use crate::model::{
    AgentKind, ChatInfo, ChatMember, DeliveryStatus, LaunchInfo, LaunchMode, LaunchStatus, Message,
    RepoInfo, now_ms,
};
use crate::sessions::{self, SessionRoots};
use crate::store::NewLaunch;
use crate::wire::{ErrorCode, MAX_WAIT_MS, MemberSpec, Request};

/// AI-to-AI deliveries allowed per turn of the user's.
pub const CHAT_CAP: u32 = 4;
/// Longest a `ChatView` waits for a new post.
const VIEW_WAIT_MAX_MS: u64 = 25_000;
const TITLE_MAX: usize = 200;

#[derive(Debug, Clone)]
pub struct ChatCfg {
    /// An open session counts as idle this long after its turn ended.
    pub idle_after: Duration,
    pub roots: SessionRoots,
    /// For the chats' worktrees.
    pub home: crate::paths::Home,
}

const WINDOWS_CLAUDE: &str = "Claude can't edit in the background on Windows; open its window, or turn on allow_unsandboxed_write.";

/// Who a post is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sender {
    User,
    Agent(String),
    System,
}

/// The labels named in `body` (`@label`), in order of first appearance.
///
/// The `@` starts the text or follows a non-word character; the label runs
/// over letters, digits and `-`, and must be a whole label (case ignored).
pub fn mentions(body: &str, labels: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let chars: Vec<char> = body.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c != '@' {
            continue;
        }
        if i > 0 {
            let p = chars[i - 1];
            if p.is_alphanumeric() || p == '_' {
                continue;
            }
        }
        let token: String = chars[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == '-')
            .collect::<String>()
            .trim_end_matches('-')
            .to_ascii_lowercase();
        if let Some(l) = labels.iter().find(|l| l.to_ascii_lowercase() == token)
            && !out.contains(l)
        {
            out.push(l.clone());
        }
    }
    out
}

/// The tool session ID of a live or known agent.
pub(crate) fn agent_session(st: &State, agent_id: &str) -> Option<String> {
    st.registry
        .get(agent_id)
        .and_then(|l| l.session_id.clone())
        .or_else(|| st.store.agent(agent_id).ok()?.session_id)
}

fn member_by_session(st: &State, chat_id: i64, sid: &str) -> Result<Option<ChatMember>, Fail> {
    Ok(st
        .store
        .members(chat_id)?
        .into_iter()
        .find(|m| m.session_id == sid))
}

fn member_by_label(st: &State, chat_id: i64, label: &str) -> Result<ChatMember, Fail> {
    st.store
        .members(chat_id)?
        .into_iter()
        .find(|m| m.label.eq_ignore_ascii_case(label))
        .ok_or_else(|| {
            fail(
                ErrorCode::NotFound,
                format!("no member @{label} in chat {chat_id}"),
            )
        })
}

/// Whether agent `agent_id`'s session is a member of the chat on `thread_id`.
pub(crate) fn member_of_thread(st: &State, agent_id: &str, thread_id: i64) -> Result<bool, Fail> {
    let Some(chat) = st.store.chat_by_thread(thread_id)? else {
        return Ok(false);
    };
    let Some(sid) = agent_session(st, agent_id) else {
        return Ok(false);
    };
    Ok(member_by_session(st, chat.id, &sid)?.is_some())
}

/// The repo a session folder belongs to (registered if new).
fn repo_of(st: &State, cwd: &Path) -> Result<RepoInfo, Fail> {
    if let Some(r) = st.store.repo_for_path(cwd)? {
        return Ok(r);
    }
    st.store
        .ensure_repo(&crate::paths::repo_root_of(cwd))
        .map_err(|e| {
            fail(
                ErrorCode::Invalid,
                format!("session folder {}: {e}", cwd.display()),
            )
        })
}

fn find_session(st: &State, kind: AgentKind, sid: &str) -> Result<sessions::SessionMeta, Fail> {
    sessions::find(&st.chat.roots, kind, sid)
        .ok_or_else(|| fail(ErrorCode::Invalid, format!("no {kind} session {sid}")))
}

/// Start a chat with these sessions (the first one's repo is the chat's).
pub(crate) fn create(
    st: &State,
    title: &str,
    members: &[MemberSpec],
) -> Result<(ChatInfo, Vec<ChatMember>), Fail> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > TITLE_MAX {
        return Err(fail(
            ErrorCode::Invalid,
            format!("a chat title is 1 to {TITLE_MAX} characters"),
        ));
    }
    if members.is_empty() {
        return Err(fail(
            ErrorCode::Invalid,
            "a chat needs at least one session",
        ));
    }
    for (i, m) in members.iter().enumerate() {
        if members[..i].iter().any(|o| o.session_id == m.session_id) {
            return Err(fail(
                ErrorCode::Invalid,
                "a session can join a chat only once",
            ));
        }
    }
    let metas = members
        .iter()
        .map(|m| find_session(st, m.kind, &m.session_id))
        .collect::<Result<Vec<_>, _>>()?;
    let repos = metas
        .iter()
        .map(|m| repo_of(st, &m.cwd))
        .collect::<Result<Vec<_>, _>>()?;
    let chat = st.store.create_chat(title, repos[0].id)?;
    let mut out = Vec::new();
    for (meta, repo) in metas.iter().zip(&repos) {
        out.push(
            st.store
                .add_member(chat.id, meta.kind, &meta.session_id, repo.id, &meta.cwd)?,
        );
    }
    Ok((chat, out))
}

/// Record a post, and who it names. Returns the post and, for each named
/// member, `{label, state}`.
pub(crate) fn post(
    st: &State,
    chat_id: i64,
    from: &Sender,
    body: &str,
) -> Result<(Message, Vec<Value>), Fail> {
    let chat = st.store.chat(chat_id)?;
    if chat.closed {
        return Err(fail(
            ErrorCode::Invalid,
            format!("chat {chat_id} is closed"),
        ));
    }
    let members = st.store.members(chat_id)?;
    let sender_member = match from {
        Sender::Agent(id) => {
            let sid = agent_session(st, id).ok_or_else(|| {
                fail(
                    ErrorCode::Forbidden,
                    "agentlink doesn't know this session's ID yet; send any prompt in this window first",
                )
            })?;
            Some(
                members
                    .iter()
                    .find(|m| m.session_id == sid)
                    .cloned()
                    .ok_or_else(|| {
                        fail(
                            ErrorCode::Forbidden,
                            format!("you are not in group chat {chat_id}"),
                        )
                    })?,
            )
        }
        _ => None,
    };
    let msg = match (from, &sender_member) {
        (Sender::Agent(id), Some(m)) => st.store.insert_member_post(chat_id, id, &m.label, body)?,
        (Sender::User, _) => st.store.insert_post(chat_id, "you", body)?,
        _ => st.store.insert_post(chat_id, "system", body)?,
    };
    match from {
        Sender::System => return Ok((msg, Vec::new())),
        Sender::User => st.store.reset_ai_deliveries(chat_id)?,
        Sender::Agent(_) => {}
    }
    if let Some(m) = &sender_member {
        st.store.answer_deliveries(chat_id, m.id)?;
    }
    let by_ai = sender_member.is_some();
    let labels: Vec<String> = members.iter().map(|m| m.label.clone()).collect();
    let mut named = Vec::new();
    for label in mentions(body, &labels) {
        let Some(m) = members.iter().find(|m| m.label == label) else {
            continue;
        };
        if sender_member.as_ref().is_some_and(|s| s.id == m.id) {
            continue;
        }
        let mut status = DeliveryStatus::Pending;
        if by_ai && st.store.bump_ai_deliveries(chat_id)? > CHAT_CAP {
            status = DeliveryStatus::Capped;
            if st.store.set_capped_noted(chat_id)? {
                st.store.insert_post(
                    chat_id,
                    "system",
                    &format!("waiting for you ({CHAT_CAP} exchanges)"),
                )?;
            }
        }
        st.store
            .insert_delivery(chat_id, msg.id, m.id, by_ai, status)?;
        named.push((m.clone(), status));
    }
    route(st, Instant::now())?;
    let named = named
        .into_iter()
        .map(|(m, status)| {
            let state = if status == DeliveryStatus::Capped {
                "capped".to_string()
            } else {
                member_view(st, &m)["state"]
                    .as_str()
                    .unwrap_or("closed")
                    .to_string()
            };
            json!({ "label": m.label, "state": state })
        })
        .collect();
    Ok((msg, named))
}

/// Where a member is, for routing a delivery to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MemberState {
    /// Its window is in a turn (or hasn't said): the hook shows it.
    Busy(String),
    /// Its window ended a turn this long ago.
    Idle(String, Duration),
    /// A window of its kind in its repo hasn't said which session it is.
    MaybeOpen,
    /// A background turn (this launch) is queued or running for it.
    Working(i64),
    Closed,
    Gone,
}

pub(crate) fn member_state(st: &State, m: &ChatMember, now: Instant) -> MemberState {
    if m.gone {
        return MemberState::Gone;
    }
    let working = [LaunchStatus::Queued, LaunchStatus::Running]
        .into_iter()
        .filter_map(|s| st.store.launches_with_status(s).ok())
        .flatten()
        .find(|l| l.member_id == Some(m.id));
    if let Some(l) = working {
        return MemberState::Working(l.id);
    }
    if let Some((id, live)) = st
        .registry
        .iter()
        .find(|(_, l)| l.session_id.as_deref() == Some(m.session_id.as_str()))
    {
        return match live.turn {
            Turn::IdleSince(t) => MemberState::Idle(id.clone(), now.saturating_duration_since(t)),
            _ => MemberState::Busy(id.clone()),
        };
    }
    let maybe = st.registry.iter().any(|(_, l)| {
        !l.launched && l.kind == m.kind && l.repo_id == m.repo_id && l.session_id.is_none()
    });
    if maybe && !m.released {
        return MemberState::MaybeOpen;
    }
    MemberState::Closed
}

fn held_line(label: &str) -> String {
    format!(
        "{label} may be open in a window agentlink can't identify yet, so the message is held. \
         Send a prompt in that window, or release it from the page."
    )
}

/// Move waiting deliveries on: to a window's hook, to a background turn, or
/// leave them waiting (see `MemberState`).
pub(crate) fn route(st: &State, now: Instant) -> Result<(), Fail> {
    // Shown to nobody yet, and its window went away or its turn ended
    // without showing it: route it again (an idle window waits, then resumes).
    for d in st
        .store
        .deliveries_with_status(&[DeliveryStatus::Assigned])?
    {
        let busy = d
            .agent_id
            .as_deref()
            .and_then(|a| st.registry.get(a))
            .is_some_and(|l| !matches!(l.turn, super::registry::Turn::IdleSince(_)));
        if !d.pushed && !busy {
            st.store.set_delivery(
                d.id,
                DeliveryStatus::Pending,
                None,
                None,
                d.reason.as_deref(),
            )?;
        }
    }
    for d in st
        .store
        .deliveries_with_status(&[DeliveryStatus::Pending])?
    {
        let chat = st.store.chat(d.chat_id)?;
        if chat.closed {
            continue;
        }
        let m = st.store.member(d.member_id)?;
        match member_state(st, &m, now) {
            MemberState::Busy(a) => {
                st.store
                    .set_delivery(d.id, DeliveryStatus::Assigned, Some(&a), None, None)?;
            }
            MemberState::Idle(_, idle) if idle < st.chat.idle_after => {}
            MemberState::Idle(..) | MemberState::Closed => {
                let from = st.store.message(d.post_id)?.from;
                match enqueue_chat_launch(st, &chat, &m, &from) {
                    Ok(l) => st.store.set_delivery(
                        d.id,
                        DeliveryStatus::Launched,
                        None,
                        Some(l.id),
                        None,
                    )?,
                    Err(e) => st.store.set_delivery(
                        d.id,
                        DeliveryStatus::Failed,
                        None,
                        None,
                        Some(&e.1),
                    )?,
                }
            }
            MemberState::MaybeOpen => {
                let line = held_line(&m.label);
                if d.reason.as_deref() == Some(line.as_str()) {
                    continue;
                }
                // One Held post while the member has held deliveries.
                let already = st
                    .store
                    .deliveries_with_status(&[DeliveryStatus::Pending])?
                    .iter()
                    .any(|o| o.member_id == m.id && o.reason.as_deref() == Some(line.as_str()));
                st.store
                    .set_delivery(d.id, DeliveryStatus::Pending, None, None, Some(&line))?;
                if !already {
                    st.store.insert_post(chat.id, "system", &line)?;
                }
            }
            MemberState::Working(_) => {}
            MemberState::Gone => {
                st.store.set_delivery(
                    d.id,
                    DeliveryStatus::Failed,
                    None,
                    None,
                    Some("the session is gone"),
                )?;
            }
        }
    }
    Ok(())
}

/// Queue a background turn that resumes the member's session.
pub(crate) fn enqueue_chat_launch(
    st: &State,
    chat: &ChatInfo,
    m: &ChatMember,
    from: &str,
) -> Result<LaunchInfo, Fail> {
    if sessions::find(&st.chat.roots, m.kind, &m.session_id).is_none() {
        st.store.set_member_gone(m.id)?;
        st.store.insert_post(
            chat.id,
            "system",
            &format!("{}'s session is gone. Replace it from the page.", m.label),
        )?;
        return Err(fail(
            ErrorCode::Invalid,
            format!("{}'s session {} is gone", m.label, m.session_id),
        ));
    }
    let can_write =
        crate::config::sandbox_available(m.kind) || st.cfg.launch.allow_unsandboxed_write;
    let chat_wt = |wt: Option<PathBuf>| {
        (
            wt.unwrap_or_else(|| st.chat.home.chat_worktree_dir(chat.id)),
            chat.branch
                .clone()
                .unwrap_or_else(|| workspace::chat_branch(chat.id)),
        )
    };
    // The chat's worktree is made from the first writer's repo, which must
    // be a git repository.
    let folder = st.store.repo(m.repo_id)?.path;
    let in_git = chat.worktree.is_some() || folder.join(".git").exists();
    // A write turn edits the chat's worktree (made when it starts); a read
    // turn sees the chat's changes once there are any.
    let (mode, worktree) = if chat.may_edit && can_write && in_git {
        (LaunchMode::Write, Some(chat_wt(chat.worktree.clone())))
    } else {
        let why = if !can_write {
            WINDOWS_CLAUDE.to_string()
        } else {
            format!(
                "{} can't edit in the background: {} isn't in a git repository, so its turns are read-only.",
                m.label,
                folder.display()
            )
        };
        if chat.may_edit && !st.store.has_post(chat.id, "system", &why)? {
            st.store.insert_post(chat.id, "system", &why)?;
        }
        (
            LaunchMode::Read,
            chat.worktree.clone().map(|w| chat_wt(Some(w))),
        )
    };
    let workdir = worktree
        .as_ref()
        .map_or_else(|| m.workdir.clone(), |(w, _)| w.clone());
    let prompt = crate::launch::chat_prompt(
        chat.id,
        chat.thread_id,
        worktree.as_ref().map(|(w, b)| (w.as_path(), b.as_str())),
    );
    let (worktree, branch) = worktree.unzip();
    Ok(st.store.insert_launch(NewLaunch {
        task_id: None,
        thread_id: chat.thread_id,
        kind: m.kind,
        repo_id: m.repo_id,
        mode,
        hop: 0,
        prompt,
        resume_of: None,
        workdir: Some(workdir),
        worktree,
        branch,
        session_id: Some(m.session_id.clone()),
        requester: from.to_string(),
        chat_id: Some(chat.id),
        member_id: Some(m.id),
    })?)
}

/// A chat turn ended (`supervise`). Deliveries it didn't answer fail;
/// `why` is the error it exited with, `stat` its worktree's shortstat, when
/// it ran there.
pub(crate) fn launch_ended(
    st: &State,
    l: &LaunchInfo,
    log: Option<&Path>,
    why: Option<&str>,
    stat: Option<&str>,
) -> Result<(), Fail> {
    turn_over(st, l, Outcome::Ended { log, why }, stat)
}

/// A chat turn failed to start: its deliveries fail and the chat says why.
pub(crate) fn launch_failed(st: &State, l: &LaunchInfo, why: &str) -> Result<(), Fail> {
    turn_over(st, l, Outcome::NotStarted(why), None)
}

enum Outcome<'a> {
    NotStarted(&'a str),
    Ended {
        log: Option<&'a Path>,
        why: Option<&'a str>,
    },
}

fn turn_over(
    st: &State,
    l: &LaunchInfo,
    outcome: Outcome<'_>,
    stat: Option<&str>,
) -> Result<(), Fail> {
    let (Some(chat_id), Some(member_id)) = (l.chat_id, l.member_id) else {
        return Ok(());
    };
    let chat = st.store.chat(chat_id)?;
    let m = st.store.member(member_id)?;
    let unanswered: Vec<_> = st
        .store
        .deliveries_with_status(&[DeliveryStatus::Launched])?
        .into_iter()
        .filter(|d| d.launch_id == Some(l.id))
        .collect();
    let reason = match outcome {
        Outcome::NotStarted(_) => "couldn't start",
        Outcome::Ended { why: Some(_), .. } => "couldn't answer",
        Outcome::Ended { why: None, .. } => "finished without answering",
    };
    for d in &unanswered {
        st.store
            .set_delivery(d.id, DeliveryStatus::Failed, None, Some(l.id), Some(reason))?;
    }
    if !unanswered.is_empty() && !chat.closed {
        let note = match outcome {
            Outcome::NotStarted(why) => format!("{} couldn't start: {why}", m.label),
            Outcome::Ended { log, why } => {
                let path = log.map_or_else(|| "none".to_string(), |p| p.display().to_string());
                match why {
                    Some(why) => format!("{} couldn't answer: {why} (log: {path})", m.label),
                    None => format!("{} finished without answering (log: {path})", m.label),
                }
            }
        };
        st.store.insert_post(chat_id, "system", &note)?;
    }
    if let (Some(stat), Some(branch)) = (stat.filter(|s| !s.is_empty()), &chat.branch)
        && chat.last_stat.as_deref() != Some(stat)
    {
        st.store.set_last_stat(chat_id, stat)?;
        if !chat.closed {
            st.store.insert_post(
                chat_id,
                "system",
                &format!("{} changed {branch} ({stat})", m.label),
            )?;
        }
    }
    route(st, Instant::now())
}

/// The launcher queued a chat turn (with a new reason): say so in the chat.
pub(crate) fn launch_queued(st: &State, l: &LaunchInfo, reason: &str) -> Result<(), Fail> {
    let (Some(chat_id), Some(member_id)) = (l.chat_id, l.member_id) else {
        return Ok(());
    };
    let m = st.store.member(member_id)?;
    st.store.insert_post(
        chat_id,
        "system",
        &format!("{} is queued: {reason}", m.label),
    )?;
    Ok(())
}

/// A member as the page shows it.
pub(crate) fn member_view(st: &State, m: &ChatMember) -> Value {
    let (state, reason) = match member_state(st, m, Instant::now()) {
        MemberState::Busy(_) => ("open", None),
        MemberState::Idle(..) => ("idle", None),
        MemberState::MaybeOpen => ("held", Some(held_line(&m.label))),
        MemberState::Working(l) => ("working", st.store.launch(l).ok().and_then(|l| l.reason)),
        MemberState::Closed => ("closed", None),
        MemberState::Gone => ("gone", None),
    };
    json!({
        "id": m.id,
        "label": m.label,
        "kind": m.kind,
        "session_id": m.session_id,
        "workdir": m.workdir,
        "state": state,
        "reason": reason,
    })
}

fn chat_json(st: &State, chat: &ChatInfo) -> Result<Value, Fail> {
    let members: Vec<Value> = st
        .store
        .members(chat.id)?
        .iter()
        .map(|m| member_view(st, m))
        .collect();
    let mut v = to_value(chat)?;
    v["members"] = Value::Array(members);
    Ok(v)
}

/// Who is asking.
enum Caller {
    User,
    Agent { id: String, session: Option<String> },
}

fn caller(st: &State, conn: &Conn) -> Result<Caller, Fail> {
    if conn.user {
        return Ok(Caller::User);
    }
    let me = me(conn)?;
    let session = agent_session(st, &me.id);
    Ok(Caller::Agent { id: me.id, session })
}

fn user_only(conn: &Conn) -> Result<(), Fail> {
    if conn.user {
        Ok(())
    } else {
        Err(fail(
            ErrorCode::Forbidden,
            "only the user can do that (from agentlink chat)",
        ))
    }
}

/// The caller may see this chat: the user, or a member's agent.
fn may_see(st: &State, who: &Caller, chat_id: i64) -> Result<(), Fail> {
    match who {
        Caller::User => Ok(()),
        Caller::Agent {
            session: Some(sid), ..
        } if member_by_session(st, chat_id, sid)?.is_some() => Ok(()),
        Caller::Agent { .. } => Err(fail(
            ErrorCode::Forbidden,
            format!("you are not in group chat {chat_id}"),
        )),
    }
}

pub(crate) fn handle(shared: &Shared, conn: &mut Conn, req: Request) -> Reply {
    match req {
        Request::ChatOpen { ancestor_pids } => {
            let st = shared.lock();
            if st
                .registry
                .iter()
                .any(|(_, l)| ancestor_pids.contains(&l.parent_pid))
            {
                return Err(fail(
                    ErrorCode::Forbidden,
                    "agentlink chat can't be started from inside an agent session",
                ));
            }
            conn.user = true;
            Ok(json!({ "user": true }))
        }
        Request::ChatView {
            chat_id,
            after_id,
            wait_ms,
        } => view(shared, conn, chat_id, after_id, wait_ms),
        Request::WaitChat {
            chat_id,
            after_id,
            from_labels,
            timeout_ms,
        } => wait_chat(shared, conn, chat_id, after_id, &from_labels, timeout_ms),
        Request::ChatClose { chat_id } => {
            user_only(conn)?;
            let mut st = shared.lock();
            close(&mut st, chat_id)?;
            chat_json(&st, &st.store.chat(chat_id)?)
        }
        other => {
            let st = shared.lock();
            op(&st, conn, other)
        }
    }
}

fn op(st: &State, conn: &Conn, req: Request) -> Reply {
    match req {
        Request::ChatCreate { title, members } => {
            user_only(conn)?;
            let (chat, members) = create(st, &title, &members)?;
            route(st, Instant::now())?;
            let mut v = to_value(&chat)?;
            v["members"] = to_value(&members)?;
            Ok(v)
        }
        Request::ChatPost { chat_id, body } => {
            let from = match caller(st, conn)? {
                Caller::User => Sender::User,
                Caller::Agent { id, .. } => Sender::Agent(id),
            };
            let (m, named) = post(st, chat_id, &from, &body)?;
            Ok(json!({ "post": m, "named": named }))
        }
        Request::ChatList { include_closed } => {
            let chats = match caller(st, conn)? {
                Caller::User => st.store.list_chats(include_closed)?,
                Caller::Agent { session: None, .. } => Vec::new(),
                Caller::Agent {
                    session: Some(sid), ..
                } => st
                    .store
                    .member_for_session(&sid)?
                    .iter()
                    .map(|m| st.store.chat(m.chat_id))
                    .collect::<Result<_, _>>()?,
            };
            let list = chats
                .iter()
                .map(|c| chat_json(st, c))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(list))
        }
        Request::ChatSetEdit { chat_id, may_edit } => {
            user_only(conn)?;
            st.store.chat(chat_id)?;
            st.store.set_may_edit(chat_id, may_edit)?;
            chat_json(st, &st.store.chat(chat_id)?)
        }
        Request::ChatRelease { chat_id, label } => {
            user_only(conn)?;
            let m = member_by_label(st, chat_id, &label)?;
            st.store.release_member(m.id)?;
            route(st, Instant::now())?;
            chat_json(st, &st.store.chat(chat_id)?)
        }
        Request::ChatReplace {
            chat_id,
            label,
            session_id,
        } => {
            user_only(conn)?;
            let m = member_by_label(st, chat_id, &label)?;
            if member_by_session(st, chat_id, &session_id)?.is_some() {
                return Err(fail(
                    ErrorCode::Invalid,
                    "that session is already in this chat",
                ));
            }
            let meta = find_session(st, m.kind, &session_id)?;
            st.store
                .replace_member_session(m.id, &session_id, &meta.cwd)?;
            route(st, Instant::now())?;
            chat_json(st, &st.store.chat(chat_id)?)
        }
        Request::StartGroupChat { with, title } => start_group_chat(st, conn, &with, title),
        Request::ChatSessions => {
            user_only(conn)?;
            let skip = st.store.launched_session_ids()?;
            to_value(&sessions::recent(&st.chat.roots, 50, &skip))
        }
        _ => Err(fail(ErrorCode::Internal, "not a chat request")),
    }
}

/// Close a chat: its background turns stop, and its worktree is kept for
/// `keep_days` (the branch stays).
pub(crate) fn close(st: &mut State, chat_id: i64) -> Result<(), Fail> {
    for l in st.store.launches_with_status(LaunchStatus::Queued)? {
        if l.chat_id == Some(chat_id) {
            st.store.set_launch_ended(
                l.id,
                LaunchStatus::Killed,
                Some("the chat was closed"),
                None,
                None,
            )?;
        }
    }
    for l in st.store.launches_with_status(LaunchStatus::Running)? {
        if l.chat_id == Some(chat_id) {
            st.stopped.insert(l.id);
        }
    }
    let chat = st.store.chat(chat_id)?;
    let keep = chat.worktree.as_ref().map(|_| {
        let days = i64::try_from(st.cfg.launch.keep_days).unwrap_or(7);
        now_ms() + days * 24 * 3600 * 1000
    });
    st.store.close_chat(chat_id, keep)?;
    Ok(())
}

fn start_group_chat(st: &State, conn: &Conn, with: &str, title: Option<String>) -> Reply {
    let me = me(conn)?;
    let sid = agent_session(st, &me.id).ok_or_else(|| {
        fail(
            ErrorCode::Invalid,
            "agentlink doesn't know this session's ID yet; send any prompt in this window first",
        )
    })?;
    let other = match AgentKind::parse(&with.to_ascii_lowercase()) {
        Some(kind @ (AgentKind::Claude | AgentKind::Codex)) => {
            let skip = st.store.launched_session_ids()?;
            sessions::recent(&st.chat.roots, 50, &skip)
                .into_iter()
                .filter(|s| s.kind == kind && s.session_id != sid)
                .find(|s| {
                    st.store
                        .repo_for_path(&s.cwd)
                        .ok()
                        .flatten()
                        .is_some_and(|r| r.id == me.repo_id)
                })
                .ok_or_else(|| {
                    fail(
                        ErrorCode::NotFound,
                        format!(
                            "no recent {kind} session in this repo; pass its session ID instead"
                        ),
                    )
                })?
        }
        _ => [AgentKind::Claude, AgentKind::Codex]
            .into_iter()
            .find_map(|k| sessions::find(&st.chat.roots, k, with))
            .ok_or_else(|| fail(ErrorCode::NotFound, format!("no session {with}")))?,
    };
    let title = title.unwrap_or_else(|| format!("chat with {with}"));
    let specs = [
        MemberSpec {
            kind: me.kind,
            session_id: sid.clone(),
        },
        MemberSpec {
            kind: other.kind,
            session_id: other.session_id,
        },
    ];
    let (chat, members) = create(st, &title, &specs)?;
    // The caller learns about the chat from this reply, not from a hook.
    if let Some(m) = members.iter().find(|m| m.session_id == sid) {
        st.store.set_member_told(m.id)?;
    }
    route(st, Instant::now())?;
    Ok(json!({ "chat": chat, "members": st.store.members(chat.id)? }))
}

fn view(shared: &Shared, conn: &Conn, chat_id: i64, after_id: i64, wait_ms: u64) -> Reply {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(VIEW_WAIT_MAX_MS));
    let mut st = shared.lock();
    let who = caller(&st, conn)?;
    may_see(&st, &who, chat_id)?;
    loop {
        let posts = st.store.posts_after(chat_id, after_id, 500)?;
        let now = Instant::now();
        if !posts.is_empty() || now >= deadline || shared.is_shutting_down() {
            let chat = st.store.chat(chat_id)?;
            return Ok(json!({ "chat": chat_json(&st, &chat)?, "posts": posts }));
        }
        st = shared
            .cond
            .wait_timeout(st, deadline - now)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

fn wait_chat(
    shared: &Shared,
    conn: &Conn,
    chat_id: i64,
    after_id: i64,
    from_labels: &[String],
    timeout_ms: u64,
) -> Reply {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(MAX_WAIT_MS));
    let mut st = shared.lock();
    let who = caller(&st, conn)?;
    may_see(&st, &who, chat_id)?;
    let me = match &who {
        Caller::Agent { id, .. } => Some(id.clone()),
        Caller::User => None,
    };
    loop {
        // No labels: any other member's answer.
        let hit = st
            .store
            .posts_after(chat_id, after_id, 500)?
            .into_iter()
            .find(|p| {
                p.refs["label"].as_str().is_some_and(|l| {
                    if from_labels.is_empty() {
                        me.as_deref() != Some(p.from.as_str())
                    } else {
                        from_labels.iter().any(|f| f.eq_ignore_ascii_case(l))
                    }
                })
            });
        if let Some(p) = hit {
            return to_value(&p);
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
