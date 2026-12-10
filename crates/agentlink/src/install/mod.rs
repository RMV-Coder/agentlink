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
    /// agentlink's own data dir (where `agentlink.toml` lives).
    pub agentlink_home: PathBuf,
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
            agentlink_home: crate::paths::Home::resolve()?.root,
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
        format!(
            "agentlink: write the default launch profile to {} (kept if it exists):",
            p.agentlink_home.join("agentlink.toml").display()
        ),
        "    Reviewers: read the repo and read-only git; no edits, no network.".to_string(),
        "    Write tasks: edit, build and test in their own worktree on agentlink/<task>; no push."
            .to_string(),
        "    Headless agents never post to GitHub; network stays off unless `repos set <name> network=on`."
            .to_string(),
        "    No launch ever uses a permission-bypass flag.".to_string(),
        if cfg!(windows) {
            "    Claude Code has no sandbox on Windows; headless write tasks stay queued unless allow_unsandboxed_write = true."
                .to_string()
        } else {
            "    Write tasks run inside each tool's sandbox.".to_string()
        },
    ]
}

pub fn install(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    claude::install(p, runner).context("configuring Claude Code")?;
    codex::install(p).context("configuring Codex")?;
    crate::config::write_default_if_missing(&p.agentlink_home).context("writing agentlink.toml")?;
    Ok(())
}

pub fn uninstall(p: &Paths, runner: &dyn CommandRunner) -> Result<()> {
    codex::uninstall(p).context("removing Codex configuration")?;
    claude::uninstall(p, runner).context("removing Claude Code configuration")?;
    Ok(())
}

/// The first `program` (with `.exe` on Windows) in the directories of `path`.
///
/// Searches only `path`: on Windows, starting a bare program name also looks in
/// the running executable's own folder, which would make agentlink find itself.
pub fn find_on_path(program: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    // On Windows npm installs tools as `.cmd` shims.
    let files: Vec<String> = if cfg!(windows) {
        vec![format!("{program}.exe"), format!("{program}.cmd")]
    } else {
        vec![program.to_string()]
    };
    std::env::split_paths(path)
        .flat_map(|d| files.iter().map(move |f| d.join(f)))
        .find(|p| p.is_file())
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

/// `path_var` is the `PATH` to search for agentlink (the process's own when `None`).
pub fn doctor(
    p: &Paths,
    runner: &dyn CommandRunner,
    home: &crate::paths::Home,
    path_var: Option<std::ffi::OsString>,
) -> Vec<Check> {
    let mut out = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String, required: bool| {
        out.push(Check {
            name: name.into(),
            ok,
            detail,
            required,
        });
    };
    let found = path_var
        .or_else(|| std::env::var_os("PATH"))
        .and_then(|path| find_on_path("agentlink", &path));
    let detail = match &found {
        Some(f) => f.display().to_string(),
        None => "not found (optional: agentlink is registered by full path)".into(),
    };
    check("agentlink on PATH", found.is_some(), detail, false);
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
    let hooks_file = codex::hooks_path(p).display().to_string();
    let (ok, detail) = match codex::hooks_state(p) {
        codex::HooksState::Current => (
            true,
            format!("{hooks_file} (trust them once in Codex with /hooks)"),
        ),
        codex::HooksState::Stale => (
            false,
            format!(
                "{hooks_file} is from another agentlink: run `agentlink install`, \
                 then trust the hooks again in Codex with /hooks"
            ),
        ),
        codex::HooksState::Missing => (false, hooks_file),
    };
    check("Codex hooks", ok, detail, true);
    let broker = crate::client::Client::connect_or_spawn(home)
        .and_then(|mut c| c.call(&crate::wire::Request::Ping));
    check(
        "broker reachable",
        broker.is_ok(),
        broker.map_or_else(|e| format!("{e:#}"), |_| "ok".into()),
        true,
    );
    let (ok, _) = ran_ok(runner, "gh", &["auth", "status"]);
    check(
        "gh logged in",
        ok,
        if ok {
            "ok (reviews of PRs)".into()
        } else {
            "run: gh auth login".into()
        },
        false,
    );
    // Run as a launched agent would be: without this session's variables.
    let host_env: Vec<(String, String)> = std::env::vars().collect();
    let scrub = crate::launch::command::host_session_vars(&host_env);
    let ok = runner
        .run_without("claude", &["auth", "status"], &scrub)
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .is_some_and(|v| v["loggedIn"] == true);
    check(
        "claude logged in",
        ok,
        if ok {
            "ok".into()
        } else {
            "run: claude auth login".into()
        },
        false,
    );
    let (ok, _) = ran_ok(runner, "codex", &["login", "status"]);
    check(
        "codex logged in",
        ok,
        if ok {
            "ok".into()
        } else {
            "run: codex login".into()
        },
        false,
    );
    let path = crate::config::config_path(home);
    match crate::config::Config::load(home) {
        Ok(_) => check(
            "agentlink.toml",
            true,
            if path.exists() {
                format!("valid ({})", path.display())
            } else {
                "valid (no file: defaults)".into()
            },
            false,
        ),
        Err(e) => check("agentlink.toml", false, format!("{e:#}"), true),
    }
    out
}
