use std::path::{Path, PathBuf};

use agentlink::config::{Config, FORBIDDEN, Profile};
use agentlink::launch::command::{CmdCtx, LaunchCmd, build, check_arg};
use agentlink::model::AgentKind;
use serde_json::Value;

const PROMPT: &str = "You were started by agentlink to handle task T3 from claude@app#1.";

fn ctx<'a>(
    kind: AgentKind,
    profile: &'a Profile,
    dirs: &'a (PathBuf, PathBuf, PathBuf, PathBuf),
    resume: Option<&'a str>,
) -> CmdCtx<'a> {
    CmdCtx {
        kind,
        profile,
        network: false,
        workdir: &dirs.0,
        launch_dir: &dirs.1,
        launch_id: 7,
        home: &dirs.2,
        exe: &dirs.3,
        prompt: PROMPT,
        resume,
        model: None,
        new_session_id: if resume.is_none() {
            Some("11111111-2222-3333-4444-555555555555")
        } else {
            None
        },
    }
}

fn dirs() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let base = std::env::temp_dir().join("agentlink-cmd-test");
    (
        base.join("repo"),
        base.join("home").join("launches").join("L7"),
        base.join("home"),
        base.join("bin").join("agentlink.exe"),
    )
}

fn has_pair(cmd: &LaunchCmd, a: &str, b: &str) -> bool {
    cmd.args.windows(2).any(|w| w[0] == a && w[1] == b)
}

fn file<'a>(cmd: &'a LaunchCmd, name: &str) -> Option<&'a str> {
    cmd.files
        .iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == name))
        .map(|(_, c)| c.as_str())
}

#[test]
fn claude_review_args() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(&ctx(AgentKind::Claude, &cfg.profiles.review, &d, None), &[]).unwrap();
    assert_eq!(cmd.program, "claude");
    assert_eq!(cmd.args[0..2], ["-p", PROMPT]);
    assert_eq!(cmd.cwd, d.0);
    assert!(has_pair(&cmd, "--output-format", "json"));
    assert!(has_pair(&cmd, "--permission-mode", "dontAsk"));
    assert!(has_pair(
        &cmd,
        "--session-id",
        "11111111-2222-3333-4444-555555555555"
    ));
    assert!(cmd.args.iter().any(|a| a == "--strict-mcp-config"));
    for t in cfg
        .profiles
        .review
        .claude_allowed_tools
        .iter()
        .chain(&cfg.profiles.review.claude_disallowed_tools)
    {
        assert!(cmd.args.contains(t), "{t} missing from {:?}", cmd.args);
    }
    let mcp_path = d.1.join("mcp.json");
    assert!(has_pair(&cmd, "--mcp-config", mcp_path.to_str().unwrap()));
    let mcp: Value = serde_json::from_str(file(&cmd, "mcp.json").unwrap()).unwrap();
    let server = &mcp["mcpServers"]["agentlink"];
    assert_eq!(server["args"][0], "mcp");
    assert_eq!(server["command"], d.3.to_str().unwrap());
    assert_eq!(server["env"]["AGENTLINK_LAUNCH"], "7");
    assert_eq!(server["env"]["AGENTLINK_HOME"], d.2.to_str().unwrap());
    // The allow and deny lists don't swallow each other.
    let allow = cmd.args.iter().position(|a| a == "--allowedTools").unwrap();
    let deny = cmd
        .args
        .iter()
        .position(|a| a == "--disallowedTools")
        .unwrap();
    assert!(cmd.args[allow + 1..deny].contains(&"Read".to_string()));
    assert!(!cmd.args[allow + 1..deny].contains(&"WebFetch".to_string()));
}

#[test]
fn claude_settings_only_where_sandbox_exists() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(&ctx(AgentKind::Claude, &cfg.profiles.write, &d, None), &[]).unwrap();
    let settings = file(&cmd, "settings.json");
    if cfg!(windows) {
        assert!(settings.is_none());
        assert!(!cmd.args.iter().any(|a| a == "--settings"));
    } else {
        let v: Value = serde_json::from_str(settings.unwrap()).unwrap();
        assert_eq!(v["sandbox"]["enabled"], true);
        assert_eq!(v["sandbox"]["allowUnsandboxedCommands"], false);
        assert_eq!(
            v["sandbox"]["network"]["allowedDomains"],
            serde_json::json!([])
        );
        assert!(has_pair(
            &cmd,
            "--settings",
            d.1.join("settings.json").to_str().unwrap()
        ));
    }
}

#[test]
fn claude_resume_uses_resume_not_session_id() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(
        &ctx(AgentKind::Claude, &cfg.profiles.read, &d, Some("S1")),
        &[],
    )
    .unwrap();
    assert!(has_pair(&cmd, "--resume", "S1"));
    assert!(!cmd.args.iter().any(|a| a == "--session-id"));
}

#[test]
fn codex_write_args() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(&ctx(AgentKind::Codex, &cfg.profiles.write, &d, None), &[]).unwrap();
    assert_eq!(cmd.program, "codex");
    assert_eq!(cmd.args[0], "exec");
    assert_eq!(cmd.args.last().unwrap(), PROMPT);
    assert!(cmd.args.iter().any(|a| a == "--json"));
    assert!(has_pair(&cmd, "-c", "sandbox_mode='workspace-write'"));
    assert_eq!(cmd.cwd, d.0);
    assert!(has_pair(&cmd, "-c", "approval_policy=never"));
    assert!(has_pair(
        &cmd,
        "-c",
        "sandbox_workspace_write.network_access=false"
    ));
    assert!(has_pair(
        &cmd,
        "-c",
        "mcp_servers.agentlink.default_tools_approval_mode=approve"
    ));
    // The turn must not start before agentlink's tools are there.
    assert!(has_pair(&cmd, "-c", "mcp_servers.agentlink.required=true"));
    assert!(has_pair(
        &cmd,
        "-c",
        "mcp_servers.agentlink.env.AGENTLINK_LAUNCH='7'"
    ));
    assert!(has_pair(
        &cmd,
        "-c",
        &format!("mcp_servers.agentlink.command='{}'", d.3.display())
    ));
    assert!(cmd.files.is_empty());
}

#[test]
fn codex_network_follows_repo_setting() {
    let cfg = Config::default();
    let d = dirs();
    let mut c = ctx(AgentKind::Codex, &cfg.profiles.write, &d, None);
    c.network = true;
    let cmd = build(&c, &[]).unwrap();
    assert!(has_pair(
        &cmd,
        "-c",
        "sandbox_workspace_write.network_access=true"
    ));
}

#[test]
fn codex_resume_puts_resume_after_exec() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(
        &ctx(
            AgentKind::Codex,
            &cfg.profiles.review,
            &d,
            Some("01a25a4c-484c"),
        ),
        &[],
    )
    .unwrap();
    let i = cmd.args.iter().position(|a| a == "resume").unwrap();
    assert_eq!(cmd.args[0], "exec");
    assert_eq!(cmd.args[i + 1], "01a25a4c-484c");
    assert_eq!(cmd.args.last().unwrap(), PROMPT);
}

#[test]
fn no_bypass_in_any_command() {
    let cfg = Config::default();
    let d = dirs();
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        for p in [
            &cfg.profiles.review,
            &cfg.profiles.write,
            &cfg.profiles.read,
        ] {
            for resume in [None, Some("S1")] {
                let cmd = build(&ctx(kind, p, &d, resume), &[]).unwrap();
                for a in cmd.args.iter().chain(cmd.files.iter().map(|(_, c)| c)) {
                    let lower = a.to_ascii_lowercase();
                    for f in FORBIDDEN {
                        assert!(!lower.contains(f), "{a} contains {f}");
                    }
                }
            }
        }
    }
}

#[test]
fn build_refuses_a_bypass_profile() {
    let d = dirs();
    let mut p = Config::default().profiles.review;
    p.claude_allowed_tools
        .push("--dangerously-skip-permissions".into());
    assert!(build(&ctx(AgentKind::Claude, &p, &d, None), &[]).is_err());
}

#[test]
fn launch_env_drops_host_session_vars() {
    let cfg = Config::default();
    let d = dirs();
    let host: Vec<(String, String)> = [
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "CODEX_THREAD_ID",
        "CODEX_HOME",
        "PATH",
    ]
    .iter()
    .map(|k| ((*k).to_string(), "x".to_string()))
    .collect();
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        let cmd = build(&ctx(kind, &cfg.profiles.review, &d, None), &host).unwrap();
        for gone in [
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "ANTHROPIC_BASE_URL",
            "CODEX_THREAD_ID",
        ] {
            assert!(cmd.env_remove.iter().any(|e| e == gone), "{gone}");
        }
        for kept in ["ANTHROPIC_API_KEY", "CODEX_HOME", "PATH"] {
            assert!(!cmd.env_remove.iter().any(|e| e == kept), "{kept}");
        }
        assert!(
            cmd.env_set
                .iter()
                .any(|(k, v)| k == "AGENTLINK_LAUNCH" && v == "7")
        );
    }
}

#[test]
fn check_arg_rejects_cmd_metachars() {
    for bad in ["a%b", "a\"b", "a\nb", "a&b", "a|b", "a<b", "a>b", "a^b"] {
        assert!(check_arg(bad).is_err(), "{bad:?}");
    }
    for good in [
        "Bash(git log *)",
        "mcp__agentlink",
        "approval_policy=never",
        "C:\\a b\\c",
    ] {
        check_arg(good).unwrap();
    }
}

#[test]
fn bad_path_is_an_error_not_a_panic() {
    let cfg = Config::default();
    let mut d = dirs();
    // The home path is an argument (the MCP server's env); the workdir is only the cwd.
    d.2 = Path::new("C:\\100%\\home").to_path_buf();
    assert!(build(&ctx(AgentKind::Codex, &cfg.profiles.review, &d, None), &[]).is_err());
    let mut d = dirs();
    d.0 = Path::new("C:\\100%\\repo").to_path_buf();
    build(&ctx(AgentKind::Codex, &cfg.profiles.review, &d, None), &[]).unwrap();
}

#[test]
fn model_comes_from_config_when_set() {
    let cfg = Config::default();
    let d = dirs();
    let mut c = ctx(AgentKind::Codex, &cfg.profiles.review, &d, Some("S1"));
    let plain = build(&c, &[]).unwrap();
    assert!(
        !plain.args.iter().any(|a| a == "-m"),
        "tool default when unset"
    );
    c.model = Some("gpt-5.6-sol");
    let cmd = build(&c, &[]).unwrap();
    assert!(has_pair(&cmd, "-m", "gpt-5.6-sol"), "{:?}", cmd.args);
    assert!(has_pair(&cmd, "resume", "S1"), "{:?}", cmd.args);
    let mut c = ctx(AgentKind::Claude, &cfg.profiles.review, &d, None);
    c.model = Some("opus");
    assert!(has_pair(&build(&c, &[]).unwrap(), "--model", "opus"));
}

/// `codex exec resume` keeps the folder (and writable root) the thread was
/// saved with, whatever the process cwd. `-C` given to `exec`, before
/// `resume`, overrides both (seen live, codex-cli 0.175).
#[test]
fn codex_resume_sets_the_workdir_before_resume() {
    let cfg = Config::default();
    let d = dirs();
    let cmd = build(
        &ctx(AgentKind::Codex, &cfg.profiles.write, &d, Some("S1")),
        &[],
    )
    .unwrap();
    let wd = d.0.to_string_lossy().into_owned();
    assert_eq!(
        cmd.args[0..5],
        ["exec", "-C", wd.as_str(), "resume", "S1"],
        "{:?}",
        cmd.args
    );
    assert_eq!(cmd.cwd, d.0);
}

/// A resume whose folder a `.cmd` shim can't carry fails to build rather
/// than running in the thread's old folder.
#[test]
fn codex_resume_with_an_unsafe_workdir_is_an_error() {
    let cfg = Config::default();
    let mut d = dirs();
    d.0 = Path::new("C:\\100%\\repo").to_path_buf();
    assert!(
        build(
            &ctx(AgentKind::Codex, &cfg.profiles.write, &d, Some("S1")),
            &[]
        )
        .is_err()
    );
}

/// After `resume`, `codex exec resume` rejects `-C`, `-s` and `--sandbox`
/// (seen live, codex-cli 0.147): the sandbox comes from `-c sandbox_mode`.
#[test]
fn codex_resume_uses_only_options_resume_accepts() {
    let cfg = Config::default();
    let d = dirs();
    for resume in [None, Some("S1")] {
        let cmd = build(&ctx(AgentKind::Codex, &cfg.profiles.write, &d, resume), &[]).unwrap();
        let after = match cmd.args.iter().position(|a| a == "resume") {
            Some(i) => &cmd.args[i..],
            None => &cmd.args[..],
        };
        for bad in ["-C", "-s", "--sandbox", "--cd"] {
            assert!(!after.iter().any(|a| a == bad), "{bad} in {:?}", cmd.args);
        }
        assert!(
            has_pair(&cmd, "-c", "sandbox_mode='workspace-write'"),
            "{:?}",
            cmd.args
        );
        assert_eq!(cmd.cwd, d.0);
    }
}

/// A review checkout is the PR author's: its `.claude/settings.json` (hooks,
/// permissions, env) must not load.
#[test]
fn claude_launch_loads_user_settings_only() {
    let cfg = Config::default();
    let d = dirs();
    for p in [
        &cfg.profiles.review,
        &cfg.profiles.read,
        &cfg.profiles.write,
    ] {
        let cmd = build(&ctx(AgentKind::Claude, p, &d, None), &[]).unwrap();
        assert!(
            has_pair(&cmd, "--setting-sources", "user"),
            "{:?}",
            cmd.args
        );
    }
}

/// Repo names and peer text end up in the prompt: an ordinary name such as
/// `yolov8-train` or `R&D` must not fail the launch.
#[test]
fn prompt_with_odd_repo_names_still_builds() {
    let cfg = Config::default();
    let d = dirs();
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        let mut c = ctx(kind, &cfg.profiles.read, &d, None);
        c.prompt = "Task T3 from claude@yolov8-train#1 in R&D <x> 100% \"done\" ^ | dangerously";
        let cmd = build(&c, &[]).unwrap();
        let p = cmd
            .args
            .iter()
            .find(|a| a.contains("yolov8-train"))
            .unwrap();
        assert!(!p.contains(['&', '<', '>', '%', '"', '^', '|']), "{p}");
    }
}

#[test]
fn open_command_names_the_thread_to_resume() {
    use agentlink::launch::open_command;
    let sid = "01a25e06-1111-2222-3333-444455556666";
    // Codex finds a thread by id from any folder.
    assert_eq!(
        open_command(AgentKind::Codex, sid, Some(Path::new("C:\\w\\C2"))),
        format!("codex resume {sid}")
    );
    // Claude looks a session up under the folder it ran in.
    assert_eq!(
        open_command(AgentKind::Claude, sid, Some(Path::new("C:\\my repo"))),
        format!("cd \"C:\\my repo\"; claude --resume {sid}")
    );
    assert_eq!(
        open_command(AgentKind::Claude, sid, None),
        format!("claude --resume {sid}")
    );
}
