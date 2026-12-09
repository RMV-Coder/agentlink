//! Running external commands (`claude`, `codex`, `gh`), swappable in tests.

use std::io;
use std::process::{Command, Output};

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output>;
}

/// Runs real programs. On Windows, falls back to `<program>.cmd` (npm shims).
pub struct RealRunner;

impl CommandRunner for RealRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        match Command::new(program).args(args).output() {
            #[cfg(windows)]
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Command::new(format!("{program}.cmd")).args(args).output()
            }
            r => r,
        }
    }
}

/// Records calls and reports success (tests).
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct FakeRunner {
    calls: std::sync::Mutex<Vec<String>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeRunner {
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{program} {}", args.join(" ")));
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        };
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        };
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}
