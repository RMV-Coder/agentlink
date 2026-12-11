//! A fake launched agent: a thread that registers with the broker as the
//! launch and runs a script (tests with the `test-support` feature).
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentlink::client::Client;
use agentlink::launch::command::LaunchCmd;
use agentlink::launch::spawn::{Child, Spawner};
use agentlink::model::{AgentKind, Origin};
use agentlink::paths::Home;
use agentlink::wire::Request;
use serde_json::Value;

// ---- a fake agent process: a thread that talks to the broker ----

pub struct Ctl {
    pub stop: Arc<AtomicBool>,
    /// The launch's command-line arguments.
    pub args: Vec<String>,
    pub log: PathBuf,
    /// The directory the launch runs in.
    pub cwd: PathBuf,
    /// The launched agent's whoami, recorded by scripts that check it.
    pub whoami: Arc<Mutex<Option<Value>>>,
    /// `$AGENTLINK_LAUNCH`.
    pub launch_id: i64,
    /// `$AGENTLINK_HOME`.
    pub home: PathBuf,
}

impl Ctl {
    pub fn hang(&self) {
        while !self.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub type Script = Arc<dyn Fn(&mut Client, &Ctl) -> i32 + Send + Sync>;

pub struct FakeChild {
    pub pid: u32,
    pub code: Arc<Mutex<Option<i32>>>,
    pub stop: Arc<AtomicBool>,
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
pub struct FakeSpawner(pub Arc<Inner>);

pub struct Inner {
    pub script: Script,
    pub cmds: Mutex<Vec<LaunchCmd>>,
    pub stops: Mutex<Vec<Arc<AtomicBool>>>,
    pub fail: Mutex<Option<std::io::ErrorKind>>,
    /// Register from this directory instead of the launch's workdir.
    pub repo_override: Mutex<Option<PathBuf>>,
    pub whoami: Arc<Mutex<Option<Value>>>,
    pub next_pid: AtomicU32,
}

impl FakeSpawner {
    pub fn new(script: Script) -> FakeSpawner {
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
    pub fn cmds(&self) -> Vec<LaunchCmd> {
        self.0.cmds.lock().unwrap().clone()
    }
    /// Let the `i`th spawned child (a hanging one) exit.
    pub fn release(&self, i: usize) {
        self.0.stops.lock().unwrap()[i].store(true, Ordering::SeqCst);
    }
    pub fn release_all(&self) {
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

pub fn env_of(cmd: &LaunchCmd, key: &str) -> String {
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
            cwd: cmd.cwd.clone(),
            whoami: Arc::clone(&self.0.whoami),
            launch_id,
            home: PathBuf::from(env_of(cmd, "AGENTLINK_HOME")),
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
