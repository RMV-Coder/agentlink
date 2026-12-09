//! `agentlink install` / `uninstall` / `doctor` (spec §9).

pub mod claude;
pub mod codex;
pub mod hooksfile;
pub mod runner;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use runner::CommandRunner;

/// Where each tool keeps its config, and the agentlink binary to register.
#[derive(Debug, Clone)]
pub struct Paths {
    pub claude_dir: PathBuf,
    pub codex_dir: PathBuf,
    pub exe: PathBuf,
}

impl Paths {
    /// `$CLAUDE_CONFIG_DIR` or `~/.claude`; `$CODEX_HOME` or `~/.codex`; this executable.
    pub fn detect() -> Result<Paths> {
        let home = directories::BaseDirs::new()
            .context("no home directory")?
            .home_dir()
            .to_path_buf();
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map_or_else(|| home.join(".claude"), PathBuf::from);
        let codex_dir =
            std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
        let exe = std::env::current_exe().context("locating agentlink")?;
        let exe = crate::store::canonical_path(&exe).unwrap_or(exe);
        Ok(Paths {
            claude_dir,
            codex_dir,
            exe,
        })
    }
}

/// Copy `path` to `<path>.agentlink-bak` unless it doesn't exist or a backup already does.
pub fn backup(path: &Path) -> Result<()> {
    let mut bak = path.as_os_str().to_owned();
    bak.push(".agentlink-bak");
    let bak = PathBuf::from(bak);
    if path.exists() && !bak.exists() {
        std::fs::copy(path, &bak).with_context(|| format!("backing up {}", path.display()))?;
    }
    Ok(())
}

/// Human-readable list of what `install` changes.
pub fn plan(p: &Paths) -> Vec<String> {
    vec![
        format!(
            "Claude Code: register MCP server \"agentlink\" (user scope) → \"{}\" mcp",
            p.exe.display()
        ),
        format!(
            "Claude Code: add Stop / SessionStart / UserPromptSubmit hooks to {}",
            claude::settings_path(p).display()
        ),
        format!(
            "Codex: add [mcp_servers.agentlink] to {}",
            codex::config_path(p).display()
        ),
        format!(
            "Codex: add Stop / SessionStart / UserPromptSubmit hooks to {}",
            codex::hooks_path(p).display()
        ),
        "Each edited file is backed up once to <file>.agentlink-bak.".to_string(),
    ]
}

pub fn install(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    claude::install(p, runner).context("configuring Claude Code")?;
    codex::install(p).context("configuring Codex")?;
    Ok(())
}

pub fn uninstall(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    codex::uninstall(p).context("removing Codex configuration")?;
    claude::uninstall(p, runner).context("removing Claude Code configuration")?;
    Ok(())
}

/// One `doctor` line.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub required: bool,
}

fn ran_ok(runner: &dyn CommandRunner, program: &str, args: &[&str]) -> (bool, String) {
    match runner.run(program, args) {
        Ok(o) if o.status.success() => (
            true,
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        ),
        Ok(o) => (
            false,
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        ),
        Err(e) => (false, e.to_string()),
    }
}

pub fn doctor(p: &Paths, runner: &dyn CommandRunner, home: &crate::paths::Home) -> Vec<Check> {
    let mut out = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String, required: bool| {
        out.push(Check {
            name: name.into(),
            ok,
            detail,
            required,
        });
    };
    let on_path = runner
        .run("agentlink", &["--version"])
        .is_ok_and(|o| o.status.success());
    check(
        "agentlink on PATH",
        on_path,
        p.exe.display().to_string(),
        false,
    );
    let (ok, d) = ran_ok(runner, "claude", &["--version"]);
    check("claude installed", ok, d, false);
    let (ok, d) = ran_ok(runner, "claude", &["mcp", "get", "agentlink"]);
    check(
        "Claude Code MCP registration",
        ok,
        if ok { "registered".into() } else { d },
        true,
    );
    let ok = claude::hooks_installed(&claude::settings_path(p));
    check(
        "Claude Code hooks",
        ok,
        claude::settings_path(p).display().to_string(),
        true,
    );
    let (ok, d) = ran_ok(runner, "codex", &["--version"]);
    check("codex installed", ok, d, false);
    check(
        "Codex MCP registration",
        codex::mcp_installed(p),
        codex::config_path(p).display().to_string(),
        true,
    );
    check(
        "Codex hooks",
        codex::hooks_installed(p),
        format!(
            "{} (trust them once in Codex with /hooks)",
            codex::hooks_path(p).display()
        ),
        true,
    );
    let broker = crate::client::Client::connect_or_spawn(home)
        .and_then(|mut c| c.call(&crate::wire::Request::Ping));
    check(
        "broker reachable",
        broker.is_ok(),
        broker.map_or_else(|e| format!("{e:#}"), |_| "ok".into()),
        true,
    );
    let (ok, d) = ran_ok(runner, "gh", &["auth", "status"]);
    check("gh signed in (for reviews)", ok, d, false);
    out
}
