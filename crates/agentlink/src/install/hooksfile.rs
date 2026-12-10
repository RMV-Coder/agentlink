//! Merging agentlink's hook entries into a Claude Code `settings.json` or a
//! Codex `hooks.json` (both use `{"hooks": {"<Event>": [{"hooks": [...]}]}}`).

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

/// (host event name, `agentlink hook` event argument)
pub const EVENTS: &[(&str, &str)] = &[
    ("Stop", "stop"),
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt-submit"),
];

/// Hook timeout written into the host config, in seconds.
pub const HOOK_TIMEOUT_S: u64 = 5;

/// The shell a host runs hook commands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// Claude Code (Git Bash on Windows).
    Posix,
    /// Codex on Windows: a command that starts with a quoted path is a parse
    /// error there, so it needs the call operator.
    PowerShell,
}

pub fn command(exe: &Path, event_arg: &str, tool: &str, shell: Shell) -> String {
    let exe = exe.display().to_string();
    match shell {
        Shell::Posix => format!("\"{exe}\" hook {event_arg} --tool {tool}"),
        // Single quotes: nothing in the path is expanded.
        Shell::PowerShell => format!(
            "& '{}' hook {event_arg} --tool {tool}",
            exe.replace('\'', "''")
        ),
    }
}

fn is_ours(cmd: &str) -> bool {
    cmd.contains(" hook ") && cmd.to_ascii_lowercase().contains("agentlink")
}

fn group_is_ours(group: &Value) -> bool {
    group["hooks"].as_array().is_some_and(|hs| {
        !hs.is_empty()
            && hs
                .iter()
                .all(|h| h["command"].as_str().is_some_and(is_ours))
    })
}

pub fn read(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} is not valid JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn write(path: &Path, v: &Value) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut s = serde_json::to_string_pretty(v)?;
    s.push('\n');
    std::fs::write(path, s).with_context(|| format!("writing {}", path.display()))
}

/// Remove our entries; drop events and the `hooks` key if they become empty.
pub fn remove_ours(v: &mut Value) {
    let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    for (event, _) in EVENTS {
        if let Some(groups) = hooks.get_mut(*event).and_then(Value::as_array_mut) {
            groups.retain(|g| !group_is_ours(g));
            if groups.is_empty() {
                hooks.remove(*event);
            }
        }
    }
    if hooks.is_empty() {
        v.as_object_mut().map(|o| o.remove("hooks"));
    }
}

/// Replace our entries with fresh ones for `exe`, keeping everything else.
pub fn add_ours(v: &mut Value, exe: &Path, tool: &str, shell: Shell) -> Result<()> {
    remove_ours(v);
    let obj = v
        .as_object_mut()
        .context("hook config root must be a JSON object")?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let hooks = hooks
        .as_object_mut()
        .context("\"hooks\" must be a JSON object")?;
    for (event, arg) in EVENTS {
        let groups = hooks.entry(*event).or_insert_with(|| json!([]));
        let groups = groups
            .as_array_mut()
            .with_context(|| format!("\"hooks.{event}\" must be an array"))?;
        groups.push(json!({ "hooks": [{
            "type": "command",
            "command": command(exe, arg, tool, shell),
            "timeout": HOOK_TIMEOUT_S,
        }]}));
    }
    Ok(())
}

pub fn has_ours(v: &Value) -> bool {
    EVENTS.iter().all(|(event, _)| {
        v["hooks"][*event]
            .as_array()
            .is_some_and(|gs| gs.iter().any(group_is_ours))
    })
}

/// Every event runs exactly the command this build writes (an install from
/// an older build, or of another exe, is not current).
pub fn has_current(v: &Value, exe: &Path, tool: &str, shell: Shell) -> bool {
    EVENTS.iter().all(|(event, arg)| {
        let want = command(exe, arg, tool, shell);
        v["hooks"][*event].as_array().is_some_and(|gs| {
            gs.iter().any(|g| {
                g["hooks"]
                    .as_array()
                    .is_some_and(|hs| hs.iter().any(|h| h["command"] == want.as_str()))
            })
        })
    })
}
