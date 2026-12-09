//! The broker daemon: owns the store, accepts local connections (one thread
//! each), and exits on `Shutdown` or after `idle_exit` with no connections.

pub mod chat;
mod handlers;
pub mod launches;
pub mod registry;
mod tasks;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use interprocess::local_socket::traits::Listener as _;
use interprocess::local_socket::traits::Stream as _;

use crate::config::{Config, LaunchLimits};
use crate::ipc::{self, IpcStream, Listener};
use crate::launch::spawn::{RealSpawner, Spawner};
use crate::model::AgentKind;
use crate::paths::Home;
use crate::runner::{CommandRunner, RealRunner};
use crate::store::Store;
use crate::wire::{Request, Response, read_frame, write_frame};

pub use handlers::Conn;

#[derive(Clone)]
pub struct BrokerOpts {
    /// Exit after this long with zero connections (and no launch queued or running).
    pub idle_exit: Duration,
    /// Starts launched agents.
    pub spawner: Arc<dyn Spawner>,
    /// Runs `git` for launch workspaces.
    pub git: Arc<dyn CommandRunner + Send + Sync>,
    /// Runs `gh` for review prefetch.
    pub gh: Arc<dyn CommandRunner + Send + Sync>,
    /// How often the launch queue is looked at.
    pub tick: Duration,
    /// Replaces `[launch]` from agentlink.toml (tests).
    pub limits_override: Option<LaunchLimits>,
    /// Tools that can be launched; `None` looks them up on PATH.
    pub programs_on_path: Option<Vec<AgentKind>>,
    /// Group chat: an open session counts as idle this long after its turn ended.
    pub idle_after: Duration,
    /// Where Claude Code and Codex keep their sessions.
    pub session_roots: crate::sessions::SessionRoots,
}

impl std::fmt::Debug for BrokerOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrokerOpts")
            .field("idle_exit", &self.idle_exit)
            .field("tick", &self.tick)
            .field("limits_override", &self.limits_override)
            .field("programs_on_path", &self.programs_on_path)
            .finish_non_exhaustive()
    }
}

impl Default for BrokerOpts {
    fn default() -> Self {
        BrokerOpts {
            idle_exit: Duration::from_secs(10 * 60),
            spawner: Arc::new(RealSpawner),
            git: Arc::new(RealRunner),
            gh: Arc::new(RealRunner),
            tick: Duration::from_secs(1),
            limits_override: None,
            programs_on_path: None,
            idle_after: Duration::from_secs(120),
            session_roots: crate::sessions::SessionRoots::from_env(),
        }
    }
}

/// Everything behind the one broker lock.
pub struct State {
    pub store: Store,
    pub registry: registry::Registry,
    /// agentlink.toml, read at start.
    pub cfg: Config,
    /// Kinds that can be launched (their tool is installed).
    pub programs: Vec<AgentKind>,
    /// Running launches to kill (`kill`, `cancel_task`); their supervisors do it.
    pub stopped: std::collections::HashSet<i64>,
    /// Why agentlink.toml could not be used: launches wait until it is fixed.
    pub cfg_error: Option<String>,
    /// Test override of `[launch]`, kept for config reloads.
    pub limits_override: Option<crate::config::LaunchLimits>,
    /// Group-chat settings.
    pub chat: chat::ChatCfg,
}

/// Which of claude / codex are installed.
fn detect_programs() -> Vec<AgentKind> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    [AgentKind::Claude, AgentKind::Codex]
        .into_iter()
        .filter(|k| crate::install::find_on_path(k.as_str(), &path).is_some())
        .collect()
}

pub struct Shared {
    state: Mutex<State>,
    /// Notified on every new message (for `Wait`).
    pub cond: Condvar,
    shutdown: AtomicBool,
    conns: AtomicUsize,
    next_conn: AtomicU64,
    pub home: Home,
    pub rt: launches::Runtime,
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.cond.notify_all();
    }
}

pub struct BrokerHandle {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl BrokerHandle {
    pub fn shutdown(mut self) {
        self.shared.request_shutdown();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.shared.request_shutdown();
    }
}

fn open_shared(home: &Home, opts: &BrokerOpts) -> Result<Arc<Shared>> {
    let store = Store::open(&home.db_path()).context("opening the agentlink database")?;
    store.reset_online()?;
    let (mut cfg, cfg_error) = match Config::load(home) {
        Ok(c) => (c, None),
        Err(e) => {
            eprintln!("agentlink broker: {e:#}; launches wait until it is fixed");
            (Config::default(), Some(format!("{e:#}")))
        }
    };
    if let Some(l) = &opts.limits_override {
        cfg.launch = l.clone();
    }
    let state = State {
        store,
        registry: registry::Registry::default(),
        cfg,
        programs: opts
            .programs_on_path
            .clone()
            .unwrap_or_else(detect_programs),
        stopped: std::collections::HashSet::new(),
        cfg_error,
        limits_override: opts.limits_override.clone(),
        chat: chat::ChatCfg {
            idle_after: opts.idle_after,
            roots: opts.session_roots.clone(),
            home: home.clone(),
        },
    };
    launches::recover(&state);
    Ok(Arc::new(Shared {
        state: Mutex::new(state),
        cond: Condvar::new(),
        shutdown: AtomicBool::new(false),
        conns: AtomicUsize::new(0),
        next_conn: AtomicU64::new(1),
        home: home.clone(),
        rt: launches::Runtime {
            spawner: Arc::clone(&opts.spawner),
            git: Arc::clone(&opts.git),
            gh: Arc::clone(&opts.gh),
            tick: opts.tick,
        },
    }))
}

fn start_ticker(shared: &Arc<Shared>) {
    let s = Arc::clone(shared);
    std::thread::spawn(move || launches::run_ticker(&s));
}

/// Run the broker for `home` in this thread until shutdown or idle exit.
pub fn serve(home: Home, opts: BrokerOpts) -> Result<()> {
    let listener = ipc::listen(&home)?;
    let shared = open_shared(&home, &opts)?;
    start_ticker(&shared);
    accept_loop(&listener, &shared, &opts);
    shared.request_shutdown();
    Ok(())
}

/// Start a broker on a background thread (tests). Errors (e.g. `AddrInUse`)
/// are returned before the thread starts.
pub fn spawn_in_thread(home: Home, opts: BrokerOpts) -> Result<BrokerHandle> {
    let listener = ipc::listen(&home)?;
    let shared = open_shared(&home, &opts)?;
    start_ticker(&shared);
    let s2 = Arc::clone(&shared);
    let join = std::thread::spawn(move || accept_loop(&listener, &s2, &opts));
    Ok(BrokerHandle {
        shared,
        join: Some(join),
    })
}

fn accept_loop(listener: &Listener, shared: &Arc<Shared>, opts: &BrokerOpts) {
    let mut idle_since = Instant::now();
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        match listener.inner.accept() {
            Ok(stream) => {
                // On macOS/BSD an accepted socket inherits the listener's
                // O_NONBLOCK, and interprocess only ever sets the flag, never
                // clears it. serve_conn needs blocking reads.
                if let Err(e) = stream.set_nonblocking(false) {
                    eprintln!("agentlink broker: dropping connection: {e}");
                    continue;
                }
                shared.conns.fetch_add(1, Ordering::SeqCst);
                let s = Arc::clone(shared);
                std::thread::spawn(move || {
                    serve_conn(&s, stream);
                    s.conns.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if shared.conns.load(Ordering::SeqCst) > 0 {
                    idle_since = Instant::now();
                } else if idle_since.elapsed() >= opts.idle_exit
                    && shared.lock().store.active_launches().unwrap_or(0) > 0
                {
                    // Launched agents still need the broker.
                    idle_since = Instant::now();
                } else if idle_since.elapsed() >= opts.idle_exit {
                    eprintln!("agentlink broker: idle for {:?}, exiting", opts.idle_exit);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                eprintln!("agentlink broker: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn serve_conn(shared: &Arc<Shared>, stream: IpcStream) {
    let mut rx = &stream;
    let mut tx = &stream;
    let mut conn = Conn::new(shared.next_conn.fetch_add(1, Ordering::SeqCst));
    loop {
        let req: Request = match read_frame(&mut rx) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                let _ = write_frame(
                    &mut tx,
                    &Response::Err {
                        code: crate::wire::ErrorCode::Invalid,
                        message: e.to_string(),
                    },
                );
                break;
            }
        };
        let resp = handlers::handle(shared, &mut conn, req);
        if write_frame(&mut tx, &resp).is_err() {
            break;
        }
    }
    handlers::disconnect(shared, &conn);
}
