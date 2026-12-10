//! Where agentlink keeps its state: the per-user data dir, the SQLite file,
//! the broker socket name and the log dir.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// The per-user agentlink home. Tests point it at a tempdir via `AGENTLINK_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    pub root: PathBuf,
}

impl Home {
    /// `$AGENTLINK_HOME` if set, else [`Home::default_root`].
    pub fn resolve() -> Result<Home> {
        if let Some(root) = std::env::var_os("AGENTLINK_HOME") {
            return Ok(Home::at(PathBuf::from(root)));
        }
        Ok(Home::at(Home::default_root()?))
    }

    /// The home when `$AGENTLINK_HOME` isn't set.
    ///
    /// Windows: `%USERPROFILE%\.agentlink`. A packaged (MSIX) app such as
    /// the Claude desktop app redirects `AppData\Roaming` writes of every
    /// process it starts (agentlink's hooks and MCP server included) into its
    /// own package folder. Under `AppData` the data would then split by which
    /// app started the broker, and worktrees would be invisible to Codex's
    /// sandbox user. The profile folder itself is never redirected.
    ///
    /// Elsewhere: the platform data dir.
    pub fn default_root() -> Result<PathBuf> {
        if cfg!(windows) {
            let base = directories::BaseDirs::new()
                .context("could not determine the user's home directory")?;
            return Ok(base.home_dir().join(".agentlink"));
        }
        let dirs = directories::ProjectDirs::from("", "", "agentlink")
            .context("could not determine a per-user data directory")?;
        Ok(dirs.data_dir().to_path_buf())
    }

    pub fn at(root: PathBuf) -> Home {
        Home { root }
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("agentlink.db")
    }

    /// Namespaced socket name, unique per home so tests never collide with a
    /// real broker: `agentlink-<first 8 hex of FNV-1a(root)>`.
    pub fn socket_name(&self) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.root.to_string_lossy().as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("agentlink-{:08x}", (h >> 32) as u32)
    }

    pub fn log_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Per-launch files: log, MCP/settings JSON, fetched PR data.
    pub fn launch_dir(&self, launch_id: i64) -> PathBuf {
        self.root.join("launches").join(format!("L{launch_id}"))
    }

    /// The worktree a task's headless agents work in.
    pub fn worktree_dir(&self, task_id: i64) -> PathBuf {
        self.root.join("worktrees").join(format!("T{task_id}"))
    }

    /// A group chat's worktree (M3).
    pub fn chat_worktree_dir(&self, chat_id: i64) -> PathBuf {
        self.root.join("worktrees").join(format!("C{chat_id}"))
    }
}

/// The git top-level of `dir`, or `dir` itself.
pub fn repo_root_of(dir: &std::path::Path) -> PathBuf {
    std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| dir.to_path_buf())
}
