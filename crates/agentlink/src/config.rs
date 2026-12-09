//! `agentlink.toml`: launch limits and the permission profiles headless
//! agents run under (spec §7.3, §7.5). Only the human edits this file; no MCP
//! tool can change it. Values that would bypass a tool's own permission
//! checks are rejected.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::AgentKind;
use crate::paths::Home;

/// Substrings (case-insensitive) that no profile value may contain.
pub const FORBIDDEN: &[&str] = &[
    "dangerously",
    "danger-full-access",
    "bypasspermissions",
    "yolo",
];

const SANDBOXES: &[&str] = &["read-only", "workspace-write"];
const MODES: &[&str] = &["dontAsk", "default", "plan"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub launch: LaunchLimits,
    pub profiles: Profiles,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchLimits {
    pub max_concurrent: usize,
    pub per_hour: usize,
    pub timeout_min: u64,
    pub grace_min: u64,
    pub keep_days: u64,
    pub max_hop: u32,
    pub retention_days: u64,
    pub allow_unsandboxed_write: bool,
    /// Model for headless `codex exec` (`-m`); unset uses Codex's own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_model: Option<String>,
    /// Model for headless `claude -p` (`--model`); unset uses Claude Code's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
}

impl Default for LaunchLimits {
    fn default() -> Self {
        LaunchLimits {
            max_concurrent: 2,
            per_hour: 10,
            timeout_min: 30,
            grace_min: 3,
            keep_days: 7,
            max_hop: 3,
            retention_days: 30,
            allow_unsandboxed_write: false,
            codex_model: None,
            claude_model: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profiles {
    pub review: Profile,
    pub write: Profile,
    pub read: Profile,
}

impl Default for Profiles {
    fn default() -> Self {
        Profiles {
            review: Profile::review(),
            write: Profile::write(),
            read: Profile::review(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub codex_sandbox: String,
    pub claude_permission_mode: String,
    pub claude_allowed_tools: Vec<String>,
    pub claude_disallowed_tools: Vec<String>,
}

const REVIEW_ALLOWED: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "mcp__agentlink",
    "Bash(git log *)",
    "Bash(git show *)",
    "Bash(git diff *)",
    "Bash(git blame *)",
    "Bash(git status)",
];
const REVIEW_DENIED: &[&str] = &[
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Bash(git push *)",
    "Bash(gh *)",
];
const WRITE_EXTRA: &[&str] = &[
    "Edit",
    "Write",
    "Bash(git add *)",
    "Bash(git commit *)",
    "Bash(cargo build *)",
    "Bash(cargo test *)",
    "Bash(cargo check *)",
    "Bash(npm test *)",
    "Bash(npm run *)",
    "Bash(pytest *)",
    "Bash(go test *)",
    "Bash(go build *)",
];
const WRITE_DENIED: &[&str] = &[
    "WebFetch",
    "WebSearch",
    "Bash(git push *)",
    "Bash(gh *)",
    "Bash(curl *)",
    "Bash(wget *)",
    "Bash(npm install *)",
    "Bash(pip install *)",
];

fn strings(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| (*x).to_string()).collect()
}

impl Profile {
    fn review() -> Profile {
        Profile {
            codex_sandbox: "read-only".into(),
            claude_permission_mode: "dontAsk".into(),
            claude_allowed_tools: strings(REVIEW_ALLOWED),
            claude_disallowed_tools: strings(REVIEW_DENIED),
        }
    }

    fn write() -> Profile {
        let mut allowed = strings(REVIEW_ALLOWED);
        allowed.extend(strings(WRITE_EXTRA));
        Profile {
            codex_sandbox: "workspace-write".into(),
            claude_permission_mode: "dontAsk".into(),
            claude_allowed_tools: allowed,
            claude_disallowed_tools: strings(WRITE_DENIED),
        }
    }

    fn validate(&self, name: &str) -> Result<()> {
        let all = std::iter::once(&self.codex_sandbox)
            .chain(std::iter::once(&self.claude_permission_mode))
            .chain(&self.claude_allowed_tools)
            .chain(&self.claude_disallowed_tools);
        for v in all {
            check_value(v).with_context(|| format!("profiles.{name}"))?;
        }
        if !SANDBOXES.contains(&self.codex_sandbox.as_str()) {
            bail!(
                "profiles.{name}.codex_sandbox = {:?}: use one of {SANDBOXES:?}",
                self.codex_sandbox
            );
        }
        if !MODES.contains(&self.claude_permission_mode.as_str()) {
            bail!(
                "profiles.{name}.claude_permission_mode = {:?}: use one of {MODES:?}",
                self.claude_permission_mode
            );
        }
        Ok(())
    }
}

/// Fails if `v` contains a forbidden (bypass) word.
pub fn check_value(v: &str) -> Result<()> {
    let lower = v.to_ascii_lowercase();
    if let Some(bad) = FORBIDDEN.iter().find(|f| lower.contains(*f)) {
        bail!("{v:?} is not allowed (contains {bad:?}: agentlink never bypasses permissions)");
    }
    Ok(())
}

impl Config {
    /// `<home>/agentlink.toml`, or the defaults when it doesn't exist.
    pub fn load(home: &Home) -> Result<Config> {
        let path = config_path(home);
        let cfg = match std::fs::read_to_string(&path) {
            Ok(s) => parse_over_defaults(&s)
                .with_context(|| format!("{} is not a valid agentlink config", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        cfg.validate()
            .with_context(|| format!("in {}", path.display()))?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        self.profiles.review.validate("review")?;
        self.profiles.write.validate("write")?;
        self.profiles.read.validate("read")?;
        for m in [&self.launch.codex_model, &self.launch.claude_model]
            .into_iter()
            .flatten()
        {
            check_value(m).context("launch")?;
        }
        if self.launch.max_concurrent == 0 {
            bail!("launch.max_concurrent must be at least 1");
        }
        Ok(())
    }
}

/// Parse `text` as a partial config laid over the defaults, so a file that
/// sets one key of a profile keeps that profile's other defaults.
fn parse_over_defaults(text: &str) -> Result<Config> {
    let user: toml::Table = toml::from_str(text)?;
    let mut base = toml::Table::try_from(Config::default())?;
    merge(&mut base, user);
    Ok(Config::deserialize(toml::Value::Table(base))?)
}

fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

pub fn config_path(home: &Home) -> PathBuf {
    home.root.join("agentlink.toml")
}

/// Write the default config to `<root>/agentlink.toml` unless a file is already there.
pub fn write_default_if_missing(root: &std::path::Path) -> Result<bool> {
    let path = root.join("agentlink.toml");
    if path.exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(root)?;
    std::fs::write(&path, default_toml()).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// Whether `tool` can sandbox a headless run's commands on this platform.
/// Claude Code's sandbox (the only thing that blocks network for its Bash
/// commands) does not run on native Windows.
pub fn sandbox_available(tool: AgentKind) -> bool {
    match tool {
        AgentKind::Claude => !cfg!(windows),
        _ => true,
    }
}

fn list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("  \"{s}\",")).collect();
    format!("[\n{}\n]", inner.join("\n"))
}

fn profile_toml(name: &str, p: &Profile) -> String {
    format!(
        "[profiles.{name}]\ncodex_sandbox = \"{}\"\nclaude_permission_mode = \"{}\"\nclaude_allowed_tools = {}\nclaude_disallowed_tools = {}\n",
        p.codex_sandbox,
        p.claude_permission_mode,
        list(&p.claude_allowed_tools),
        list(&p.claude_disallowed_tools)
    )
}

/// The default `agentlink.toml`, with comments.
pub fn default_toml() -> String {
    let d = Config::default();
    let l = &d.launch;
    format!(
        "# agentlink: limits and permissions for agents the broker starts headless.\n\
         # Only you edit this file. Values that bypass a tool's permission checks are rejected.\n\
         \n\
         [launch]\n\
         max_concurrent = {}      # headless agents running at once\n\
         per_hour = {}           # launches per rolling hour; more queue\n\
         timeout_min = {}        # a launch is stopped after this long\n\
         grace_min = {}           # an unclaimed task in a live session falls back to a launch after this\n\
         keep_days = {}           # how long a finished launch can be resumed (and its worktree kept)\n\
         max_hop = {}             # an agent started by a chain this deep can't start another\n\
         retention_days = {}     # closed threads older than this are deleted\n\
         allow_unsandboxed_write = {}  # run headless write tasks where the tool has no sandbox (Claude on Windows)\n\
         # codex_model = \"...\"     # model for headless codex (default: codex's own)\n\
         # claude_model = \"...\"    # model for headless claude (default: Claude Code's own)\n\
         \n\
         # Reviewers: read the repo, read-only git, no edits, no network.\n\
         {}\n\
         # Write tasks: edit and build/test inside their own worktree; no push, no network.\n\
         {}\n\
         # Read-only tasks and wake-ups.\n\
         {}",
        l.max_concurrent,
        l.per_hour,
        l.timeout_min,
        l.grace_min,
        l.keep_days,
        l.max_hop,
        l.retention_days,
        l.allow_unsandboxed_write,
        profile_toml("review", &d.profiles.review),
        profile_toml("write", &d.profiles.write),
        profile_toml("read", &d.profiles.read),
    )
}
