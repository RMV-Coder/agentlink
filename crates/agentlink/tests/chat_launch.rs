//! Group-chat deliveries that go to an open window or to a background turn.
#![cfg(feature = "test-support")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use agentlink::broker::BrokerOpts;
use agentlink::client::Client;
use agentlink::config::LaunchLimits;
use agentlink::hooks::HookEvent;
use agentlink::model::LaunchStatus;
use agentlink::model::{AgentKind, DeliveryStatus};
use agentlink::paths::Home;
use agentlink::runner::FakeRunner;
use agentlink::store::Store;
use agentlink::wire::Request;
use common::fake::*;
use common::*;
use serde_json::Value;

const HELD: &str = "codex may be open in a window agentlink can't identify yet, so the message is held. Send a prompt in that window, or release it from the page.";

fn env(sp: &FakeSpawner) -> (Env, agentlink::sessions::SessionRoots, tempfile::TempDir) {
    let (e, roots, d) = chat_env_with(BrokerOpts {
        spawner: Arc::new(sp.clone()),
        git: Arc::new(agentlink::runner::RealRunner),
        gh: Arc::new(FakeRunner::default()),
        tick: Duration::from_millis(50),
        limits_override: Some(LaunchLimits::default()),
        programs_on_path: Some(vec![AgentKind::Claude, AgentKind::Codex]),
        idle_after: Duration::from_millis(1000),
        ..BrokerOpts::default()
    });
    git_init(&e.repo);
    (e, roots, d)
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The test repo as a git repo with one commit.
fn git_init(repo: &std::path::Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "first"]);
}

fn set_edit(e: &Env, chat: i64, on: bool) {
    user(e)
        .call(&Request::ChatSetEdit {
            chat_id: chat,
            may_edit: on,
        })
        .unwrap();
}

fn chat_wt(e: &Env, chat: i64) -> std::path::PathBuf {
    agentlink::store::canonical_path(&e.home.root)
        .unwrap()
        .join("worktrees")
        .join(format!("C{chat}"))
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    agentlink::store::canonical_path(a).unwrap() == agentlink::store::canonical_path(b).unwrap()
}

fn store(e: &Env) -> Store {
    Store::open(&e.home.db_path()).unwrap()
}

/// Real git work (worktrees, commits) can be slow on Windows when every
/// test runs at once, so the wait is generous; it only delays a failure.
fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn post(c: &mut Client, chat: i64, body: &str) -> Value {
    c.call(&Request::ChatPost {
        chat_id: chat,
        body: body.into(),
    })
    .unwrap()
}

fn system_posts(e: &Env, chat: i64) -> Vec<String> {
    store(e)
        .posts_after(chat, 0, 100)
        .unwrap()
        .into_iter()
        .filter(|p| p.from == "system")
        .map(|p| p.body)
        .collect()
}

/// The launched agent answers in the (only) chat it is in.
fn answer(text: &'static str) -> Script {
    Arc::new(move |c, _| {
        let chats = c
            .call(&Request::ChatList {
                include_closed: false,
            })
            .unwrap();
        let id = chats[0]["id"]
            .as_i64()
            .expect("the launched agent sees its chat");
        post(c, id, text);
        0
    })
}

fn hang_then_answer() -> Script {
    Arc::new(|c, ctl| {
        ctl.hang();
        let chats = c
            .call(&Request::ChatList {
                include_closed: false,
            })
            .unwrap();
        let id = chats[0]["id"].as_i64().unwrap();
        post(c, id, "late answer");
        0
    })
}

fn hang() -> Script {
    Arc::new(|_, ctl| {
        ctl.hang();
        0
    })
}

#[test]
fn closed_member_is_resumed_with_its_session_id() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, false);
    let mut u = user(&e);
    post(&mut u, id, "@codex and @claude, thoughts?");
    eventually("two launches", || sp.cmds().len() == 2);
    let cmds = sp.cmds();
    let codex = cmds.iter().find(|c| c.program == "codex").unwrap();
    let i = codex.args.iter().position(|a| a == "resume").unwrap();
    assert_eq!(codex.args[i + 1], CODEX_SID);
    let claude = cmds.iter().find(|c| c.program == "claude").unwrap();
    let i = claude.args.iter().position(|a| a == "--resume").unwrap();
    assert_eq!(claude.args[i + 1], CLAUDE_SID);
    let prompt = codex.args.last().unwrap();
    assert!(
        prompt.starts_with(&format!("You were named in group chat {id}.")),
        "{prompt}"
    );
    assert_eq!(codex.cwd, e.repo);
    sp.release_all();
}

#[test]
fn launched_member_can_post_and_answers_delivery() {
    let sp = FakeSpawner::new(answer("here is my answer"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex go");
    eventually("the answer", || {
        store(&e)
            .posts_after(id, 0, 10)
            .unwrap()
            .iter()
            .any(|p| p.body == "here is my answer" && p.refs["label"] == "codex")
    });
    let s = store(&e);
    assert_eq!(
        s.deliveries_with_status(&[DeliveryStatus::Answered])
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn busy_member_gets_hook_delivery_not_launch() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(
        &e,
        4242,
        AgentKind::Codex,
        CODEX_SID,
        HookEvent::PromptSubmit,
    );
    let v = post(&mut user(&e), id, "@codex look");
    assert_eq!(v["named"][0]["state"], "open");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty(), "a busy open window is never resumed");
    let v = set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    let notes: Vec<&str> = v["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n.as_str())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| *n == format!("group chat {id}: you named you")),
        "{v}"
    );
}

#[test]
fn idle_under_two_minutes_waits() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    let t = Instant::now();
    post(&mut user(&e), id, "@codex later?");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty(), "idle for less than idle_after: wait");
    eventually("the resume once idle long enough", || sp.cmds().len() == 1);
    assert!(t.elapsed() >= Duration::from_millis(950));
    sp.release_all();
}

#[test]
fn prompt_in_idle_window_takes_the_delivery() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(&e, 4242, AgentKind::Codex, CODEX_SID, HookEvent::Stop);
    post(&mut user(&e), id, "@codex psst");
    let v = set_session(
        &e,
        4242,
        AgentKind::Codex,
        CODEX_SID,
        HookEvent::PromptSubmit,
    );
    assert!(v["notes"].to_string().contains("named you"), "{v}");
    std::thread::sleep(Duration::from_millis(1300));
    assert!(
        sp.cmds().is_empty(),
        "the window took it: no background turn"
    );
}

#[test]
fn maybe_open_member_is_held_not_resumed() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let (_codex, _) = register(&e, AgentKind::Codex, 4242); // no session ID known
    let v = post(&mut user(&e), id, "@codex one");
    assert_eq!(v["named"][0]["state"], "held");
    post(&mut user(&e), id, "@codex two");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
    assert_eq!(system_posts(&e, id), [HELD]);
    user(&e)
        .call(&Request::ChatRelease {
            chat_id: id,
            label: "codex".into(),
        })
        .unwrap();
    eventually("the released member's resume", || sp.cmds().len() == 1);
    sp.release_all();
}

#[test]
fn post_during_running_turn_waits_for_the_next_turn() {
    let sp = FakeSpawner::new(hang_then_answer());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    let mut u = user(&e);
    post(&mut u, id, "@codex first");
    eventually("the first launch", || sp.cmds().len() == 1);
    let v = post(&mut u, id, "@codex and also this");
    assert_eq!(v["named"][0]["state"], "working");
    sp.release(0);
    eventually("the answer", || {
        store(&e)
            .posts_after(id, 0, 20)
            .unwrap()
            .iter()
            .any(|p| p.body == "late answer")
    });
    // The second post was not part of the running turn: it is not marked
    // answered by that turn's reply, and the next turn takes it.
    eventually("a second turn for the later post", || sp.cmds().len() == 2);
    sp.release_all();
}

#[test]
fn wake_and_resume_ignore_chat_launches() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex busy work");
    eventually("the chat launch", || sp.cmds().len() == 1);
    let (mut claude, _) = register(&e, AgentKind::Claude, 100);
    claude
        .call(&Request::Send {
            to: "codex".into(),
            body: "unrelated".into(),
            subject: None,
            thread_id: None,
            wake: true,
        })
        .unwrap();
    eventually("the wake launch", || sp.cmds().len() == 2);
    sp.release_all();
}

#[test]
fn gone_session_posts_line_and_stops() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    std::fs::remove_dir_all(roots.codex.join("sessions")).unwrap();
    post(&mut user(&e), id, "@codex anyone?");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
    assert_eq!(
        system_posts(&e, id),
        ["codex's session is gone. Replace it from the page."]
    );
    let s = store(&e);
    assert_eq!(
        s.deliveries_with_status(&[DeliveryStatus::Failed])
            .unwrap()
            .len(),
        1
    );
    assert!(
        s.members(id)
            .unwrap()
            .iter()
            .any(|m| m.label == "codex" && m.gone)
    );
}

// ---- Task 6: background turns ----

/// Write a file where the launch runs, then answer.
fn write_then_answer(name: &'static str) -> Script {
    Arc::new(move |c, ctl| {
        std::fs::write(ctl.cwd.join(name), "x\ny\n").unwrap();
        let chats = c
            .call(&Request::ChatList {
                include_closed: false,
            })
            .unwrap();
        let id = chats[0]["id"].as_i64().unwrap();
        post(c, id, "done");
        0
    })
}

fn answered(e: &Env, n: usize) -> bool {
    store(e)
        .deliveries_with_status(&[DeliveryStatus::Answered])
        .unwrap()
        .len()
        >= n
}

#[test]
fn may_edit_runs_write_in_chat_worktree() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    post(&mut user(&e), id, "@codex fix it");
    eventually("the launch", || sp.cmds().len() == 1);
    let cmd = &sp.cmds()[0];
    assert!(
        same_dir(&cmd.cwd, &chat_wt(&e, id)),
        "{}",
        cmd.cwd.display()
    );
    let prompt = cmd.args.last().unwrap();
    assert!(prompt.contains("You are now working in"), "{prompt}");
    assert!(prompt.contains("on branch agentlink/chat-"), "{prompt}");
    let chat = store(&e).chat(id).unwrap();
    assert_eq!(
        chat.branch.as_deref(),
        Some(format!("agentlink/chat-{id}").as_str())
    );
    assert_eq!(git(&e.repo, &["branch", "--show-current"]), "main");
    eventually("the launch to end", || {
        !store(&e)
            .launches_with_status(LaunchStatus::Exited)
            .unwrap()
            .is_empty()
    });
    let l = store(&e)
        .launches_with_status(LaunchStatus::Exited)
        .unwrap();
    assert_eq!(l[0].mode, agentlink::model::LaunchMode::Write);
}

/// A leftover `agentlink/chat-<id>` (from data that was reset or moved)
/// doesn't block the chat, and the turn is told the branch it really uses.
#[test]
fn leftover_chat_branch_gets_a_free_name() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    git(&e.repo, &["branch", &format!("agentlink/chat-{id}")]);
    set_edit(&e, id, true);
    post(&mut user(&e), id, "@codex fix it");
    eventually("the launch", || sp.cmds().len() == 1);
    let want = format!("agentlink/chat-{id}-2");
    let prompt = sp.cmds()[0].args.last().unwrap().clone();
    assert!(prompt.contains(&format!("on branch {want},")), "{prompt}");
    assert_eq!(
        store(&e).chat(id).unwrap().branch.as_deref(),
        Some(want.as_str())
    );
    assert_eq!(git(&chat_wt(&e, id), &["branch", "--show-current"]), want);
}

/// A turn that can't start says why in the chat, not "no log".
#[test]
fn turn_that_cannot_start_posts_the_reason() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    let wt = e.home.chat_worktree_dir(id);
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("in-the-way.txt"), "x").unwrap();
    post(&mut user(&e), id, "@codex fix it");
    eventually("the failure line", || {
        system_posts(&e, id)
            .iter()
            .any(|p| p.starts_with("codex couldn't start: preparing the chat's worktree:"))
    });
    assert!(sp.cmds().is_empty());
}

#[test]
fn may_edit_off_runs_read_in_own_folder() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    assert!(store(&e).chat(id).unwrap().may_edit, "on by default");
    set_edit(&e, id, false);
    post(&mut user(&e), id, "@codex look");
    eventually("the launch", || sp.cmds().len() == 1);
    let cmd = &sp.cmds()[0];
    assert!(same_dir(&cmd.cwd, &e.repo));
    assert!(!cmd.args.last().unwrap().contains("You are now working in"));
    assert!(store(&e).chat(id).unwrap().worktree.is_none());
}

#[cfg(windows)]
#[test]
fn windows_claude_downgrades_to_read_with_line() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    let mut u = user(&e);
    post(&mut u, id, "@claude fix it");
    eventually("the first answer", || answered(&e, 1));
    post(&mut u, id, "@claude and again");
    eventually("the second answer", || answered(&e, 2));
    let cmds = sp.cmds();
    assert!(cmds.iter().all(|c| same_dir(&c.cwd, &e.repo)));
    let line = "Claude can't edit in the background on Windows; open its window, or turn on allow_unsandboxed_write.";
    assert_eq!(
        system_posts(&e, id).iter().filter(|p| *p == line).count(),
        1
    );
}

#[test]
fn member_outside_git_runs_read_with_line() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    std::fs::remove_dir_all(e.repo.join(".git")).unwrap();
    set_edit(&e, id, true);
    let mut u = user(&e);
    post(&mut u, id, "@codex fix it");
    eventually("the first answer", || answered(&e, 1));
    post(&mut u, id, "@codex and again");
    eventually("the second answer", || answered(&e, 2));
    let cmds = sp.cmds();
    assert!(cmds.iter().all(|c| same_dir(&c.cwd, &e.repo)));
    eventually("both turns end", || {
        store(&e)
            .launches_with_status(LaunchStatus::Exited)
            .unwrap()
            .len()
            == 2
    });
    let launches = store(&e)
        .launches_with_status(LaunchStatus::Exited)
        .unwrap();
    assert!(
        launches
            .iter()
            .all(|l| l.mode == agentlink::model::LaunchMode::Read)
    );
    let posts = system_posts(&e, id);
    let lines: Vec<_> = posts
        .iter()
        .filter(|p| p.starts_with("codex can't edit in the background: "))
        .collect();
    assert_eq!(lines.len(), 1, "{posts:?}");
    assert!(lines[0].ends_with("isn't in a git repository, so its turns are read-only."));
    assert!(!posts.iter().any(|p| p.contains("couldn't")), "{posts:?}");
}

#[test]
fn read_turn_uses_worktree_once_it_exists() {
    let sp = FakeSpawner::new(answer("ok"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    let mut u = user(&e);
    post(&mut u, id, "@codex change it");
    eventually("the first answer", || answered(&e, 1));
    set_edit(&e, id, false);
    post(&mut u, id, "@codex now just look");
    eventually("the second launch", || sp.cmds().len() == 2);
    let cmd = &sp.cmds()[1];
    assert!(same_dir(&cmd.cwd, &chat_wt(&e, id)));
    eventually("both launches to end", || {
        store(&e)
            .launches_with_status(LaunchStatus::Exited)
            .unwrap()
            .len()
            == 2
    });
    let modes: Vec<_> = store(&e)
        .launches_with_status(LaunchStatus::Exited)
        .unwrap()
        .iter()
        .map(|l| l.mode)
        .collect();
    assert!(modes.contains(&agentlink::model::LaunchMode::Read));
}

#[test]
fn launch_without_answer_posts_line() {
    let sp = FakeSpawner::new(Arc::new(|_, _| 0));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex say something");
    eventually("the no-answer line", || !system_posts(&e, id).is_empty());
    assert_eq!(
        store(&e)
            .deliveries_with_status(&[DeliveryStatus::Failed])
            .unwrap()
            .len(),
        1
    );
    let posts = system_posts(&e, id);
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(
        posts[0].starts_with("codex finished without answering (log: "),
        "{}",
        posts[0]
    );
    assert!(posts[0].contains("log.txt"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sp.cmds().len(), 1, "no retry");
}

/// The turn writes `tail` to its log and exits with code 1.
fn fail_with(tail: &'static str) -> Script {
    Arc::new(move |_, ctl| {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&ctl.log)
            .unwrap();
        std::io::Write::write_all(&mut f, tail.as_bytes()).unwrap();
        1
    })
}

#[test]
fn failed_turn_posts_the_error_from_its_log() {
    let sp = FakeSpawner::new(fail_with(
        "2026-12-10T11:57:50Z ERROR codex_core: something\nError: model is not available\n",
    ));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex say something");
    eventually("the failure line", || !system_posts(&e, id).is_empty());
    let posts = system_posts(&e, id);
    assert!(
        posts[0].starts_with("codex couldn't answer: model is not available (log: "),
        "{}",
        posts[0]
    );
}

#[test]
fn codex_thread_open_elsewhere_says_so() {
    let sp = FakeSpawner::new(fail_with(
        "Error: thread/resume: thread/resume failed: thread 01a25dff-ce4c-7303-9ff0-d9c9048322fb already has an active writer (code -32600)\n",
    ));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex say something");
    eventually("the failure line", || !system_posts(&e, id).is_empty());
    let posts = system_posts(&e, id);
    assert!(
        posts[0].starts_with(
            "codex couldn't answer: its thread is open in another Codex program, such as the Codex app"
        ),
        "{}",
        posts[0]
    );
}

#[test]
fn branch_change_posts_shortstat_once() {
    let sp = FakeSpawner::new(write_then_answer("new.txt"));
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    let mut u = user(&e);
    post(&mut u, id, "@codex add a file");
    let want = format!("codex changed agentlink/chat-{id} (1 file changed, 2 insertions(+))");
    eventually("the branch line", || system_posts(&e, id).contains(&want));
    post(&mut u, id, "@codex again (same file, same content)");
    eventually("the second answer", || answered(&e, 2));
    std::thread::sleep(Duration::from_millis(200));
    let n = system_posts(&e, id)
        .iter()
        .filter(|p| p.contains(" changed agentlink/chat-"))
        .count();
    assert_eq!(n, 1, "{:?}", system_posts(&e, id));
    assert!(
        !e.repo.join("new.txt").exists(),
        "the user's tree is untouched"
    );
}

#[test]
fn close_stops_running_chat_launch() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    post(&mut user(&e), id, "@codex think hard");
    eventually("the running launch", || {
        !store(&e)
            .launches_with_status(LaunchStatus::Running)
            .unwrap()
            .is_empty()
    });
    user(&e).call(&Request::ChatClose { chat_id: id }).unwrap();
    eventually("the launch killed", || {
        !store(&e)
            .launches_with_status(LaunchStatus::Killed)
            .unwrap()
            .is_empty()
    });
    assert!(store(&e).chat(id).unwrap().closed);
}

static HOOK_GO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The background turn's own UserPromptSubmit hook (agentlink's hooks are
/// installed in the user's settings, which a launched `claude -p` loads).
fn hook_then_answer() -> Script {
    Arc::new(|c, ctl| {
        while !HOOK_GO.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let v = Client::connect(&Home::at(ctl.home.clone()))
            .unwrap()
            .call(&Request::HookPoll {
                ancestor_pids: vec![0],
                cwd: ctl.cwd.clone(),
                event: HookEvent::PromptSubmit,
                tool: Some(AgentKind::Claude),
                mark_pushed: false,
                session_id: Some(CLAUDE_SID.into()),
                launch: Some(ctl.launch_id),
            })
            .unwrap();
        *ctl.whoami.lock().unwrap() = Some(v);
        let chats = c
            .call(&Request::ChatList {
                include_closed: false,
            })
            .unwrap();
        post(c, chats[0]["id"].as_i64().unwrap(), "from the background");
        0
    })
}

#[test]
fn launch_hook_neither_blocks_nor_resets_cap() {
    let sp = FakeSpawner::new(hook_then_answer());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, false);
    post(&mut user(&e), id, "@claude go");
    eventually("the launch", || sp.cmds().len() == 1);
    let s = store(&e);
    s.bump_ai_deliveries(id).unwrap();
    s.bump_ai_deliveries(id).unwrap();
    HOOK_GO.store(true, std::sync::atomic::Ordering::SeqCst);
    eventually("the hook ran", || sp.0.whoami.lock().unwrap().is_some());
    let v = sp.0.whoami.lock().unwrap().clone().unwrap();
    assert!(
        v["block"].is_null(),
        "a background turn never blocks itself: {v}"
    );
    assert_eq!(
        s.chat(id).unwrap().ai_deliveries,
        2,
        "a background turn's prompt is not the user's"
    );
}

#[test]
fn write_turn_is_committed_on_the_chat_branch() {
    let sp = FakeSpawner::new(write_then_answer("new.txt"));
    let (e, roots, _d) = env(&sp);
    std::fs::write(e.repo.join("a.txt"), "one\nuncommitted\n").unwrap();
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, true);
    post(&mut user(&e), id, "@codex add a file");
    let want = format!("codex changed agentlink/chat-{id}");
    eventually("the branch line", || {
        system_posts(&e, id).iter().any(|p| p.starts_with(&want))
    });
    let branch = format!("agentlink/chat-{id}");
    let files = git(&e.repo, &["ls-tree", "-r", "--name-only", &branch]);
    assert!(files.lines().any(|f| f == "new.txt"), "{files}");
    assert_eq!(
        git(&e.repo, &["show", &format!("{branch}:a.txt")]),
        "one\nuncommitted",
        "the snapshot of the user's tree is on the branch"
    );
    assert!(
        git(&chat_wt(&e, id), &["status", "--porcelain"]).is_empty(),
        "nothing is left uncommitted"
    );
    let base = store(&e).chat(id).unwrap().base_commit.unwrap();
    let parents = git(&e.repo, &["rev-list", "--parents", "-n", "1", &base]);
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "the base is an ordinary one-parent commit: {parents}"
    );
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "M a.txt");
}

#[test]
fn delivery_a_window_never_showed_resumes_once_it_is_idle() {
    let sp = FakeSpawner::new(hang());
    let (e, roots, _d) = env(&sp);
    let id = two_member_chat(&e, &roots)["id"].as_i64().unwrap();
    set_edit(&e, id, false);
    let (_codex, _) = register(&e, AgentKind::Codex, 4242);
    set_session(
        &e,
        4242,
        AgentKind::Codex,
        CODEX_SID,
        HookEvent::PromptSubmit,
    );
    post(&mut user(&e), id, "@codex look");
    // The turn ends on a Stop that shows nothing (a hook-made continuation).
    Client::connect(&e.home)
        .unwrap()
        .call(&Request::HookPoll {
            ancestor_pids: vec![4242],
            cwd: e.repo.clone(),
            event: HookEvent::Stop,
            tool: Some(AgentKind::Codex),
            mark_pushed: false,
            session_id: Some(CODEX_SID.into()),
            launch: None,
        })
        .unwrap();
    eventually("a background turn after the idle time", || {
        sp.cmds().len() == 1
    });
    sp.release_all();
}
