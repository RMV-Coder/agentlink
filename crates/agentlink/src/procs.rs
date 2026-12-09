//! Process ancestry, used to tie hook calls to the MCP session of the same host.

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

fn parent_of(sys: &mut System, pid: u32) -> Option<u32> {
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        false,
        ProcessRefreshKind::nothing(),
    );
    sys.process(p).and_then(|pr| pr.parent()).map(Pid::as_u32)
}

/// The pid of this process's parent (0 if unknown).
pub fn parent_pid() -> u32 {
    ancestors(std::process::id(), 1)
        .first()
        .copied()
        .unwrap_or(0)
}

/// Up to `max` ancestors of `pid`, nearest first. Stops at pid 0/1 or a cycle.
pub fn ancestors(pid: u32, max: usize) -> Vec<u32> {
    let mut sys = System::new();
    let mut out = Vec::new();
    let mut cur = pid;
    while out.len() < max {
        match parent_of(&mut sys, cur) {
            Some(p) if p > 1 && p != cur && !out.contains(&p) && p != pid => {
                out.push(p);
                cur = p;
            }
            _ => break,
        }
    }
    out
}
