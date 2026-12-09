use agentlink::config::{Config, config_path, default_toml};
use agentlink::paths::Home;

fn home() -> (tempfile::TempDir, Home) {
    let t = tempfile::tempdir().unwrap();
    let h = Home::at(t.path().to_path_buf());
    (t, h)
}

#[test]
fn missing_file_gives_defaults() {
    let (_t, h) = home();
    let c = Config::load(&h).unwrap();
    assert_eq!(c.launch.max_concurrent, 2);
    assert_eq!(c.launch.per_hour, 10);
    assert_eq!(c.launch.grace_min, 3);
    assert_eq!(c.launch.max_hop, 3);
    assert_eq!(c.launch.timeout_min, 30);
    assert_eq!(c.launch.keep_days, 7);
    assert_eq!(c.launch.retention_days, 30);
    assert!(!c.launch.allow_unsandboxed_write);
    assert_eq!(c.profiles.review.codex_sandbox, "read-only");
    assert_eq!(c.profiles.write.codex_sandbox, "workspace-write");
    assert_eq!(c.profiles.review.claude_permission_mode, "dontAsk");
}

#[test]
fn partial_file_keeps_other_defaults() {
    let (_t, h) = home();
    std::fs::write(config_path(&h), "[launch]\nper_hour = 4\n").unwrap();
    let c = Config::load(&h).unwrap();
    assert_eq!(c.launch.per_hour, 4);
    assert_eq!(c.launch.max_concurrent, 2);
    assert_eq!(c.profiles, Config::default().profiles);
}

#[test]
fn rejects_bypass_values() {
    for (snippet, bad) in [
        (
            "[profiles.review]\ncodex_sandbox = \"danger-full-access\"\n",
            "danger-full-access",
        ),
        (
            "[profiles.write]\nclaude_permission_mode = \"bypassPermissions\"\n",
            "bypassPermissions",
        ),
        (
            "[profiles.read]\nclaude_allowed_tools = [\"Read\", \"--dangerously-skip-permissions\"]\n",
            "--dangerously-skip-permissions",
        ),
    ] {
        let (_t, h) = home();
        std::fs::write(config_path(&h), snippet).unwrap();
        let err = format!("{:#}", Config::load(&h).expect_err(snippet));
        assert!(err.contains(bad), "{err}");
    }
}

#[test]
fn rejects_unknown_sandbox_and_mode() {
    for snippet in [
        "[profiles.review]\ncodex_sandbox = \"full\"\n",
        "[profiles.review]\nclaude_permission_mode = \"acceptEdits\"\n",
    ] {
        let (_t, h) = home();
        std::fs::write(config_path(&h), snippet).unwrap();
        assert!(Config::load(&h).is_err(), "{snippet}");
    }
}

#[test]
fn default_toml_parses_and_validates() {
    let (_t, h) = home();
    std::fs::write(config_path(&h), default_toml()).unwrap();
    assert_eq!(Config::load(&h).unwrap(), Config::default());
}

#[test]
fn write_profile_extends_review() {
    let c = Config::default();
    for t in &c.profiles.review.claude_allowed_tools {
        assert!(c.profiles.write.claude_allowed_tools.contains(t), "{t}");
    }
    assert!(
        c.profiles
            .write
            .claude_allowed_tools
            .contains(&"Edit".to_string())
    );
    assert!(
        !c.profiles
            .review
            .claude_allowed_tools
            .contains(&"Edit".to_string())
    );
}

#[test]
fn launch_models_are_optional_and_checked() {
    let (_t, h) = home();
    assert_eq!(Config::load(&h).unwrap().launch.codex_model, None);
    std::fs::write(
        config_path(&h),
        "[launch]
codex_model = \"gpt-5.6-sol\"
",
    )
    .unwrap();
    let c = Config::load(&h).unwrap();
    assert_eq!(c.launch.codex_model.as_deref(), Some("gpt-5.6-sol"));
    assert_eq!(c.launch.claude_model, None);
    assert_eq!(c.launch.max_concurrent, 2, "other defaults kept");
    std::fs::write(
        config_path(&h),
        "[launch]
claude_model = \"x --dangerously-skip-permissions\"
",
    )
    .unwrap();
    assert!(Config::load(&h).is_err());
}
