//! Claude Code: user-scope MCP registration via `claude mcp`, hooks in `settings.json`.

use std::path::Path;

use anyhow::Result;

use super::hooksfile;
use super::runner::CommandRunner;
use super::{Paths, backup};

pub fn settings_path(p: &Paths) -> std::path::PathBuf {
    p.claude_dir.join("settings.json")
}

pub fn install(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    // Remove first (ignoring failure) so a changed exe path is picked up.
    let _ = runner.run("claude", &["mcp", "remove", "--scope", "user", "agentlink"]);
    let exe = p.exe.to_string_lossy();
    let out = runner.run(
        "claude",
        &[
            "mcp",
            "add",
            "--scope",
            "user",
            "agentlink",
            "--",
            &exe,
            "mcp",
        ],
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "`claude mcp add` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let path = settings_path(p);
    backup(&path)?;
    let mut v = hooksfile::read(&path)?;
    hooksfile::add_ours(&mut v, &p.exe, "claude", hooksfile::Shell::Posix)?;
    hooksfile::write(&path, &v)
}

pub fn uninstall(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    let path = settings_path(p);
    if path.exists() {
        backup(&path)?;
        let mut v = hooksfile::read(&path)?;
        hooksfile::remove_ours(&mut v);
        hooksfile::write(&path, &v)?;
    }
    let _ = runner.run("claude", &["mcp", "remove", "--scope", "user", "agentlink"]);
    Ok(())
}

pub fn hooks_installed(settings: &Path) -> bool {
    hooksfile::read(settings)
        .map(|v| hooksfile::has_ours(&v))
        .unwrap_or(false)
}
