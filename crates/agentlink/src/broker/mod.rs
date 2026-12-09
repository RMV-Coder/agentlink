//! The broker daemon: owns the store, accepts local connections (one thread
//! each), and exits on `Shutdown` or after `idle_exit` with no connections.

mod handlers;
pub mod registry;
mod tasks;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use interprocess::local_socket::traits::Listener as _;
use interprocess::local_socket::traits::Stream as _;

use crate::ipc::{self, IpcStream, Listener};
use crate::paths::Home;
use crate::store::Store;
use crate::wire::{Request, Response, read_frame, write_frame};

pub use handlers::Conn;

#[derive(Debug, Clone)]
pub struct BrokerOpts {
    /// Exit after this long with zero connections.
    pub idle_exit: Duration,
}

impl Default for BrokerOpts {
    fn default() -> Self {
        BrokerOpts {
            idle_exit: Duration::from_secs(10 * 60),
        }
    }
}

/// Everything behind the one broker lock.
pub struct State {
    pub store: Store,
    pub registry: registry::Registry,
}

pub struct Shared {
    state: Mutex<State>,
    /// Notified on every new message (for `Wait`).
    pub cond: Condvar,
    shutdown: AtomicBool,
    conns: AtomicUsize,
    next_conn: AtomicU64,
    pub home: Home,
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

fn open_shared(home: &Home) -> Result<Arc<Shared>> {
    let store = Store::open(&home.db_path()).context("opening the agentlink database")?;
    store.reset_online()?;
    Ok(Arc::new(Shared {
        state: Mutex::new(State {
            store,
            registry: registry::Registry::default(),
        }),
        cond: Condvar::new(),
        shutdown: AtomicBool::new(false),
        conns: AtomicUsize::new(0),
        next_conn: AtomicU64::new(1),
        home: home.clone(),
    }))
}

/// Run the broker for `home` in this thread until shutdown or idle exit.
pub fn serve(home: Home, opts: BrokerOpts) -> Result<()> {
    let listener = ipc::listen(&home)?;
    let shared = open_shared(&home)?;
    accept_loop(&listener, &shared, &opts);
    Ok(())
}

/// Start a broker on a background thread (tests). Errors (e.g. `AddrInUse`)
/// are returned before the thread starts.
pub fn spawn_in_thread(home: Home, opts: BrokerOpts) -> Result<BrokerHandle> {
    let listener = ipc::listen(&home)?;
    let shared = open_shared(&home)?;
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
