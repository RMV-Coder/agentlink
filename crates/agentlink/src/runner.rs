//! Running external commands (`claude`, `codex`, `gh`), swappable in tests.

use std::io;
use std::process::{Command, Output};

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output>;

    /// Like `run`, without the named environment variables.
    fn run_without(&self, program: &str, args: &[&str], remove: &[String]) -> io::Result<Output> {
        let _ = remove;
        self.run(program, args)
    }
}

/// Runs real programs. On Windows, falls back to `<program>.cmd` (npm shims).
pub struct RealRunner;

impl CommandRunner for RealRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        self.run_without(program, args, &[])
    }

    fn run_without(&self, program: &str, args: &[&str], remove: &[String]) -> io::Result<Output> {
        let output = |p: &str| {
            let mut c = Command::new(p);
            c.args(args);
            for k in remove {
                c.env_remove(k);
            }
            c.output()
        };
        match output(program) {
            #[cfg(windows)]
            Err(e) if e.kind() == io::ErrorKind::NotFound => output(&format!("{program}.cmd")),
            r => r,
        }
    }
}

/// Records calls and reports success with empty output, unless a scripted
/// reply matches the call (tests).
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct FakeRunner {
    calls: std::sync::Mutex<Vec<String>>,
    /// `(prefix of "program args…", exit code, stdout)`; the first match wins.
    replies: Vec<(String, i32, String)>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeRunner {
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// Reply to calls starting with `prefix` with `code` and `stdout`.
    pub fn reply(mut self, prefix: &str, code: i32, stdout: &str) -> Self {
        self.replies
            .push((prefix.to_string(), code, stdout.to_string()));
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        let call = format!("{program} {}", args.join(" "));
        self.calls.lock().unwrap().push(call.clone());
        let (code, stdout) = self
            .replies
            .iter()
            .find(|(p, _, _)| call.starts_with(p.as_str()))
            .map_or((0, String::new()), |(_, c, o)| (*c, o.clone()));
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code.cast_unsigned())
        };
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code << 8)
        };
        Ok(Output {
            status,
            stdout: stdout.into_bytes(),
            stderr: Vec::new(),
        })
    }
}
