//! Stopping a launched agent stops what it started, not just the shim.

use std::path::Path;
use std::time::{Duration, Instant};

use agentlink::launch::command::LaunchCmd;
use agentlink::launch::spawn::{RealSpawner, Spawner};

fn wait_for(path: &Path, secs: u64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// A stand-in agent whose grandchild writes `late` 3 s after writing `started`.
fn agent(dir: &Path) -> String {
    #[cfg(windows)]
    {
        // Like npm's shims: cmd.exe running another program.
        std::fs::write(
            dir.join("fakeagent.cmd"),
            "@powershell -NoProfile -Command \"Set-Content started x; Start-Sleep 3; Set-Content late x\"\r\n",
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fakeagent");
        std::fs::write(
            &p,
            "#!/bin/sh\n(touch started; sleep 3; touch late) &\nwait\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir.join("fakeagent").to_string_lossy().into_owned()
}

#[test]
fn kill_stops_the_agents_children_too() {
    let d = tempfile::tempdir().unwrap();
    let cmd = LaunchCmd {
        program: agent(d.path()),
        args: Vec::new(),
        cwd: d.path().to_path_buf(),
        env_set: Vec::new(),
        env_remove: Vec::new(),
        files: Vec::new(),
    };
    let mut child = RealSpawner.spawn(&cmd, &d.path().join("log.txt")).unwrap();
    assert!(
        wait_for(&d.path().join("started"), 20),
        "agent never started"
    );
    child.kill().unwrap();
    assert!(
        !wait_for(&d.path().join("late"), 6),
        "a grandchild outlived kill"
    );
}
