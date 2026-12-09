//! Client side of the broker protocol, with on-demand broker start.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::ipc::{self, IpcStream};
use crate::paths::Home;
use crate::wire::{ErrorCode, Request, Response, read_frame, write_frame};

/// A broker error carried inside an `anyhow::Error`.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct BrokerError {
    pub code: ErrorCode,
    pub message: String,
}

/// The broker's error code, if `e` is a broker error (not a transport failure).
pub fn error_code(e: &anyhow::Error) -> Option<ErrorCode> {
    e.downcast_ref::<BrokerError>().map(|b| b.code)
}

/// True if `e` is a transport (IO) failure rather than a broker answer.
pub fn is_transport(e: &anyhow::Error) -> bool {
    e.downcast_ref::<io::Error>().is_some()
}

pub struct Client {
    stream: IpcStream,
}

impl Client {
    /// Connect to a running broker; never starts one.
    pub fn connect(home: &Home) -> io::Result<Client> {
        Ok(Client {
            stream: ipc::connect(home)?,
        })
    }

    /// Connect, starting a broker from `$AGENTLINK_EXE` (or this executable) if none runs.
    pub fn connect_or_spawn(home: &Home) -> Result<Client> {
        let exe = match std::env::var_os("AGENTLINK_EXE") {
            Some(p) => p.into(),
            None => std::env::current_exe().context("locating the agentlink executable")?,
        };
        Self::connect_or_spawn_with(home, &exe)
    }

    /// Connect, starting `exe daemon` detached if no broker answers; waits up to 10 s.
    pub fn connect_or_spawn_with(home: &Home, exe: &Path) -> Result<Client> {
        if let Ok(c) = Self::connect(home) {
            return Ok(c);
        }
        let start = Instant::now();
        let mut child = spawn_daemon(home, exe)?;
        loop {
            match Self::connect(home) {
                Ok(c) => return Ok(c),
                Err(e) if start.elapsed() >= Duration::from_secs(10) => {
                    // Don't leave a late starter running unattended.
                    let _ = child.kill();
                    return Err(e).context("the agentlink broker did not start within 10 s");
                }
                Err(_) => {
                    // Our daemon exits at once if a broker that is still shutting
                    // down holds the lock; only then start another, so a slow
                    // duplicate can never outlive the one that won.
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        child = spawn_daemon(home, exe)?;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    /// Send one request; `Err(BrokerError)` for a broker refusal, `Err(io::Error)` on transport failure.
    pub fn call(&mut self, req: &Request) -> Result<Value> {
        write_frame(&mut &self.stream, req)?;
        match read_frame::<_, Response>(&mut &self.stream)? {
            Some(Response::Ok { data }) => Ok(data),
            Some(Response::Err { code, message }) => Err(BrokerError { code, message }.into()),
            None => Err(anyhow!(io::Error::from(io::ErrorKind::UnexpectedEof))),
        }
    }
}

/// Windows: stop child processes from inheriting this process's standard
/// handles. Without this the long-lived broker would hold the MCP server's
/// stdout pipe open and the host would never see EOF. `Command` still passes
/// the handles it is told to (it duplicates them for the child explicitly).
#[cfg(windows)]
fn make_std_handles_private() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle has no preconditions; SetHandleInformation only
        // changes the inherit flag of a handle we own (failure is ignored).
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn spawn_daemon(home: &Home, exe: &Path) -> Result<std::process::Child> {
    #[cfg(windows)]
    make_std_handles_private();
    std::fs::create_dir_all(home.log_dir())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.log_dir().join("daemon.log"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .arg("--home")
        .arg(&home.root)
        // Not the caller's directory: on Windows a process's working directory
        // can't be deleted or renamed, and the broker outlives the session.
        .current_dir(&home.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // Break away from the host's job object (so the broker outlives the
        // session that started it) when the job allows it; otherwise not.
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        if let Ok(child) = cmd.spawn() {
            return Ok(child);
        }
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().context("starting the agentlink broker")
}
