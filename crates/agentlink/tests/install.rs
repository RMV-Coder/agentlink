#![cfg(feature = "test-support")]

use std::path::{Path, PathBuf};

use agentlink::install::runner::FakeRunner;
use agentlink::install::{Paths, install, uninstall};
use serde_json::{Value, json};

#[cfg(windows)]
const EXE: &str = r"C:\Program Files\agent link\agentlink.exe";
#[cfg(not(windows))]
const EXE: &str = "/opt/agent link/agentlink";

struct Dirs {
    _t: tempfile::TempDir,
    paths: Paths,
}

fn dirs() -> Dirs {
    let t = tempfile::tempdir().unwrap();
    let claude = t.path().join("claude");
    let codex = t.path().join("codex");
    std::fs::create_dir_all(&claude).unwrap();
    std::fs::create_dir_all(&codex).unwrap();
    Dirs {
        paths: Paths {
            claude_dir: claude,
            codex_dir: codex,
            exe: PathBuf::from(EXE),
            agentlink_home: t.path().join("agentlink"),
        },
        _t: t,
    }
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn commands(v: &Value, event: &str) -> Vec<String> {
    v["hooks"][event]
        .as_array()
        .map(|groups| {
            groups
                .iter()
                .flat_map(|g| g["hooks"].as_array().cloned().unwrap_or_default())
                .map(|h| h["command"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn install_preserves_existing_and_quotes_path() {
    let d = dirs();
    let settings = d.paths.claude_dir.join("settings.json");
    std::fs::write(
        &settings,
        json!({ "model": "x", "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "other" }] }] } })
            .to_string(),
    )
    .unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let v = read_json(&settings);
    assert_eq!(v["model"], "x");
    let stop = commands(&v, "Stop");
    assert_eq!(stop.len(), 2, "{stop:?}");
    assert_eq!(stop[0], "other");
    assert!(
        stop[1].starts_with('"') && stop[1].contains(EXE),
        "{}",
        stop[1]
    );
    assert!(stop[1].ends_with("hook stop --tool claude"), "{}", stop[1]);
    assert!(commands(&v, "SessionStart")[0].ends_with("hook session-start --tool claude"));
    assert!(commands(&v, "UserPromptSubmit")[0].ends_with("hook prompt-submit --tool claude"));
    let codex_hooks = read_json(&d.paths.codex_dir.join("hooks.json"));
    assert!(commands(&codex_hooks, "Stop")[0].ends_with("hook stop --tool codex"));
}

#[test]
fn install_is_idempotent() {
    let d = dirs();
    let runner = FakeRunner::default();
    install(&d.paths, &runner).unwrap();
    install(&d.paths, &runner).unwrap();
    let v = read_json(&d.paths.claude_dir.join("settings.json"));
    for ev in ["Stop", "SessionStart", "UserPromptSubmit"] {
        assert_eq!(commands(&v, ev).len(), 1, "{ev}");
    }
    let calls = runner.calls();
    let adds = calls.iter().filter(|c| c.contains("mcp add")).count();
    let removes = calls.iter().filter(|c| c.contains("mcp remove")).count();
    assert_eq!((adds, removes), (2, 2), "{calls:?}");
    let add = calls.iter().find(|c| c.contains("mcp add")).unwrap();
    assert!(
        add.starts_with("claude mcp add --scope user agentlink -- "),
        "{add}"
    );
    assert!(add.ends_with(" mcp"), "{add}");
    let toml = std::fs::read_to_string(d.paths.codex_dir.join("config.toml")).unwrap();
    assert_eq!(toml.matches("[mcp_servers.agentlink]").count(), 1, "{toml}");
}

#[test]
fn uninstall_removes_only_ours() {
    let d = dirs();
    let settings = d.paths.claude_dir.join("settings.json");
    let original =
        json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "other" }] }] } });
    std::fs::write(&settings, original.to_string()).unwrap();
    let runner = FakeRunner::default();
    install(&d.paths, &runner).unwrap();
    uninstall(&d.paths, &runner).unwrap();
    let v = read_json(&settings);
    assert_eq!(v["hooks"]["Stop"], original["hooks"]["Stop"]);
    assert!(v["hooks"].get("SessionStart").is_none());
    let toml = std::fs::read_to_string(d.paths.codex_dir.join("config.toml")).unwrap();
    assert!(!toml.contains("agentlink"), "{toml}");
    assert!(
        runner
            .calls()
            .last()
            .unwrap()
            .starts_with("claude mcp remove --scope user agentlink")
    );
}

#[test]
fn codex_config_keeps_other_tables() {
    let d = dirs();
    let cfg = d.paths.codex_dir.join("config.toml");
    std::fs::write(
        &cfg,
        "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
    )
    .unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let toml = std::fs::read_to_string(&cfg).unwrap();
    assert!(toml.contains("model = \"o3\""), "{toml}");
    assert!(toml.contains("[mcp_servers.other]"), "{toml}");
    let doc: toml_edit::DocumentMut = toml.parse().unwrap();
    assert_eq!(
        doc["mcp_servers"]["agentlink"]["command"].as_str(),
        Some(EXE)
    );
    assert_eq!(
        doc["mcp_servers"]["agentlink"]["args"][0].as_str(),
        Some("mcp")
    );
}

#[test]
fn install_writes_default_config_once() {
    let d = dirs();
    let cfg = d.paths.agentlink_home.join("agentlink.toml");
    install(&d.paths, &FakeRunner::default()).unwrap();
    let first = std::fs::read_to_string(&cfg).unwrap();
    assert_eq!(first, agentlink::config::default_toml());
    std::fs::write(&cfg, "[launch]\nper_hour = 4\n").unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "[launch]\nper_hour = 4\n",
        "a user's config is never overwritten"
    );
}

#[test]
fn plan_shows_launch_profile() {
    let d = dirs();
    let text = agentlink::install::plan(&d.paths).join("\n");
    assert!(text.contains("Reviewers"), "{text}");
    assert!(text.contains("network"), "{text}");
    if cfg!(windows) {
        assert!(text.contains("allow_unsandboxed_write"), "{text}");
    }
}

/// Without this, `codex exec` cancels every agentlink call ("user cancelled
/// MCP tool call") and interactive Codex asks before each one.
#[test]
fn codex_entry_pre_approves_agentlink_tools() {
    let d = dirs();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let toml = std::fs::read_to_string(d.paths.codex_dir.join("config.toml")).unwrap();
    let doc: toml_edit::DocumentMut = toml.parse().unwrap();
    assert_eq!(
        doc["mcp_servers"]["agentlink"]["default_tools_approval_mode"].as_str(),
        Some("approve"),
        "{toml}"
    );
}

#[test]
fn backup_written_once() {
    let d = dirs();
    let settings = d.paths.claude_dir.join("settings.json");
    std::fs::write(&settings, "{\"first\":true}").unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let bak = d.paths.claude_dir.join("settings.json.agentlink-bak");
    assert_eq!(std::fs::read_to_string(bak).unwrap(), "{\"first\":true}");
}

#[test]
fn find_on_path_searches_only_path() {
    let t = tempfile::tempdir().unwrap();
    let with = t.path().join("with");
    let without = t.path().join("without");
    std::fs::create_dir_all(&with).unwrap();
    std::fs::create_dir_all(&without).unwrap();
    let name = if cfg!(windows) {
        "agentlink.exe"
    } else {
        "agentlink"
    };
    std::fs::write(with.join(name), b"").unwrap();
    let only_without = std::env::join_paths([&without]).unwrap();
    assert_eq!(
        agentlink::install::find_on_path("agentlink", &only_without),
        None
    );
    let both = std::env::join_paths([&without, &with]).unwrap();
    assert_eq!(
        agentlink::install::find_on_path("agentlink", &both),
        Some(with.join(name))
    );
}

#[test]
fn doctor_on_path_check_uses_path_not_exe_dir() {
    let d = dirs();
    let home = agentlink::paths::Home::at(d._t.path().join("home"));
    let broker =
        agentlink::broker::spawn_in_thread(home.clone(), agentlink::broker::BrokerOpts::default())
            .unwrap();
    let empty = d._t.path().join("empty-path");
    std::fs::create_dir_all(&empty).unwrap();
    let path_var = std::env::join_paths([&empty]).unwrap();
    // FakeRunner makes every program "run": the check must not rely on that.
    let checks =
        agentlink::install::doctor(&d.paths, &FakeRunner::default(), &home, Some(path_var));
    let on_path = checks
        .iter()
        .find(|c| c.name == "agentlink on PATH")
        .unwrap();
    assert!(!on_path.ok, "{on_path:?}");
    assert!(
        checks
            .iter()
            .find(|c| c.name == "broker reachable")
            .unwrap()
            .ok
    );
    broker.shutdown();
}

#[test]
fn doctor_reports_logins() {
    let d = dirs();
    let home = agentlink::paths::Home::at(d._t.path().join("home"));
    let broker = agentlink::broker::spawn_in_thread(
        home.clone(),
        agentlink::broker::BrokerOpts {
            programs_on_path: Some(Vec::new()),
            ..agentlink::broker::BrokerOpts::default()
        },
    )
    .unwrap();
    let runner = FakeRunner::default()
        .reply("gh auth status", 0, "")
        .reply("claude auth status", 0, r#"{"loggedIn":false}"#)
        .reply("codex login status", 0, "Logged in using ChatGPT");
    let checks = agentlink::install::doctor(&d.paths, &runner, &home, None);
    let get = |name: &str| {
        checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} check in {checks:?}"))
            .clone()
    };
    assert!(get("gh logged in").ok);
    let claude = get("claude logged in");
    assert!(!claude.ok);
    assert_eq!(claude.detail, "run: claude auth login");
    assert!(get("codex logged in").ok);
    let cfg = get("agentlink.toml");
    assert!(cfg.ok && cfg.detail.starts_with("valid"), "{cfg:?}");
    broker.shutdown();
}

#[test]
fn doctor_flags_invalid_config() {
    let d = dirs();
    let home = agentlink::paths::Home::at(d._t.path().join("home"));
    std::fs::create_dir_all(&home.root).unwrap();
    std::fs::write(
        agentlink::config::config_path(&home),
        "[profiles.review]\ncodex_sandbox = \"danger-full-access\"\n",
    )
    .unwrap();
    let broker = agentlink::broker::spawn_in_thread(
        home.clone(),
        agentlink::broker::BrokerOpts {
            programs_on_path: Some(Vec::new()),
            ..agentlink::broker::BrokerOpts::default()
        },
    )
    .unwrap();
    let checks = agentlink::install::doctor(&d.paths, &FakeRunner::default(), &home, None);
    let cfg = checks.iter().find(|c| c.name == "agentlink.toml").unwrap();
    assert!(!cfg.ok);
    assert!(cfg.detail.contains("danger-full-access"), "{cfg:?}");
    broker.shutdown();
}

/// Codex runs hook commands in PowerShell on Windows, where a command that
/// starts with a quoted path is a parse error: it needs the call operator.
#[cfg(windows)]
#[test]
fn codex_hooks_use_the_powershell_call_operator_on_windows() {
    let d = dirs();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let codex_hooks = read_json(&d.paths.codex_dir.join("hooks.json"));
    for event in ["Stop", "SessionStart", "UserPromptSubmit"] {
        let cmd = &commands(&codex_hooks, event)[0];
        assert!(cmd.starts_with(&format!("& '{EXE}' hook ")), "{cmd}");
    }
    // Claude Code runs hooks in a POSIX shell: no call operator there.
    let claude = read_json(&d.paths.claude_dir.join("settings.json"));
    assert!(commands(&claude, "Stop")[0].starts_with(&format!("\"{EXE}\" hook ")));
}

/// An install from an older build (hooks Codex can't run) is not "ok".
#[test]
fn doctor_flags_codex_hooks_that_are_not_current() {
    let d = dirs();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let home = agentlink::paths::Home::at(d._t.path().join("home"));
    let broker = agentlink::broker::spawn_in_thread(
        home.clone(),
        agentlink::broker::BrokerOpts {
            programs_on_path: Some(Vec::new()),
            ..agentlink::broker::BrokerOpts::default()
        },
    )
    .unwrap();
    let codex_hooks = |checks: &[agentlink::install::Check]| {
        checks
            .iter()
            .find(|c| c.name == "Codex hooks")
            .unwrap()
            .clone()
    };
    let fresh = agentlink::install::doctor(&d.paths, &FakeRunner::default(), &home, None);
    assert!(codex_hooks(&fresh).ok, "{:?}", codex_hooks(&fresh));
    let path = d.paths.codex_dir.join("hooks.json");
    let stale = std::fs::read_to_string(&path)
        .unwrap()
        .replace("--tool codex", "--tool codex --old");
    std::fs::write(&path, stale).unwrap();
    let after = agentlink::install::doctor(&d.paths, &FakeRunner::default(), &home, None);
    let c = codex_hooks(&after);
    assert!(!c.ok, "{c:?}");
    assert!(c.detail.contains("run `agentlink install`"), "{c:?}");
    broker.shutdown();
}
