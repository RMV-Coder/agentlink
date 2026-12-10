//! Command lines for headless `claude -p` and `codex exec` runs, new or
//! resumed. Pure: nothing here touches the filesystem or spawns anything.
//!
//! On Windows both tools are npm `.cmd` shims, so every argument goes through
//! cmd.exe: arguments are single-line and free of cmd metacharacters, and JSON
//! is passed in files rather than inline.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde_json::json;

use crate::config::{Profile, check_value, sandbox_available};
use crate::model::AgentKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCmd {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// Written before the spawn.
    pub files: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone)]
pub struct CmdCtx<'a> {
    pub kind: AgentKind,
    pub profile: &'a Profile,
    /// The repo's `network` setting.
    pub network: bool,
    pub workdir: &'a Path,
    pub launch_dir: &'a Path,
    pub launch_id: i64,
    /// agentlink's data dir, passed to the launched `agentlink mcp`.
    pub home: &'a Path,
    /// The agentlink executable.
    pub exe: &'a Path,
    pub prompt: &'a str,
    /// Session id to resume, or `None` for a new session.
    pub resume: Option<&'a str>,
    /// From `[launch]`: the model to use, or `None` for the tool's default.
    pub model: Option<&'a str>,
    /// For a new Claude session: the id to give it.
    pub new_session_id: Option<&'a str>,
}

/// A fresh session id for a new Claude run.
pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

const CMD_META: &[char] = &['%', '"', '^', '&', '|', '<', '>', '\n', '\r'];

/// An argument must survive a Windows `.cmd` shim.
pub fn check_arg(a: &str) -> Result<()> {
    if let Some(c) = a.chars().find(|c| CMD_META.contains(c)) {
        bail!("launch argument {a:?} contains {c:?}, which can't be passed safely");
    }
    Ok(())
}

/// The prompt carries repo names and peer text: characters a `.cmd` shim
/// would misread become spaces rather than failing the launch.
fn safe_prompt(p: &str) -> String {
    p.chars()
        .map(|c| if CMD_META.contains(&c) { ' ' } else { c })
        .collect()
}

/// Variables from the host session that must not leak into a launched agent:
/// a `claude -p` that inherits them fails to authenticate.
pub fn host_session_vars(host_env: &[(String, String)]) -> Vec<String> {
    host_env
        .iter()
        .map(|(k, _)| k)
        .filter(|k| {
            k.starts_with("CLAUDE")
                || k.as_str() == "ANTHROPIC_BASE_URL"
                || (k.starts_with("CODEX_") && k.as_str() != "CODEX_HOME")
        })
        .cloned()
        .collect()
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// TOML literal string, for `codex -c key='value'`.
fn lit(v: &str) -> Result<String> {
    if v.contains('\'') {
        bail!("{v:?} contains a single quote, which codex -c can't take");
    }
    Ok(format!("'{v}'"))
}

pub fn build(ctx: &CmdCtx, host_env: &[(String, String)]) -> Result<LaunchCmd> {
    let home = path_str(ctx.home);
    let exe = path_str(ctx.exe);
    let launch = ctx.launch_id.to_string();
    let env_set = vec![
        ("AGENTLINK_HOME".to_string(), home.clone()),
        ("AGENTLINK_LAUNCH".to_string(), launch.clone()),
    ];
    let mut files = Vec::new();
    let (program, args) = match ctx.kind {
        AgentKind::Claude => {
            let mut args = vec![
                "-p".to_string(),
                safe_prompt(ctx.prompt),
                "--output-format".into(),
                "json".into(),
                "--permission-mode".into(),
                ctx.profile.claude_permission_mode.clone(),
            ];
            match (ctx.resume, ctx.new_session_id) {
                (Some(id), _) => args.extend(["--resume".into(), id.to_string()]),
                (None, Some(id)) => args.extend(["--session-id".into(), id.to_string()]),
                (None, None) => {}
            }
            if let Some(m) = ctx.model {
                args.extend(["--model".into(), m.to_string()]);
            }
            let mcp_path = ctx.launch_dir.join("mcp.json");
            let mcp = json!({ "mcpServers": { "agentlink": {
                "command": exe,
                "args": ["mcp"],
                "env": { "AGENTLINK_HOME": home, "AGENTLINK_LAUNCH": launch },
            }}});
            files.push((mcp_path.clone(), serde_json::to_string_pretty(&mcp)?));
            args.extend([
                // A review checkout belongs to the PR's author: never load
                // its project or local settings (hooks, permissions, env).
                "--setting-sources".into(),
                "user".into(),
                "--strict-mcp-config".into(),
                "--mcp-config".into(),
                path_str(&mcp_path),
            ]);
            if sandbox_available(AgentKind::Claude) {
                let settings_path = ctx.launch_dir.join("settings.json");
                let domains = if ctx.network { json!(["*"]) } else { json!([]) };
                let settings = json!({ "sandbox": {
                    "enabled": true,
                    "failIfUnavailable": true,
                    "allowUnsandboxedCommands": false,
                    "network": { "allowedDomains": domains, "strictAllowlist": true },
                }});
                files.push((
                    settings_path.clone(),
                    serde_json::to_string_pretty(&settings)?,
                ));
                args.extend(["--settings".into(), path_str(&settings_path)]);
            }
            // Each list goes after its own flag (the flags take several values).
            args.push("--allowedTools".into());
            args.extend(ctx.profile.claude_allowed_tools.iter().cloned());
            args.push("--disallowedTools".into());
            args.extend(ctx.profile.claude_disallowed_tools.iter().cloned());
            ("claude".to_string(), args)
        }
        AgentKind::Codex => {
            let mut args = vec!["exec".to_string()];
            if let Some(id) = ctx.resume {
                // A resumed thread keeps the folder and writable root it was
                // saved with, whatever the process cwd; `-C` given to `exec`
                // (before `resume`, which rejects it) moves both here.
                args.extend([
                    "-C".into(),
                    path_str(ctx.workdir),
                    "resume".into(),
                    id.to_string(),
                ]);
            }
            if let Some(m) = ctx.model {
                args.extend(["-m".into(), m.to_string()]);
            }
            // The sandbox is a config override: `exec resume` takes no `-s`.
            args.extend(["--json".into(), "--skip-git-repo-check".into()]);
            for c in [
                format!("sandbox_mode={}", lit(&ctx.profile.codex_sandbox)?),
                "approval_policy=never".to_string(),
                format!("mcp_servers.agentlink.command={}", lit(&exe)?),
                "mcp_servers.agentlink.args=['mcp']".to_string(),
                "mcp_servers.agentlink.default_tools_approval_mode=approve".to_string(),
                // Codex otherwise starts the turn while MCP servers are still
                // starting, and the agent concludes agentlink's tools are missing.
                "mcp_servers.agentlink.required=true".to_string(),
                format!("mcp_servers.agentlink.env.AGENTLINK_HOME={}", lit(&home)?),
                format!(
                    "mcp_servers.agentlink.env.AGENTLINK_LAUNCH={}",
                    lit(&launch)?
                ),
                format!("sandbox_workspace_write.network_access={}", ctx.network),
            ] {
                args.extend(["-c".into(), c]);
            }
            args.push(safe_prompt(ctx.prompt));
            ("codex".to_string(), args)
        }
        AgentKind::Other => bail!("agentlink can only launch claude or codex"),
    };
    for a in &args {
        check_arg(a)?;
        // Flags are where a bypass would be; values come from validated config.
        if a.starts_with('-') {
            check_value(a)?;
        }
    }
    Ok(LaunchCmd {
        program,
        args,
        cwd: ctx.workdir.to_path_buf(),
        env_set,
        env_remove: host_session_vars(host_env),
        files,
    })
}
