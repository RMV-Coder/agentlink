#![cfg(feature = "test-support")]

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use agentlink::broker::BrokerOpts;
use agentlink::client::Client;
use agentlink::config::LaunchLimits;
use agentlink::launch::command::LaunchCmd;
use agentlink::launch::spawn::{Child, Spawner};
use agentlink::model::{AgentKind, LaunchInfo, LaunchMode, LaunchStatus, Origin, TaskStatus};
use agentlink::paths::Home;
use agentlink::runner::FakeRunner;
use agentlink::store::{NewLaunch, Store};
use agentlink::wire::Request;
use common::*;
use serde_json::{Value, json};

// ---- a fake agent process: a thread that talks to the broker ----

struct Ctl {
    stop: Arc<AtomicBool>,
    /// The launch's command-line arguments.
    args: Vec<String>,
    log: PathBuf,
    /// The launched agent's whoami, recorded by scripts that check it.
    whoami: Arc<Mutex<Option<Value>>>,
}

impl Ctl {
    fn hang(&self) {
        while !self.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

type Script = Arc<dyn Fn(&mut Client, &Ctl) -> i32 + Send + Sync>;

struct FakeChild {
    pid: u32,
    code: Arc<Mutex<Option<i32>>>,
    stop: Arc<AtomicBool>,
}

impl Child for FakeChild {
    fn id(&self) -> u32 {
        self.pid
    }
    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        Ok(*self.code.lock().unwrap())
    }
    fn kill(&mut self) -> std::io::Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Clone)]
struct FakeSpawner(Arc<Inner>);

struct Inner {
    script: Script,
    cmds: Mutex<Vec<LaunchCmd>>,
    stops: Mutex<Vec<Arc<AtomicBool>>>,
    fail: Mutex<Option<std::io::ErrorKind>>,
    /// Register from this directory instead of the launch's workdir.
    repo_override: Mutex<Option<PathBuf>>,
    whoami: Arc<Mutex<Option<Value>>>,
    next_pid: AtomicU32,
}

impl FakeSpawner {
    fn new(script: Script) -> FakeSpawner {
        FakeSpawner(Arc::new(Inner {
            script,
            cmds: Mutex::default(),
            stops: Mutex::default(),
            fail: Mutex::default(),
            repo_override: Mutex::default(),
            whoami: Arc::default(),
            next_pid: AtomicU32::new(9000),
        }))
    }
    fn cmds(&self) -> Vec<LaunchCmd> {
        self.0.cmds.lock().unwrap().clone()
    }
    /// Let the `i`th spawned child (a hanging one) exit.
    fn release(&self, i: usize) {
        self.0.stops.lock().unwrap()[i].store(true, Ordering::SeqCst);
    }
    fn release_all(&self) {
        for s in self.0.stops.lock().unwrap().iter() {
            s.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        for s in self.stops.get_mut().unwrap().iter() {
            s.store(true, Ordering::SeqCst);
        }
    }
}

fn env_of(cmd: &LaunchCmd, key: &str) -> String {
    cmd.env_set
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .unwrap()
}

impl Spawner for FakeSpawner {
    fn spawn(&self, cmd: &LaunchCmd, log: &std::path::Path) -> std::io::Result<Box<dyn Child>> {
        self.0.cmds.lock().unwrap().push(cmd.clone());
        if let Some(kind) = *self.0.fail.lock().unwrap() {
            return Err(std::io::Error::from(kind));
        }
        std::fs::write(log, "fake agent started\n")?;
        let home = Home::at(PathBuf::from(env_of(cmd, "AGENTLINK_HOME")));
        let launch_id: i64 = env_of(cmd, "AGENTLINK_LAUNCH").parse().unwrap();
        let kind = AgentKind::parse(&cmd.program).unwrap();
        let repo = self
            .0
            .repo_override
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| cmd.cwd.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.0.stops.lock().unwrap().push(Arc::clone(&stop));
        let code = Arc::new(Mutex::new(None));
        let ctl = Ctl {
            stop: Arc::clone(&stop),
            args: cmd.args.clone(),
            log: log.to_path_buf(),
            whoami: Arc::clone(&self.0.whoami),
        };
        let script = Arc::clone(&self.0.script);
        let code2 = Arc::clone(&code);
        std::thread::spawn(move || {
            let mut c = Client::connect(&home).unwrap();
            c.call(&Request::Register {
                kind,
                repo_path: repo,
                parent_pid: 0,
                origin: Origin::Launched,
                launch_id: Some(launch_id),
                previous_id: None,
            })
            .unwrap();
            let rc = script(&mut c, &ctl);
            drop(c);
            *code2.lock().unwrap() = Some(rc);
        });
        Ok(Box::new(FakeChild {
            pid: self.0.next_pid.fetch_add(1, Ordering::SeqCst),
            code,
            stop,
        }))
    }
}

// ---- scripts ----

fn first_task(c: &mut Client) -> i64 {
    inbox(c)
        .iter()
        .find_map(|m| m["task_id"].as_i64())
        .expect("the launched agent has its task in its inbox")
}

fn complete() -> Script {
    Arc::new(|c, _| {
        let id = first_task(c);
        c.call(&Request::CompleteTask {
            id,
            result: json!("all done"),
            outcome: TaskStatus::Done,
        })
        .unwrap();
        0
    })
}

fn claim_and_complete() -> Script {
    Arc::new(|c, ctl| {
        *ctl.whoami.lock().unwrap() = Some(c.call(&Request::Whoami).unwrap());
        let id = first_task(c);
        c.call(&Request::UpdateTask {
            id,
            status: TaskStatus::Claimed,
            note: None,
        })
        .unwrap();
        c.call(&Request::CompleteTask {
            id,
            result: json!("claimed and done"),
            outcome: TaskStatus::Done,
        })
        .unwrap();
        0
    })
}

fn exit_silently() -> Script {
    Arc::new(|_, ctl| {
        std::fs::write(&ctl.log, "fake agent: giving up without a word\n").unwrap();
        1
    })
}

fn hang() -> Script {
    Arc::new(|_, ctl| {
        ctl.hang();
        0
    })
}

fn reply_to_first() -> Script {
    Arc::new(|c, _| {
        let id = inbox(c)[0]["id"].as_i64().unwrap();
        c.call(&Request::Reply {
            message_id: id,
            body: "woken and replying".into(),
        })
        .unwrap();
        0
    })
}

// ---- helpers ----

fn limits() -> LaunchLimits {
    LaunchLimits::default()
}

fn launch_env(sp: &FakeSpawner, l: LaunchLimits) -> Env {
    launch_env_git(sp, l, Arc::new(FakeRunner::default()))
}

fn launch_env_git(sp: &FakeSpawner, l: LaunchLimits, git: Arc<FakeRunner>) -> Env {
    env_with(BrokerOpts {
        spawner: Arc::new(sp.clone()),
        git,
        gh: Arc::new(FakeRunner::default()),
        tick: Duration::from_millis(50),
        limits_override: Some(l),
        programs_on_path: Some(vec![AgentKind::Claude, AgentKind::Codex]),
        ..BrokerOpts::default()
    })
}

fn store(env: &Env) -> Store {
    Store::open(&env.home.db_path()).unwrap()
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn delegate(c: &mut Client, to: &str, write: bool) -> i64 {
    c.call(&Request::DelegateTask {
        to: to.into(),
        title: "a job".into(),
        instructions: "do the job".into(),
        write,
        repo: None,
        base_branch: None,
    })
    .unwrap()["id"]
        .as_i64()
        .unwrap()
}

fn task_status(env: &Env, id: i64) -> TaskStatus {
    store(env).task(id).unwrap().status
}

fn launches(env: &Env, status: LaunchStatus) -> Vec<LaunchInfo> {
    store(env).launches_with_status(status).unwrap()
}

fn all_mail(c: &mut Client) -> Vec<Value> {
    c.call(&Request::Inbox {
        unread_only: false,
        limit: 100,
    })
    .unwrap()
    .as_array()
    .unwrap()
    .clone()
}

fn has_mail(c: &mut Client, needle: &str) -> bool {
    all_mail(c).iter().any(|m| {
        m["preview"].as_str().unwrap_or_default().contains(needle)
            || m["subject"].as_str().unwrap_or_default().contains(needle)
    })
}

// ---- tests ----

#[test]
fn task_to_offline_kind_launches_once() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("task done", || task_status(&env, t) == TaskStatus::Done);
    let ls = store(&env).launches_for_task(t).unwrap();
    assert_eq!(ls.len(), 1);
    assert_eq!(ls[0].mode, LaunchMode::Read);
    assert_eq!(ls[0].hop, 1);
    let cmds = sp.cmds();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].program, "codex");
    let want = format!("mcp_servers.agentlink.env.AGENTLINK_LAUNCH='{}'", ls[0].id);
    assert!(cmds[0].args.contains(&want), "{:?}", cmds[0].args);
    assert!(
        cmds[0]
            .args
            .last()
            .unwrap()
            .contains(&format!("task T{t} from claude@app#1"))
    );
    wait_until("result in requester inbox", || {
        all_mail(&mut claude)
            .iter()
            .any(|m| m["task_id"] == t && m["msg_type"] == "result")
    });
    wait_until("launch exited", || {
        store(&env).launch(ls[0].id).unwrap().status == LaunchStatus::Exited
    });
    let l = store(&env).launch(ls[0].id).unwrap();
    assert!(l.keep_until.is_some());
    assert_eq!(l.agent_id.as_deref(), Some("codex@app#1"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sp.cmds().len(), 1, "launched once");
}

#[test]
fn launched_agent_belongs_to_task_repo_and_can_claim() {
    let sp = FakeSpawner::new(claim_and_complete());
    let elsewhere = tempfile::tempdir().unwrap();
    *sp.0.repo_override.lock().unwrap() = Some(elsewhere.path().to_path_buf());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("task done", || task_status(&env, t) == TaskStatus::Done);
    let who = sp.0.whoami.lock().unwrap().clone().unwrap();
    assert_eq!(who["repo"], "app");
    assert_eq!(who["origin"], "launched");
    assert_eq!(
        store(&env).task(t).unwrap().assignee.as_deref(),
        who["id"].as_str()
    );
}

#[test]
fn exit_without_complete_fails_task() {
    let sp = FakeSpawner::new(exit_silently());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("task failed", || task_status(&env, t) == TaskStatus::Failed);
    let task = store(&env).task(t).unwrap();
    let result = task.result.unwrap();
    assert!(
        result["log_tail"]
            .as_str()
            .unwrap()
            .contains("giving up without a word"),
        "{result}"
    );
    assert!(result["error"].as_str().is_some());
    wait_until("failure notice", || {
        all_mail(&mut claude)
            .iter()
            .any(|m| m["task_id"] == t && m["msg_type"] == "result")
    });
}

#[test]
fn spawn_error_fails_task() {
    let sp = FakeSpawner::new(complete());
    *sp.0.fail.lock().unwrap() = Some(std::io::ErrorKind::NotFound);
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("task failed", || task_status(&env, t) == TaskStatus::Failed);
    let result = store(&env).task(t).unwrap().result.unwrap();
    assert!(
        result["error"].as_str().unwrap().contains("codex"),
        "{result}"
    );
    let l = &store(&env).launches_for_task(t).unwrap()[0];
    assert_eq!(l.status, LaunchStatus::Failed);
}

#[test]
fn third_launch_queues_until_slot_frees() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let ts: Vec<i64> = (0..3)
        .map(|_| delegate(&mut claude, "codex", false))
        .collect();
    wait_until("two running", || {
        launches(&env, LaunchStatus::Running).len() == 2
    });
    wait_until("third queued with reason", || {
        launches(&env, LaunchStatus::Queued)
            .first()
            .is_some_and(|l| l.reason.as_deref() == Some("2 launches already running"))
    });
    // A launch counts as running from admission; its process starts on its own thread.
    wait_until("two spawned", || sp.cmds().len() == 2);
    wait_until("queue notice", || {
        has_mail(&mut claude, "2 launches already running")
    });
    sp.release(0);
    wait_until("third running", || sp.cmds().len() == 3);
    assert_eq!(
        store(&env).launches_for_task(ts[2]).unwrap()[0].status,
        LaunchStatus::Running
    );
    sp.release_all();
}

#[test]
fn budget_queues_with_reason() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(
        &sp,
        LaunchLimits {
            per_hour: 1,
            ..limits()
        },
    );
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let a = delegate(&mut claude, "codex", false);
    wait_until("first done", || task_status(&env, a) == TaskStatus::Done);
    let b = delegate(&mut claude, "codex", false);
    wait_until("second queued", || {
        store(&env)
            .launches_for_task(b)
            .unwrap()
            .first()
            .is_some_and(|l| l.reason.as_deref() == Some("launch budget reached (1 per hour)"))
    });
    wait_until("first spawned", || sp.cmds().len() == 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sp.cmds().len(), 1, "the second waits for budget");
    wait_until("budget notice", || {
        has_mail(&mut claude, "launch budget reached")
    });
}

#[test]
fn pause_queues_then_resume_starts() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let t = delegate(&mut claude, "codex", false);
    wait_until("queued while paused", || {
        store(&env).launches_for_task(t).unwrap()[0]
            .reason
            .as_deref()
            == Some("paused")
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(sp.cmds().is_empty());
    claude.call(&Request::SetPaused { paused: false }).unwrap();
    wait_until("done after resume", || {
        task_status(&env, t) == TaskStatus::Done
    });
}

#[test]
fn hop_limit_refuses_launch() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut live, _) = register(&env, AgentKind::Claude, 1);
    // A launch at hop 3 that has already finished, to register as.
    live.call(&Request::SetPaused { paused: true }).unwrap();
    let s = store(&env);
    let repo = s.ensure_repo(&env.repo).unwrap();
    let l = s
        .insert_launch(NewLaunch {
            task_id: None,
            thread_id: 0,
            kind: AgentKind::Claude,
            repo_id: repo.id,
            mode: LaunchMode::Read,
            hop: 3,
            prompt: "p".into(),
            resume_of: None,
            workdir: None,
            worktree: None,
            branch: None,
            session_id: None,
            requester: "claude@app#1".into(),
            chat_id: None,
            member_id: None,
        })
        .unwrap();
    s.set_launch_ended(l.id, LaunchStatus::Exited, None, None, None)
        .unwrap();
    live.call(&Request::SetPaused { paused: false }).unwrap();
    let mut deep = Client::connect(&env.home).unwrap();
    let me = deep
        .call(&Request::Register {
            kind: AgentKind::Claude,
            repo_path: env.repo.clone(),
            parent_pid: 0,
            origin: Origin::Launched,
            launch_id: Some(l.id),
            previous_id: None,
        })
        .unwrap();
    assert_eq!(me["origin"], "launched");
    let t = delegate(&mut deep, "codex", false);
    wait_until("hop notice", || has_mail(&mut deep, "hop limit (3)"));
    assert!(has_mail(&mut deep, &format!("T{t} was not launched")));
    std::thread::sleep(Duration::from_millis(200));
    assert!(sp.cmds().is_empty());
    assert!(store(&env).launches_for_task(t).unwrap().is_empty());
}

#[test]
fn grace_fallback_hands_over_unclaimed_task() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(
        &sp,
        LaunchLimits {
            grace_min: 0,
            ..limits()
        },
    );
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let (mut codex, _) = register(&env, AgentKind::Codex, 2);
    let t = delegate(&mut claude, "codex", false);
    wait_until("handed over and done", || {
        task_status(&env, t) == TaskStatus::Done
    });
    assert_eq!(sp.cmds().len(), 1);
    assert!(has_mail(&mut codex, "was handed to a launched codex"));
    let assignee = store(&env).task(t).unwrap().assignee.unwrap();
    assert_ne!(assignee, "codex@app#1", "the live session didn't do it");
}

#[cfg(windows)]
#[test]
fn unsandboxed_write_queues_on_windows() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut codex, _) = register(&env, AgentKind::Codex, 1);
    let t = delegate(&mut codex, "claude", true);
    wait_until("queued for sandbox", || {
        store(&env).launches_for_task(t).unwrap()[0]
            .reason
            .as_deref()
            == Some(
                "write tasks need a sandbox, which claude lacks on this platform (set allow_unsandboxed_write)",
            )
    });
    assert_eq!(
        store(&env).launches_for_task(t).unwrap()[0].mode,
        LaunchMode::Write
    );
    assert!(sp.cmds().is_empty());
}

#[test]
fn wake_message_launches_read_mode() {
    let sp = FakeSpawner::new(reply_to_first());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude
        .call(&Request::Send {
            to: "codex".into(),
            body: "are you there?".into(),
            subject: Some("ping".into()),
            thread_id: None,
            wake: true,
        })
        .unwrap();
    wait_until("reply", || has_mail(&mut claude, "woken and replying"));
    let cmd = &sp.cmds()[0];
    assert!(
        cmd.args
            .windows(2)
            .any(|w| w[0] == "-c" && w[1] == "sandbox_mode='read-only'")
    );
    assert!(
        cmd.args
            .last()
            .unwrap()
            .contains("because claude@app#1 sent you a message")
    );
    wait_until("wake launch exited", || {
        !launches(&env, LaunchStatus::Exited).is_empty()
    });
    let l = launches(&env, LaunchStatus::Exited).remove(0);
    assert_eq!(l.mode, LaunchMode::Read);
    assert_eq!(l.task_id, None);
}

#[test]
fn plain_send_does_not_launch() {
    let sp = FakeSpawner::new(reply_to_first());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    send(&mut claude, "codex", "no wake");
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
}

// ---- milestone 2, task 6: resume, kill, cancel, gc ----

/// First run: record a Codex session id in the log and complete the task.
/// A resumed run (`exec resume …`): answer the newest unread message.
fn complete_then_answer() -> Script {
    Arc::new(|c, ctl| {
        if ctl.args.iter().any(|a| a == "resume") {
            let m = inbox(c).last().unwrap()["id"].as_i64().unwrap();
            c.call(&Request::Reply {
                message_id: m,
                body: "resumed and answering".into(),
            })
            .unwrap();
            return 0;
        }
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&ctl.log)
            .unwrap();
        writeln!(f, r#"{{"type":"thread.started","thread_id":"S1"}}"#).unwrap();
        let id = first_task(c);
        c.call(&Request::CompleteTask {
            id,
            result: json!("first pass"),
            outcome: TaskStatus::Done,
        })
        .unwrap();
        0
    })
}

#[test]
fn reply_resumes_launched_session() {
    let sp = FakeSpawner::new(complete_then_answer());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("first launch exited", || {
        store(&env)
            .launches_for_task(t)
            .unwrap()
            .first()
            .is_some_and(|l| l.status == LaunchStatus::Exited)
    });
    let first = store(&env).launches_for_task(t).unwrap().remove(0);
    assert_eq!(first.session_id.as_deref(), Some("S1"));
    let result = all_mail(&mut claude)
        .into_iter()
        .find(|m| m["task_id"] == t && m["msg_type"] == "result")
        .unwrap();
    claude
        .call(&Request::Reply {
            message_id: result["id"].as_i64().unwrap(),
            body: "one more question".into(),
        })
        .unwrap();
    wait_until("resumed answer", || {
        has_mail(&mut claude, "resumed and answering")
    });
    let cmds = sp.cmds();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[1].args[0..3], ["exec", "resume", "S1"]);
    assert!(cmds[1].args.last().unwrap().contains(&format!(
        "claude@app#1 posted a new message in thread {}",
        first.thread_id
    )));
    let ls = store(&env).launches_for_task(t).unwrap();
    assert_eq!(ls.len(), 2);
    assert_eq!(ls[1].resume_of, Some(first.id));
    assert_eq!(ls[1].agent_id, first.agent_id, "the session keeps its id");
}

#[test]
fn resume_skipped_when_agent_online() {
    let sp = FakeSpawner::new(complete_then_answer());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let (mut codex, codex_id) = register(&env, AgentKind::Codex, 2);
    let sent = send(
        &mut codex,
        "claude",
        "hello from a session that is still here",
    );
    let thread = sent["thread_id"].as_i64().unwrap();
    // As if that session had been launched and had finished, but it is online.
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let s = store(&env);
    let repo = s.ensure_repo(&env.repo).unwrap();
    let l = s
        .insert_launch(NewLaunch {
            task_id: None,
            thread_id: thread,
            kind: AgentKind::Codex,
            repo_id: repo.id,
            mode: LaunchMode::Read,
            hop: 1,
            prompt: "p".into(),
            resume_of: None,
            workdir: Some(env.repo.clone()),
            worktree: None,
            branch: None,
            session_id: Some("S9".into()),
            requester: "claude@app#1".into(),
            chat_id: None,
            member_id: None,
        })
        .unwrap();
    s.set_launch_agent(l.id, &codex_id).unwrap();
    s.set_launch_ended(
        l.id,
        LaunchStatus::Exited,
        None,
        None,
        Some(agentlink::model::now_ms() + 60_000),
    )
    .unwrap();
    claude.call(&Request::SetPaused { paused: false }).unwrap();
    let m = inbox(&mut claude)[0]["id"].as_i64().unwrap();
    claude
        .call(&Request::Reply {
            message_id: m,
            body: "you are online, no launch needed".into(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(sp.cmds().is_empty());
    assert!(has_mail(&mut codex, "no launch needed"));
}

#[test]
fn kill_ends_running_launch() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("running", || {
        launches(&env, LaunchStatus::Running).len() == 1
    });
    let mut human = Client::connect(&env.home).unwrap();
    let killed = human.call(&Request::Kill { task_id: t }).unwrap();
    let l = store(&env).launches_for_task(t).unwrap().remove(0);
    assert_eq!(killed, json!([l.id]));
    wait_until("killed", || {
        store(&env).launch(l.id).unwrap().status == LaunchStatus::Killed
    });
    let task = store(&env).task(t).unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert_eq!(task.result.unwrap()["error"], "killed by agentlink kill");
    wait_until("requester told", || {
        all_mail(&mut claude)
            .iter()
            .any(|m| m["task_id"] == t && m["msg_type"] == "result")
    });
}

#[test]
fn kill_unknown_task_is_not_found() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let mut human = Client::connect(&env.home).unwrap();
    assert_eq!(
        code_of(human.call(&Request::Kill { task_id: 99 })),
        agentlink::wire::ErrorCode::NotFound
    );
}

#[test]
fn cancel_kills_launch() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("running", || {
        launches(&env, LaunchStatus::Running).len() == 1
    });
    claude.call(&Request::CancelTask { id: t }).unwrap();
    let l = store(&env).launches_for_task(t).unwrap().remove(0);
    wait_until("killed", || {
        store(&env).launch(l.id).unwrap().status == LaunchStatus::Killed
    });
    assert_eq!(task_status(&env, t), TaskStatus::Cancelled);
}

#[test]
fn cancel_drops_queued_launch() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let t = delegate(&mut claude, "codex", false);
    claude.call(&Request::CancelTask { id: t }).unwrap();
    let l = store(&env).launches_for_task(t).unwrap().remove(0);
    assert_eq!(l.status, LaunchStatus::Killed);
    claude.call(&Request::SetPaused { paused: false }).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty());
}

#[test]
fn gc_removes_expired_worktree_only() {
    let sp = FakeSpawner::new(hang());
    let git = Arc::new(FakeRunner::default());
    let env = launch_env_git(&sp, limits(), Arc::clone(&git));
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let s = store(&env);
    let repo = s.ensure_repo(&env.repo).unwrap();
    let now = agentlink::model::now_ms();
    let add = |name: &str, keep: i64| {
        let wt = env.home.root.join("worktrees").join(name);
        let l = s
            .insert_launch(NewLaunch {
                task_id: None,
                thread_id: 0,
                kind: AgentKind::Codex,
                repo_id: repo.id,
                mode: LaunchMode::Write,
                hop: 1,
                prompt: "p".into(),
                resume_of: None,
                workdir: None,
                worktree: None,
                branch: None,
                session_id: None,
                requester: "claude@app#1".into(),
                chat_id: None,
                member_id: None,
            })
            .unwrap();
        s.set_launch_running(l.id, &wt, Some(&wt), None, 1, &wt.join("log"), None)
            .unwrap();
        s.set_launch_ended(l.id, LaunchStatus::Exited, None, None, Some(keep))
            .unwrap();
        wt
    };
    let old = add("T1", now - 1000);
    let fresh = add("T2", now + 60 * 60 * 1000);
    let mut human = Client::connect(&env.home).unwrap();
    let v = human.call(&Request::Gc).unwrap();
    assert_eq!(v["worktrees_removed"], 1, "{v}");
    assert_eq!(v["threads_pruned"], 0, "{v}");
    let calls = git.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.contains("worktree remove --force") && c.contains(old.to_str().unwrap())),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.contains(fresh.to_str().unwrap())),
        "{calls:?}"
    );
    // Already removed: a second gc has nothing to do.
    assert_eq!(human.call(&Request::Gc).unwrap()["worktrees_removed"], 0);
}

#[test]
fn get_task_lists_launches_and_list_agents_launchable() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("spawned", || {
        launches(&env, LaunchStatus::Running)
            .first()
            .is_some_and(|l| l.log_path.is_some())
    });
    let v = claude.call(&Request::GetTask { id: t }).unwrap();
    let ls = v["launches"].as_array().unwrap();
    assert_eq!(ls.len(), 1);
    assert_eq!(ls[0]["status"], "running");
    assert!(ls[0]["log_path"].as_str().unwrap().ends_with("log.txt"));
    let agents = claude.call(&Request::ListAgents).unwrap();
    assert_eq!(agents["launchable"], json!(["claude", "codex"]));
    sp.release_all();
}

// ---- whole-branch review fixes ----

#[test]
fn queued_launch_dropped_when_live_session_claims() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude.call(&Request::SetPaused { paused: true }).unwrap();
    let t = delegate(&mut claude, "codex", false);
    wait_until("queued", || {
        launches(&env, LaunchStatus::Queued)
            .first()
            .is_some_and(|l| l.reason.is_some())
    });
    let (mut codex, codex_id) = register(&env, AgentKind::Codex, 2);
    codex
        .call(&Request::UpdateTask {
            id: t,
            status: TaskStatus::Claimed,
            note: None,
        })
        .unwrap();
    claude.call(&Request::SetPaused { paused: false }).unwrap();
    wait_until("launch dropped", || {
        launches(&env, LaunchStatus::Queued).is_empty()
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(sp.cmds().is_empty(), "nothing started");
    let task = store(&env).task(t).unwrap();
    assert_eq!(task.status, TaskStatus::Claimed);
    assert_eq!(task.assignee.as_deref(), Some(codex_id.as_str()));
}

#[test]
fn exit_after_someone_else_claimed_does_not_fail_task() {
    let sp = FakeSpawner::new(hang());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("running", || {
        launches(&env, LaunchStatus::Running)
            .first()
            .is_some_and(|l| l.agent_id.is_some())
    });
    let (_codex, codex_id) = register(&env, AgentKind::Codex, 2);
    // As if that live session had claimed it just before the launch registered.
    store(&env)
        .set_task_status(t, TaskStatus::Claimed, Some(&codex_id))
        .unwrap();
    sp.release(0);
    wait_until("launch ended", || {
        launches(&env, LaunchStatus::Running).is_empty()
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(task_status(&env, t), TaskStatus::Claimed);
}

#[test]
fn send_to_kind_in_finished_thread_resumes_once_and_delivers() {
    let sp = FakeSpawner::new(complete_then_answer());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("first launch exited", || {
        store(&env)
            .launches_for_task(t)
            .unwrap()
            .first()
            .is_some_and(|l| l.status == LaunchStatus::Exited)
    });
    let thread = store(&env).task(t).unwrap().thread_id;
    claude
        .call(&Request::Send {
            to: "codex".into(),
            body: "a follow-up".into(),
            subject: None,
            thread_id: Some(thread),
            wake: true,
        })
        .unwrap();
    wait_until("resumed answer", || {
        has_mail(&mut claude, "resumed and answering")
    });
    std::thread::sleep(Duration::from_millis(300));
    let cmds = sp.cmds();
    assert_eq!(cmds.len(), 2, "one resume, no extra wake launch");
    assert_eq!(cmds[1].args[0..3], ["exec", "resume", "S1"]);
}

#[test]
fn message_to_someone_else_in_thread_does_not_resume() {
    let sp = FakeSpawner::new(complete_then_answer());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", false);
    wait_until("first launch exited", || {
        store(&env)
            .launches_for_task(t)
            .unwrap()
            .first()
            .is_some_and(|l| l.status == LaunchStatus::Exited)
    });
    let thread = store(&env).task(t).unwrap().thread_id;
    let (_other, other_id) = register(&env, AgentKind::Claude, 3);
    claude
        .call(&Request::Send {
            to: other_id,
            body: "not for codex".into(),
            subject: None,
            thread_id: Some(thread),
            wake: false,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(sp.cmds().len(), 1, "codex was not resumed");
}

#[test]
fn task_for_a_session_that_left_falls_back() {
    let sp = FakeSpawner::new(complete());
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let (codex, codex_id) = register(&env, AgentKind::Codex, 2);
    let t = delegate(&mut claude, "codex", false);
    assert_eq!(
        store(&env).task_message(t).unwrap().to.as_deref(),
        Some(codex_id.as_str())
    );
    drop(codex);
    wait_until("codex offline", || {
        !store(&env).agent(&codex_id).unwrap().online
    });
    // The grace period passes.
    let db = rusqlite::Connection::open(env.home.db_path()).unwrap();
    db.execute(
        "UPDATE messages SET created_at = created_at - 600000 WHERE task_id = ?1",
        [t],
    )
    .unwrap();
    wait_until("task done by a launch", || {
        task_status(&env, t) == TaskStatus::Done
    });
}

struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }
}

/// Opens the gate when dropped, so a failed test can't hang the broker.
struct Opener(Arc<Gate>);

impl Drop for Opener {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// A `gh` that blocks until the gate opens, then fails.
struct BlockingGh(Arc<Gate>);

impl agentlink::runner::CommandRunner for BlockingGh {
    fn run(&self, _: &str, _: &[&str]) -> std::io::Result<std::process::Output> {
        let mut open = self.0.0.lock().unwrap();
        while !*open {
            open = self.0.1.wait(open).unwrap();
        }
        Err(std::io::Error::other("gh unavailable"))
    }
}

#[test]
fn slow_review_prefetch_does_not_hold_up_other_launches() {
    let sp = FakeSpawner::new(complete());
    let gate = Arc::new(Gate(Mutex::new(false), Condvar::new()));
    let env = env_with(BrokerOpts {
        spawner: Arc::new(sp.clone()),
        git: Arc::new(FakeRunner::default()),
        gh: Arc::new(BlockingGh(Arc::clone(&gate))),
        tick: Duration::from_millis(50),
        limits_override: Some(limits()),
        programs_on_path: Some(vec![AgentKind::Claude, AgentKind::Codex]),
        ..BrokerOpts::default()
    });
    let _opener = Opener(Arc::clone(&gate));
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    claude
        .call(&Request::RequestReview {
            to: "codex".into(),
            pr: Some("12".into()),
            branch: None,
            focus: None,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let t = delegate(&mut claude, "codex", false);
    wait_until("the read task ran", || {
        task_status(&env, t) == TaskStatus::Done
    });
}

#[test]
fn spawn_failure_still_records_the_worktree() {
    let sp = FakeSpawner::new(complete());
    *sp.0.fail.lock().unwrap() = Some(std::io::ErrorKind::NotFound);
    let env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let t = delegate(&mut claude, "codex", true);
    wait_until("task failed", || task_status(&env, t) == TaskStatus::Failed);
    let l = &store(&env).launches_for_task(t).unwrap()[0];
    assert_eq!(
        l.worktree.as_deref(),
        Some(env.home.worktree_dir(t).as_path())
    );
}

#[test]
fn invalid_config_queues_launches_with_the_reason() {
    let sp = FakeSpawner::new(complete());
    let env = env_with_config(
        BrokerOpts {
            spawner: Arc::new(sp.clone()),
            git: Arc::new(FakeRunner::default()),
            gh: Arc::new(FakeRunner::default()),
            tick: Duration::from_millis(50),
            programs_on_path: Some(vec![AgentKind::Claude, AgentKind::Codex]),
            ..BrokerOpts::default()
        },
        Some("[profiles.review]\ncodex_sandbox = \"danger-full-access\"\n"),
    );
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    delegate(&mut claude, "codex", false);
    wait_until("queued with the reason", || {
        launches(&env, LaunchStatus::Queued)
            .first()
            .and_then(|l| l.reason.clone())
            .is_some_and(|r| r.contains("agentlink.toml"))
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(sp.cmds().is_empty());
}

#[test]
fn broker_shutdown_stops_running_launches() {
    let sp = FakeSpawner::new(hang());
    let mut env = launch_env(&sp, limits());
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    delegate(&mut claude, "codex", false);
    wait_until("running", || {
        launches(&env, LaunchStatus::Running)
            .first()
            .is_some_and(|l| l.pid.is_some())
    });
    drop(claude);
    env.broker.take().unwrap().shutdown();
    let stop = Arc::clone(&sp.0.stops.lock().unwrap()[0]);
    wait_until("child killed", || stop.load(Ordering::SeqCst));
}

#[test]
fn option_like_refs_are_rejected() {
    let env = env();
    let (mut claude, _) = register(&env, AgentKind::Claude, 1);
    let reviews = [
        (Some("--output=x"), None),
        (None, Some("-x")),
        (None, Some("--output=/tmp/x")),
    ];
    for (pr, branch) in reviews {
        let e = claude
            .call(&Request::RequestReview {
                to: "codex".into(),
                pr: pr.map(String::from),
                branch: branch.map(String::from),
                focus: None,
            })
            .unwrap_err();
        assert_eq!(
            agentlink::client::error_code(&e),
            Some(agentlink::wire::ErrorCode::Invalid),
            "{e:#}"
        );
    }
    let e = claude
        .call(&Request::DelegateTask {
            to: "codex".into(),
            title: "t".into(),
            instructions: "i".into(),
            write: true,
            repo: None,
            base_branch: Some("--orphan".into()),
        })
        .unwrap_err();
    assert_eq!(
        agentlink::client::error_code(&e),
        Some(agentlink::wire::ErrorCode::Invalid)
    );
}
