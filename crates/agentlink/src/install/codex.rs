//! Codex: `[mcp_servers.agentlink]` in `config.toml`, hooks in `hooks.json`.

use anyhow::{Context, Result};
use toml_edit::{DocumentMut, Item, Table, value};

use super::hooksfile;
use super::{Paths, backup};

pub fn config_path(p: &Paths) -> std::path::PathBuf {
    p.codex_dir.join("config.toml")
}

pub fn hooks_path(p: &Paths) -> std::path::PathBuf {
    p.codex_dir.join("hooks.json")
}

fn read_doc(path: &std::path::Path) -> Result<DocumentMut> {
    match std::fs::read_to_string(path) {
        Ok(s) => s
            .parse::<DocumentMut>()
            .with_context(|| format!("{} is not valid TOML", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn install(p: &Paths) -> Result<()> {
    std::fs::create_dir_all(&p.codex_dir)?;
    let cfg = config_path(p);
    backup(&cfg)?;
    let mut doc = read_doc(&cfg)?;
    if !doc.contains_key("mcp_servers") {
        let mut t = Table::new();
        t.set_implicit(true);
        doc["mcp_servers"] = Item::Table(t);
    }
    let servers = doc["mcp_servers"]
        .as_table_mut()
        .context("mcp_servers must be a table")?;
    let mut ours = Table::new();
    ours["command"] = value(p.exe.to_string_lossy().as_ref());
    let mut args = toml_edit::Array::new();
    args.push("mcp");
    ours["args"] = value(args);
    ours["tool_timeout_sec"] = value(60);
    // agentlink's tools only exchange messages and tasks through the local
    // broker. Without this, `codex exec` cancels every call and interactive
    // Codex prompts before each one.
    ours["default_tools_approval_mode"] = value("approve");
    servers.insert("agentlink", Item::Table(ours));
    std::fs::write(&cfg, doc.to_string()).with_context(|| format!("writing {}", cfg.display()))?;

    let hooks = hooks_path(p);
    backup(&hooks)?;
    let mut v = hooksfile::read(&hooks)?;
    hooksfile::add_ours(&mut v, &p.exe, "codex", shell())?;
    hooksfile::write(&hooks, &v)
}

pub fn uninstall(p: &Paths) -> Result<()> {
    let cfg = config_path(p);
    if cfg.exists() {
        backup(&cfg)?;
        let mut doc = read_doc(&cfg)?;
        if let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_mut) {
            servers.remove("agentlink");
            if servers.is_empty() {
                doc.remove("mcp_servers");
            }
        }
        std::fs::write(&cfg, doc.to_string())?;
    }
    let hooks = hooks_path(p);
    if hooks.exists() {
        backup(&hooks)?;
        let mut v = hooksfile::read(&hooks)?;
        hooksfile::remove_ours(&mut v);
        hooksfile::write(&hooks, &v)?;
    }
    Ok(())
}

pub fn mcp_installed(p: &Paths) -> bool {
    read_doc(&config_path(p)).is_ok_and(|d| {
        d.get("mcp_servers")
            .and_then(|s| s.get("agentlink"))
            .is_some()
    })
}

/// Codex runs hook commands in PowerShell on Windows.
fn shell() -> hooksfile::Shell {
    if cfg!(windows) {
        hooksfile::Shell::PowerShell
    } else {
        hooksfile::Shell::Posix
    }
}

/// What `doctor` reports about agentlink's Codex hooks.
pub enum HooksState {
    Current,
    /// agentlink's entries are there but aren't what this build writes.
    Stale,
    Missing,
}

pub fn hooks_state(p: &Paths) -> HooksState {
    match hooksfile::read(&hooks_path(p)) {
        Ok(v) if hooksfile::has_current(&v, &p.exe, "codex", shell()) => HooksState::Current,
        Ok(v) if hooksfile::has_ours(&v) => HooksState::Stale,
        _ => HooksState::Missing,
    }
}
