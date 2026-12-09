//! Group chats (M3): creating them, posting, naming members (`@label`), the
//! loop cap, and the requests the page and the agents use.
//!
//! A chat is an M1 thread whose posts are `chat`-type messages; who must
//! answer a post is recorded as deliveries, which [`route`] moves on.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::handlers::{Conn, Fail, Reply, fail, me, to_value};
use super::{Shared, State};
use crate::model::{
    AgentKind, ChatInfo, ChatMember, DeliveryStatus, Message, RepoInfo, now_ms,
};
use crate::sessions::{self, SessionRoots};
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
}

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
        .ok_or_else(|| fail(ErrorCode::NotFound, format!("no member @{label} in chat {chat_id}")))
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
        .map_err(|e| fail(ErrorCode::Invalid, format!("session folder {}: {e}", cwd.display())))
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
        return Err(fail(ErrorCode::Invalid, format!("a chat title is 1 to {TITLE_MAX} characters")));
    }
    if members.is_empty() {
        return Err(fail(ErrorCode::Invalid, "a chat needs at least one session"));
    }
    for (i, m) in members.iter().enumerate() {
        if members[..i].iter().any(|o| o.session_id == m.session_id) {
            return Err(fail(ErrorCode::Invalid, "a session can join a chat only once"));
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
        return Err(fail(ErrorCode::Invalid, format!("chat {chat_id} is closed")));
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
                        fail(ErrorCode::Forbidden, format!("you are not in group chat {chat_id}"))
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
    route(st)?;
    let named = named
        .into_iter()
        .map(|(m, status)| {
            let state = if status == DeliveryStatus::Capped {
                "capped".to_string()
            } else {
                member_view(st, &m)["state"].as_str().unwrap_or("closed").to_string()
            };
            json!({ "label": m.label, "state": state })
        })
        .collect();
    Ok((msg, named))
}

/// Move waiting deliveries on (Task 5 fills this in).
pub(crate) fn route(_st: &State) -> Result<(), Fail> {
    Ok(())
}

/// A member as the page shows it.
pub(crate) fn member_view(_st: &State, m: &ChatMember) -> Value {
    json!({
        "id": m.id,
        "label": m.label,
        "kind": m.kind,
        "session_id": m.session_id,
        "workdir": m.workdir,
        "state": if m.gone { "gone" } else { "closed" },
        "reason": Value::Null,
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
        Caller::Agent { session: Some(sid), .. } if member_by_session(st, chat_id, sid)?.is_some() => {
            Ok(())
        }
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
            route(st)?;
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
                Caller::Agent { session: Some(sid), .. } => st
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
            route(st)?;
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
                return Err(fail(ErrorCode::Invalid, "that session is already in this chat"));
            }
            let meta = find_session(st, m.kind, &session_id)?;
            st.store
                .replace_member_session(m.id, &session_id, &meta.cwd)?;
            route(st)?;
            chat_json(st, &st.store.chat(chat_id)?)
        }
        Request::ChatClose { chat_id } => {
            user_only(conn)?;
            close(st, chat_id)?;
            chat_json(st, &st.store.chat(chat_id)?)
        }
        Request::StartGroupChat { with, title } => start_group_chat(st, conn, &with, title),
        _ => Err(fail(ErrorCode::Internal, "not a chat request")),
    }
}

/// Close a chat; its worktree is kept for `keep_days`.
pub(crate) fn close(st: &State, chat_id: i64) -> Result<(), Fail> {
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
                        format!("no recent {kind} session in this repo; pass its session ID instead"),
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
    route(st)?;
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
    loop {
        let hit = st
            .store
            .posts_after(chat_id, after_id, 500)?
            .into_iter()
            .find(|p| {
                p.refs["label"]
                    .as_str()
                    .is_some_and(|l| from_labels.iter().any(|f| f.eq_ignore_ascii_case(l)))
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
