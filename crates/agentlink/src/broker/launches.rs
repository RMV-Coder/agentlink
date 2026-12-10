//! Headless launches inside the broker (spec §7.2, §7.3, §7.5): the queue,
//! the tick that admits and starts launches, and one supervisor thread per
//! running process.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::handlers::Fail;
use super::{Shared, State};
use crate::config::Profile;
use crate::launch::command::{CmdCtx, build, new_session_id};
use crate::launch::spawn::{Child, Spawner};
use crate::launch::workspace::remove_worktree;
use crate::launch::workspace::{Prepared, prepare};
use crate::launch::{Admit, admit, codex_session_id, resume_prompt, task_prompt, wake_prompt};
use crate::model::{
    AgentKind, LaunchInfo, LaunchMode, LaunchStatus, MsgType, RepoInfo, TaskInfo, TaskKind,
    TaskStatus, now_ms,
};
use crate::runner::CommandRunner;
use crate::store::{NewLaunch, NewMessage};

/// Sender of the broker's own status notes.
pub const BROKER: &str = "agentlink";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const LOG_TAIL: usize = 2000;

/// The launch machinery the broker carries (from `BrokerOpts`).
pub struct Runtime {
    pub spawner: Arc<dyn Spawner>,
    pub git: Arc<dyn CommandRunner + Send + Sync>,
    pub gh: Arc<dyn CommandRunner + Send + Sync>,
    pub tick: Duration,
}

fn profile(st: &State, mode: LaunchMode) -> Profile {
    let p = &st.cfg.profiles;
    match mode {
        LaunchMode::Review => p.review.clone(),
        LaunchMode::Write => p.write.clone(),
        LaunchMode::Read => p.read.clone(),
    }
}

/// A status (or result) note from the broker to `to_agent`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn note(
    st: &State,
    to_agent: &str,
    thread_id: i64,
    task_id: Option<i64>,
    msg_type: MsgType,
    subject: String,
    body: String,
    refs: serde_json::Value,
) {
    let Ok((kind, repo_id)) = st.store.agent_route(to_agent) else {
        return;
    };
    let r = st.store.insert_message(NewMessage {
        thread_id: Some(thread_id),
        from: BROKER.into(),
        to_agent: Some(to_agent.to_string()),
        to_kind: kind,
        to_repo_id: repo_id,
        msg_type,
        subject: Some(subject),
        body,
        refs,
        task_id,
        hop: 0,
    });
    if let Err(e) = r {
        eprintln!("agentlink broker: could not send a note to {to_agent}: {e}");
    }
}

/// Queue a launch for a task nobody live can take. Refused past `max_hop`.
pub(crate) fn enqueue_task(
    st: &State,
    task: &TaskInfo,
    kind: AgentKind,
    repo_id: i64,
) -> Result<Option<LaunchInfo>, Fail> {
    let hop = task.hop + 1;
    let max_hop = st.cfg.launch.max_hop;
    if hop > max_hop {
        note(
            st,
            &task.requester,
            task.thread_id,
            Some(task.id),
            MsgType::Status,
            format!("T{}: not launched", task.id),
            format!(
                "T{} was not launched: hop limit ({max_hop}) reached",
                task.id
            ),
            json!({}),
        );
        return Ok(None);
    }
    let mode = if task.kind == TaskKind::Review {
        LaunchMode::Review
    } else if task.write {
        LaunchMode::Write
    } else {
        LaunchMode::Read
    };
    Ok(Some(st.store.insert_launch(NewLaunch {
        task_id: Some(task.id),
        thread_id: task.thread_id,
        kind,
        repo_id,
        mode,
        hop,
        prompt: task_prompt(task.id, &task.requester),
        resume_of: None,
        workdir: None,
        worktree: None,
        branch: None,
        session_id: None,
        requester: task.requester.clone(),
        chat_id: None,
        member_id: None,
    })?))
}

/// Queue a read-only launch to answer a `wake` message to an offline kind.
pub(crate) fn enqueue_wake(
    st: &State,
    from: &str,
    from_hop: u32,
    thread_id: i64,
    kind: AgentKind,
    repo_id: i64,
) -> Result<(), Fail> {
    let hop = from_hop + 1;
    let max_hop = st.cfg.launch.max_hop;
    if hop > max_hop {
        note(
            st,
            from,
            thread_id,
            None,
            MsgType::Status,
            format!("{kind}: not launched"),
            format!("{kind} was not launched: hop limit ({max_hop}) reached"),
            json!({}),
        );
        return Ok(());
    }
    // One waiting launch of a kind per repo reads all of its mail.
    let already = st
        .store
        .launches_with_status(LaunchStatus::Queued)?
        .into_iter()
        .chain(st.store.launches_with_status(LaunchStatus::Running)?)
        .any(|l| {
            l.task_id.is_none() && l.chat_id.is_none() && l.kind == kind && l.repo_id == repo_id
        });
    if !already {
        st.store.insert_launch(NewLaunch {
            task_id: None,
            thread_id,
            kind,
            repo_id,
            mode: LaunchMode::Read,
            hop,
            prompt: wake_prompt(from),
            resume_of: None,
            workdir: None,
            worktree: None,
            branch: None,
            session_id: None,
            requester: from.to_string(),
            chat_id: None,
            member_id: None,
        })?;
    }
    Ok(())
}

fn log_tail(log: Option<&Path>) -> String {
    let Some(text) = log.and_then(|p| std::fs::read(p).ok()) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&text);
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(LOG_TAIL)..]
        .iter()
        .collect()
}

/// Fail a task its launch couldn't finish, and tell the requester.
pub(crate) fn fail_task(st: &State, task_id: i64, why: &str, log: Option<&Path>) {
    let Ok(task) = st.store.task(task_id) else {
        return;
    };
    if task.status.is_terminal() {
        return;
    }
    let result = json!({ "error": why, "log_tail": log_tail(log) });
    if let Err(e) = st
        .store
        .set_task_result(task_id, TaskStatus::Failed, result.clone())
    {
        eprintln!("agentlink broker: could not fail T{task_id}: {e}");
        return;
    }
    note(
        st,
        &task.requester,
        task.thread_id,
        Some(task_id),
        MsgType::Result,
        format!("T{task_id}: failed"),
        format!("T{task_id} failed: {why}"),
        json!({ "result": result }),
    );
}

fn fail_launch(shared: &Shared, l: &LaunchInfo, why: &str, log: Option<&Path>) {
    let st = shared.lock();
    if let Err(e) = st
        .store
        .set_launch_ended(l.id, LaunchStatus::Failed, Some(why), None, None)
    {
        eprintln!("agentlink broker: launch L{}: {e}", l.id);
    }
    if let Some(t) = l.task_id {
        fail_task(&st, t, why, log);
    }
    if let Err(e) = super::chat::launch_failed(&st, l, why) {
        eprintln!("agentlink broker: launch L{}: {}", l.id, e.1);
    }
    drop(st);
    shared.cond.notify_all();
}

/// A chat's write turn edits the chat's worktree: make it the first time.
/// Returns the chat's branch for a turn that runs in the worktree.
fn ensure_chat_worktree(
    shared: &Shared,
    l: &LaunchInfo,
    repo: &RepoInfo,
) -> anyhow::Result<Option<String>> {
    let (Some(chat_id), Some(_)) = (l.chat_id, &l.worktree) else {
        return Ok(None);
    };
    let chat = shared.lock().store.chat(chat_id)?;
    if chat.worktree.is_some() {
        return Ok(chat.branch);
    }
    let (wt, branch, base) = crate::launch::workspace::prepare_chat(
        chat_id,
        repo,
        &shared.home,
        shared.rt.git.as_ref(),
    )?;
    shared
        .lock()
        .store
        .set_chat_worktree(chat_id, &wt, &branch, &base)?;
    Ok(Some(branch))
}

/// What a chat turn that ran in the chat's worktree changed there. The
/// turn's edits are committed to the chat's branch first.
fn chat_stat(shared: &Shared, l: &LaunchInfo) -> Option<String> {
    let chat_id = l.chat_id?;
    let (chat, label) = {
        let st = shared.lock();
        let label = l
            .member_id
            .and_then(|m| st.store.member(m).ok())
            .map_or_else(|| l.kind.as_str().to_string(), |m| m.label);
        (st.store.chat(chat_id).ok()?, label)
    };
    let (wt, base) = (chat.worktree?, chat.base_commit?);
    if l.workdir.as_deref() != Some(wt.as_path()) {
        return None;
    }
    let msg = format!("agentlink: {label}'s turn in group chat C{chat_id}");
    if let Err(e) = crate::launch::workspace::commit_chat(&wt, &msg, shared.rt.git.as_ref()) {
        eprintln!("agentlink broker: chat {chat_id}: commit: {e:#}");
    }
    match crate::launch::workspace::chat_shortstat(&wt, &base, shared.rt.git.as_ref()) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("agentlink broker: chat {chat_id}: {e:#}");
            None
        }
    }
}

/// After a broker restart: launches that were running are failed, and so are their tasks.
pub(crate) fn recover(st: &State) {
    let keep = i64::try_from(st.cfg.launch.keep_days).unwrap_or(0) * DAY_MS;
    match st.store.fail_running_on_open(Some(now_ms() + keep)) {
        Ok(failed) => {
            for l in failed {
                if let Some(t) = l.task_id {
                    fail_task(st, t, "broker restarted", l.log_path.as_deref());
                }
            }
        }
        Err(e) => eprintln!("agentlink broker: recovering launches: {e}"),
    }
}

/// One pass: hand stale tasks over, then admit and start queued launches.
pub fn tick(shared: &Arc<Shared>) {
    let to_start = {
        let mut st = shared.lock();
        if st.cfg_error.is_some() {
            reload_config(&mut st, &shared.home);
        }
        grace_fallback(&st);
        if let Err(e) = super::chat::route(&st, Instant::now()) {
            eprintln!("agentlink broker: group chats: {}", e.1);
        }
        match admit_queued(&st) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("agentlink broker: launch queue: {e}");
                Vec::new()
            }
        }
    };
    shared.cond.notify_all();
    // Each on its own thread: a slow `gh` or `git fetch` holds up only its launch.
    for l in to_start {
        let s = Arc::clone(shared);
        std::thread::spawn(move || start(&s, &l));
    }
}

/// While agentlink.toml is invalid, pick it up again once it is fixed.
fn reload_config(st: &mut State, home: &crate::paths::Home) {
    if let Ok(mut cfg) = crate::config::Config::load(home) {
        if let Some(l) = &st.limits_override {
            cfg.launch = l.clone();
        }
        st.cfg = cfg;
        st.cfg_error = None;
    }
}

/// A queued task launch is moot once someone has the task, or it has ended.
fn task_taken(st: &State, l: &LaunchInfo) -> crate::store::Result<Option<String>> {
    let Some(t) = l.task_id else {
        return Ok(None);
    };
    if l.resume_of.is_some() {
        return Ok(None);
    }
    let task = st.store.task(t)?;
    Ok(match (&task.assignee, task.status) {
        (Some(a), _) => Some(format!("not started: T{t} was taken by {a}")),
        (None, s) if s != TaskStatus::Open => Some(format!("not started: T{t} is {s}")),
        _ => None,
    })
}

fn admit_queued(st: &State) -> crate::store::Result<Vec<LaunchInfo>> {
    let limits = &st.cfg.launch;
    let paused = st.store.get_flag("paused")?;
    let mut running = st.store.launches_with_status(LaunchStatus::Running)?;
    let mut starts = st.store.starts_since(now_ms() - 60 * 60 * 1000)?;
    let mut to_start = Vec::new();
    for l in st.store.launches_with_status(LaunchStatus::Queued)? {
        if let Some(why) = task_taken(st, &l)? {
            st.store
                .set_launch_ended(l.id, LaunchStatus::Killed, Some(&why), None, None)?;
            continue;
        }
        let verdict = match &st.cfg_error {
            Some(e) => Admit::Queue(format!(
                "agentlink.toml is invalid, so launches wait until it is fixed: {e}"
            )),
            None => admit(&l, limits, paused, &running, starts),
        };
        match verdict {
            Admit::Start => {
                if !st.store.mark_launch_started(l.id)? {
                    continue;
                }
                let mut started = l.clone();
                started.status = LaunchStatus::Running;
                running.push(started);
                starts += 1;
                to_start.push(l);
            }
            Admit::Queue(reason) => {
                if l.reason.as_deref() != Some(reason.as_str()) {
                    st.store.set_launch_queued(l.id, &reason)?;
                    if l.chat_id.is_some() {
                        if let Err(e) = super::chat::launch_queued(st, &l, &reason) {
                            eprintln!("agentlink broker: launch L{}: {}", l.id, e.1);
                        }
                        continue;
                    }
                    let (subject, body) = match l.task_id {
                        Some(t) => (format!("T{t}: queued"), format!("T{t} is queued: {reason}")),
                        None => (
                            format!("{}: queued", l.kind),
                            format!("Launching {} is queued: {reason}", l.kind),
                        ),
                    };
                    note(
                        st,
                        &l.requester,
                        l.thread_id,
                        l.task_id,
                        MsgType::Status,
                        subject,
                        body,
                        json!({ "launch": l.id }),
                    );
                }
            }
        }
    }
    Ok(to_start)
}

/// Spec §7.2: a task a live session hasn't claimed within `grace_min` goes to a launch.
fn grace_fallback(st: &State) {
    let grace = st.cfg.launch.grace_min;
    let Ok(open) = st.store.open_tasks() else {
        return;
    };
    let now = now_ms();
    for task in open {
        if task.status != TaskStatus::Open || task.assignee.is_some() {
            continue;
        }
        let Ok(opener) = st.store.task_message(task.id) else {
            continue;
        };
        let Some(live) = opener.to.as_deref() else {
            continue;
        };
        // A session that has since left falls back the same way.
        if now - opener.created_at < i64::try_from(grace).unwrap_or(i64::MAX / 60_000) * 60_000 {
            continue;
        }
        let Ok(agent) = st.store.agent(live) else {
            continue;
        };
        if agent.origin != crate::model::Origin::Live
            || !st.programs.contains(&agent.kind)
            || !st
                .store
                .launches_for_task(task.id)
                .is_ok_and(|v| v.is_empty())
        {
            continue;
        }
        let Ok((kind, repo_id)) = st.store.agent_route(live) else {
            continue;
        };
        if let Ok(Some(_)) = enqueue_task(st, &task, kind, repo_id) {
            note(
                st,
                live,
                task.thread_id,
                Some(task.id),
                MsgType::Status,
                format!("T{}: handed over", task.id),
                format!(
                    "T{} was handed to a launched {kind} after {grace} min",
                    task.id
                ),
                json!({}),
            );
        }
    }
}

fn agentlink_exe() -> PathBuf {
    std::env::var_os("AGENTLINK_EXE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("agentlink"))
}

/// Prepare the workspace, build the command and spawn it.
fn start(shared: &Arc<Shared>, l: &LaunchInfo) {
    let looked_up = {
        let st = shared.lock();
        let task = l.task_id.map(|t| st.store.task(t)).transpose();
        let repo = st.store.repo(l.repo_id);
        match (task, repo) {
            (Ok(task), Ok(repo)) => {
                let model = match l.kind {
                    AgentKind::Codex => st.cfg.launch.codex_model.clone(),
                    AgentKind::Claude => st.cfg.launch.claude_model.clone(),
                    AgentKind::Other => None,
                };
                Ok((task, repo, profile(&st, l.mode), model))
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    };
    let (task, repo, profile, model) = match looked_up {
        Ok(v) => v,
        Err(e) => return fail_launch(shared, l, &format!("looking up the launch: {e}"), None),
    };
    let chat_branch = match ensure_chat_worktree(shared, l, &repo) {
        Ok(b) => b,
        Err(e) => {
            return fail_launch(
                shared,
                l,
                &format!("preparing the chat's worktree: {e:#}"),
                None,
            );
        }
    };
    // The chat's branch is named when its worktree is made (a leftover
    // branch moves it to the next free name): a turn queued before then
    // was told the default one.
    let (prompt, branch) = match (l.chat_id, &chat_branch, &l.worktree) {
        (Some(chat_id), Some(b), Some(wt)) if l.branch.as_ref() != Some(b) => (
            crate::launch::chat_prompt(chat_id, l.thread_id, Some((wt.as_path(), b.as_str()))),
            Some(b.clone()),
        ),
        _ => (l.prompt.clone(), l.branch.clone()),
    };
    let launch_dir = shared.home.launch_dir(l.id);
    if let Err(e) = std::fs::create_dir_all(&launch_dir) {
        return fail_launch(
            shared,
            l,
            &format!("creating {}: {e}", launch_dir.display()),
            None,
        );
    }
    let rt = &shared.rt;
    let prepared = match (&l.workdir, &task) {
        // A resume works where the session it continues worked.
        (Some(wd), _) => Ok(Prepared {
            workdir: wd.clone(),
            worktree: l.worktree.clone(),
            branch,
            context: None,
        }),
        (None, Some(t)) => prepare(
            t,
            l.mode,
            &repo,
            &shared.home,
            l.id,
            rt.git.as_ref(),
            rt.gh.as_ref(),
        ),
        (None, None) => Ok(Prepared {
            workdir: repo.path.clone(),
            worktree: None,
            branch: None,
            context: None,
        }),
    };
    let prepared = match prepared {
        Ok(p) => p,
        Err(e) => {
            return fail_launch(shared, l, &format!("preparing the workspace: {e:#}"), None);
        }
    };
    {
        let st = shared.lock();
        if let Err(e) = st.store.set_launch_workspace(
            l.id,
            &prepared.workdir,
            prepared.worktree.as_deref(),
            prepared.branch.as_deref(),
        ) {
            eprintln!("agentlink broker: launch L{}: {e}", l.id);
        }
        if let (Some(ctx), Some(t)) = (&prepared.context, l.task_id) {
            let _ = st.store.set_task_context(t, ctx);
        }
    }
    let new_sid = (l.kind == AgentKind::Claude && l.session_id.is_none()).then(new_session_id);
    let exe = agentlink_exe();
    let host_env: Vec<(String, String)> = std::env::vars().collect();
    let cmd = build(
        &CmdCtx {
            kind: l.kind,
            profile: &profile,
            network: repo.network,
            workdir: &prepared.workdir,
            launch_dir: &launch_dir,
            launch_id: l.id,
            home: &shared.home.root,
            exe: &exe,
            prompt: &prompt,
            resume: l.session_id.as_deref(),
            model: model.as_deref(),
            new_session_id: new_sid.as_deref(),
        },
        &host_env,
    );
    let cmd = match cmd {
        Ok(c) => c,
        Err(e) => return fail_launch(shared, l, &format!("building the command: {e:#}"), None),
    };
    let log = launch_dir.join("log.txt");
    let child = match rt.spawner.spawn(&cmd, &log) {
        Ok(c) => c,
        Err(e) => {
            return fail_launch(
                shared,
                l,
                &format!("could not start {}: {e}", cmd.program),
                Some(&log),
            );
        }
    };
    let pid = child.id();
    {
        let st = shared.lock();
        let sid = new_sid.as_deref().or(l.session_id.as_deref());
        if let Err(e) = st.store.set_launch_running(
            l.id,
            &prepared.workdir,
            prepared.worktree.as_deref(),
            prepared.branch.as_deref(),
            pid,
            &log,
            sid,
        ) {
            eprintln!("agentlink broker: launch L{}: {e}", l.id);
        }
    }
    let timeout = Duration::from_secs(shared.lock().cfg.launch.timeout_min * 60);
    let s = Arc::clone(shared);
    let l = l.clone();
    std::thread::spawn(move || supervise(&s, &l, child, &log, timeout));
}

fn supervise(
    shared: &Arc<Shared>,
    l: &LaunchInfo,
    mut child: Box<dyn Child>,
    log: &Path,
    timeout: Duration,
) {
    let poll = Duration::from_millis(500).min(shared.rt.tick.max(Duration::from_millis(10)));
    let started = Instant::now();
    let (status, reason) = loop {
        if shared.is_shutting_down() {
            // Nothing will watch it any more; the next broker marks it failed (`recover`).
            let _ = child.kill();
            return;
        }
        let stopped = shared.lock().stopped.contains(&l.id);
        match child.try_wait() {
            Ok(Some(_)) if stopped => break (LaunchStatus::Killed, Some("killed".to_string())),
            Ok(Some(0)) => break (LaunchStatus::Exited, None),
            Ok(Some(code)) => {
                break (
                    LaunchStatus::Exited,
                    Some(format!("exited with code {code}")),
                );
            }
            Ok(None) if stopped => {
                let _ = child.kill();
                break (LaunchStatus::Killed, Some("killed".to_string()));
            }
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                break (
                    LaunchStatus::TimedOut,
                    Some(format!("timed out after {} min", timeout.as_secs() / 60)),
                );
            }
            Ok(None) => std::thread::sleep(poll),
            Err(e) => break (LaunchStatus::Failed, Some(format!("lost the process: {e}"))),
        }
    };
    let text = std::fs::read(log)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let sid = (l.kind == AgentKind::Codex)
        .then(|| codex_session_id(&text))
        .flatten();
    let stat = chat_stat(shared, l);
    let mut st = shared.lock();
    st.stopped.remove(&l.id);
    let keep = i64::try_from(st.cfg.launch.keep_days).unwrap_or(0) * DAY_MS;
    if let Err(e) = st.store.set_launch_ended(
        l.id,
        status,
        reason.as_deref(),
        sid.as_deref(),
        Some(now_ms() + keep),
    ) {
        eprintln!("agentlink broker: launch L{}: {e}", l.id);
    }
    // A live session may have claimed the task before this launch registered.
    let launched_as = st.store.launch(l.id).ok().and_then(|x| x.agent_id);
    let someone_else_has_it = l
        .task_id
        .and_then(|t| st.store.task(t).ok())
        .and_then(|task| task.assignee)
        .is_some_and(|a| Some(a) != launched_as);
    if let Some(t) = l.task_id
        && status != LaunchStatus::Killed
        && !someone_else_has_it
    {
        let why = match status {
            LaunchStatus::TimedOut => {
                format!("{} {}", l.kind, reason.as_deref().unwrap_or("timed out"))
            }
            _ => format!(
                "{} {} without completing T{t}",
                l.kind,
                reason.as_deref().unwrap_or("exited")
            ),
        };
        fail_task(&st, t, &why, Some(log));
    }
    let why = reason
        .as_ref()
        .filter(|_| status != LaunchStatus::Killed)
        .map(|r| crate::launch::failure_detail(&text).unwrap_or_else(|| r.clone()));
    if let Err(e) = super::chat::launch_ended(&st, l, Some(log), why.as_deref(), stat.as_deref()) {
        eprintln!("agentlink broker: launch L{}: {}", l.id, e.1);
    }
    drop(st);
    shared.cond.notify_all();
}

/// Run `tick` every `rt.tick` until shutdown.
/// Also collects garbage at start and hourly: expired worktrees, then old threads.
pub fn run_ticker(shared: &Arc<Shared>) {
    const GC_EVERY: Duration = Duration::from_secs(60 * 60);
    let mut last_gc: Option<Instant> = None;
    while !shared.is_shutting_down() {
        if last_gc.is_none_or(|t| t.elapsed() >= GC_EVERY) {
            if let Err(e) = gc(shared) {
                eprintln!("agentlink broker: gc: {}", e.1);
            }
            last_gc = Some(Instant::now());
        }
        tick(shared);
        std::thread::sleep(shared.rt.tick);
    }
}

/// Spec §7.3: a new message into the thread of a finished launch whose
/// session can still be resumed (and isn't running anywhere) resumes it.
///
/// Only a message for that agent resumes it: one sent to it by id, or to its
/// kind (and repo) and not yet delivered, which is then bound to it. Returns
/// whether the message is now that agent's (resumed or already on its way).
pub(crate) fn maybe_resume(
    st: &State,
    from: &str,
    from_hop: u32,
    msg: &crate::model::Message,
    to_kind: AgentKind,
    to_repo_id: i64,
) -> Result<bool, Fail> {
    let thread_id = msg.thread_id;
    // A group chat's thread routes its own posts (chat.rs).
    if st.store.chat_by_thread(thread_id)?.is_some() {
        return Ok(false);
    }
    let Some(prev) = st.store.resumable_launch(thread_id, now_ms())? else {
        return Ok(false);
    };
    let Some(agent) = prev.agent_id.as_deref() else {
        return Ok(false);
    };
    let for_agent = match msg.to.as_deref() {
        Some(to) => to == agent,
        None => to_kind == prev.kind && to_repo_id == prev.repo_id,
    };
    if !for_agent || agent == from || st.registry.get(agent).is_some() {
        return Ok(false);
    }
    st.store.bind_message(msg.id, agent)?;
    let busy = st
        .store
        .launches_with_status(LaunchStatus::Queued)?
        .into_iter()
        .chain(st.store.launches_with_status(LaunchStatus::Running)?)
        .any(|l| l.thread_id == thread_id);
    if busy {
        return Ok(true);
    }
    let hop = (from_hop + 1).max(prev.hop);
    let max_hop = st.cfg.launch.max_hop;
    if hop > max_hop {
        note(
            st,
            from,
            thread_id,
            prev.task_id,
            MsgType::Status,
            format!("{agent}: not resumed"),
            format!("{agent} was not resumed: hop limit ({max_hop}) reached"),
            json!({}),
        );
        return Ok(true);
    }
    st.store.insert_launch(NewLaunch {
        task_id: prev.task_id,
        thread_id,
        kind: prev.kind,
        repo_id: prev.repo_id,
        mode: prev.mode,
        hop,
        prompt: resume_prompt(from, thread_id),
        resume_of: Some(prev.id),
        workdir: prev.workdir.clone(),
        worktree: prev.worktree.clone(),
        branch: prev.branch.clone(),
        session_id: prev.session_id.clone(),
        requester: from.to_string(),
        chat_id: None,
        member_id: None,
    })?;
    Ok(true)
}

/// Stop a task's launches: queued ones end now, running ones are killed by
/// their supervisor. Returns the launch ids.
pub(crate) fn stop_task_launches(st: &mut State, task_id: i64) -> Result<Vec<i64>, Fail> {
    let mut ids = Vec::new();
    for l in st.store.launches_for_task(task_id)? {
        match l.status {
            LaunchStatus::Queued => {
                st.store.set_launch_ended(
                    l.id,
                    LaunchStatus::Killed,
                    Some("killed"),
                    None,
                    None,
                )?;
                ids.push(l.id);
            }
            LaunchStatus::Running => {
                st.stopped.insert(l.id);
                ids.push(l.id);
            }
            _ => {}
        }
    }
    Ok(ids)
}

/// `agentlink kill <task>`.
pub(crate) fn kill(shared: &Shared, task_id: i64) -> Result<Vec<i64>, Fail> {
    let mut st = shared.lock();
    st.store.task(task_id)?;
    let ids = stop_task_launches(&mut st, task_id)?;
    if !ids.is_empty() {
        let log = st
            .store
            .launches_for_task(task_id)?
            .into_iter()
            .rev()
            .find_map(|l| l.log_path);
        fail_task(&st, task_id, "killed by agentlink kill", log.as_deref());
    }
    drop(st);
    shared.cond.notify_all();
    Ok(ids)
}

/// `agentlink gc`: remove expired worktrees and prune old threads.
pub(crate) fn gc(shared: &Shared) -> Result<serde_json::Value, Fail> {
    let expired = {
        let st = shared.lock();
        let mut seen = std::collections::HashSet::new();
        let mut v = Vec::new();
        for l in st.store.expired_worktrees(now_ms())? {
            if let Some(wt) = l.worktree.clone()
                && seen.insert(wt.clone())
            {
                v.push((st.store.repo(l.repo_id)?, wt));
            }
        }
        v
    };
    let mut removed = 0;
    let mut cleared = Vec::new();
    for (repo, wt) in expired {
        match remove_worktree(&repo, &wt, shared.rt.git.as_ref()) {
            Ok(()) => {
                removed += 1;
                cleared.push(wt);
            }
            // Already gone (removed by hand): just forget it.
            Err(_) if !wt.exists() => cleared.push(wt),
            Err(e) => eprintln!("agentlink broker: gc {}: {e:#}", wt.display()),
        }
    }
    // Closed chats' worktrees, past their keep time (their branches stay).
    let chats = {
        let st = shared.lock();
        let mut v = Vec::new();
        for c in st.store.expired_chat_worktrees(now_ms())? {
            if let Some(wt) = c.worktree.clone() {
                v.push((c.id, st.store.repo(c.repo_id)?, wt));
            }
        }
        v
    };
    let mut chats_cleared = Vec::new();
    for (id, repo, wt) in chats {
        // Nothing left in the worktree is lost: it goes on the branch first.
        let msg = format!("agentlink: changes left in group chat C{id}'s worktree");
        if wt.exists()
            && let Err(e) = crate::launch::workspace::commit_chat(&wt, &msg, shared.rt.git.as_ref())
        {
            eprintln!("agentlink broker: gc {}: kept: {e:#}", wt.display());
            continue;
        }
        match remove_worktree(&repo, &wt, shared.rt.git.as_ref()) {
            Ok(()) => {
                removed += 1;
                chats_cleared.push(id);
            }
            Err(_) if !wt.exists() => chats_cleared.push(id),
            Err(e) => eprintln!("agentlink broker: gc {}: {e:#}", wt.display()),
        }
    }
    let st = shared.lock();
    for wt in &cleared {
        st.store.clear_worktree(wt)?;
    }
    for id in chats_cleared {
        st.store.clear_chat_worktree(id)?;
    }
    let pruned = st.store.prune(now_ms(), st.cfg.launch.retention_days)?;
    Ok(json!({ "worktrees_removed": removed, "threads_pruned": pruned }))
}
