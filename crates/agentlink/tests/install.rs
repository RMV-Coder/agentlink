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
fn backup_written_once() {
    let d = dirs();
    let settings = d.paths.claude_dir.join("settings.json");
    std::fs::write(&settings, "{\"first\":true}").unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    install(&d.paths, &FakeRunner::default()).unwrap();
    let bak = d.paths.claude_dir.join("settings.json.agentlink-bak");
    assert_eq!(std::fs::read_to_string(bak).unwrap(), "{\"first\":true}");
}
