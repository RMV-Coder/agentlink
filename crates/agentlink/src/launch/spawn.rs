//! Starting launched agents as child processes, swappable in tests.

use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use super::command::LaunchCmd;

pub trait Spawner: Send + Sync {
    /// Write `cmd.files`, start the process with output going to `log`.
    fn spawn(&self, cmd: &LaunchCmd, log: &Path) -> io::Result<Box<dyn Child>>;
}

pub trait Child: Send {
    fn id(&self) -> u32;
    /// `Some(exit code)` once it has exited (-1 if killed by a signal).
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    fn kill(&mut self) -> io::Result<()>;
}

pub struct RealSpawner;

struct RealChild(std::process::Child);

impl Child for RealChild {
    fn id(&self) -> u32 {
        self.0.id()
    }
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.0.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }
    fn kill(&mut self) -> io::Result<()> {
        self.0.kill()
    }
}

fn command(program: &str, cmd: &LaunchCmd, log: &File) -> io::Result<Command> {
    let mut c = Command::new(program);
    c.args(&cmd.args)
        .current_dir(&cmd.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?));
    for k in &cmd.env_remove {
        c.env_remove(k);
    }
    for (k, v) in &cmd.env_set {
        c.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(c)
}

impl Spawner for RealSpawner {
    fn spawn(&self, cmd: &LaunchCmd, log: &Path) -> io::Result<Box<dyn Child>> {
        for (path, content) in &cmd.files {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, content)?;
        }
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log = File::create(log)?;
        let child = match command(&cmd.program, cmd, &log)?.spawn() {
            // npm installs `claude` / `codex` as `.cmd` shims on Windows.
            #[cfg(windows)]
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                command(&format!("{}.cmd", cmd.program), cmd, &log)?.spawn()
            }
            r => r,
        }
        .map_err(|e| io::Error::new(e.kind(), format!("starting {}: {e}", cmd.program)))?;
        Ok(Box::new(RealChild(child)))
    }
}
