use std::path::Path;

use agentlink::launch::chat_prompt;

#[test]
fn chat_prompt_has_no_runs_of_spaces() {
    let wt = Path::new("C:\\home\\worktrees\\C1");
    for p in [
        chat_prompt(1, 2, None),
        chat_prompt(1, 2, Some((wt, "agentlink/chat-1"))),
    ] {
        assert!(!p.contains("  "), "{p:?}");
    }
}

/// In a sandbox a worktree's git metadata (in the main repo's `.git`) is
/// read-only, so an agent's own commit fails; agentlink commits the turn.
#[test]
fn chat_write_prompt_says_agentlink_commits() {
    let p = chat_prompt(
        1,
        2,
        Some((Path::new("C:\\home\\worktrees\\C1"), "agentlink/chat-1")),
    );
    assert!(
        p.contains("agentlink commits your changes to agentlink/chat-1 when your turn ends"),
        "{p}"
    );
    assert!(p.contains("don't commit"), "{p}");
    assert!(!chat_prompt(1, 2, None).contains("commit"));
}
