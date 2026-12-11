use agentlink::paths::Home;

/// On Windows the default home is `%USERPROFILE%\.agentlink`, not under
/// `AppData`: a packaged app (the Claude desktop app) silently redirects
/// `AppData\Roaming` writes of everything it starts into its own package
/// folder, which Codex's sandbox user can't see.
#[cfg(windows)]
#[test]
fn windows_default_home_is_outside_appdata() {
    let user = directories::BaseDirs::new()
        .unwrap()
        .home_dir()
        .to_path_buf();
    let root = Home::default_root().unwrap();
    assert_eq!(root, user.join(".agentlink"));
    assert!(
        !root
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("appdata"),
        "{}",
        root.display()
    );
}

#[cfg(not(windows))]
#[test]
fn unix_default_home_is_the_platform_data_dir() {
    let dirs = directories::ProjectDirs::from("", "", "agentlink").unwrap();
    assert_eq!(Home::default_root().unwrap(), dirs.data_dir());
}
