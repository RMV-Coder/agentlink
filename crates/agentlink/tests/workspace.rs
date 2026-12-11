#![cfg(feature = "test-support")]

use std::path::{Path, PathBuf};
use std::process::Command;

use agentlink::launch::workspace::{chat_shortstat, prepare, prepare_chat, remove_worktree};
use agentlink::model::{LaunchMode, RepoInfo, TaskInfo, TaskKind, TaskStatus};
use agentlink::paths::Home;
use agentlink::runner::{FakeRunner, RealRunner};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    _t: tempfile::TempDir,
    repo: RepoInfo,
    home: Home,
}

fn fixture() -> Fixture {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("app");
    std::fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    std::fs::write(path.join("a.txt"), "one\n").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "-q", "-m", "first"]);
    let home = Home::at(t.path().join("home"));
    Fixture {
        repo: RepoInfo {
            id: 1,
            name: "app".into(),
            path,
            network: false,
        },
        home,
        _t: t,
    }
}

fn task(id: i64, kind: TaskKind) -> TaskInfo {
    TaskInfo {
        id,
        thread_id: 1,
        kind,
        requester: "claude@app#1".into(),
        assignee: None,
        to: "codex".into(),
        title: "t".into(),
        instructions: "i".into(),
        write: kind == TaskKind::Task,
        pr: None,
        branch: None,
        base_branch: None,
        focus: None,
        status: TaskStatus::Open,
        result: None,
        hop: 0,
        created_at: 0,
        updated_at: 0,
        context: None,
    }
}

#[test]
fn read_uses_the_repo_itself() {
    let f = fixture();
    let p = prepare(
        &task(5, TaskKind::Task),
        LaunchMode::Read,
        &f.repo,
        &f.home,
        1,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    assert_eq!(p.workdir, f.repo.path);
    assert_eq!(p.worktree, None);
}

#[test]
fn write_creates_branch_worktree() {
    let f = fixture();
    let p = prepare(
        &task(5, TaskKind::Task),
        LaunchMode::Write,
        &f.repo,
        &f.home,
        1,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    let wt = f.home.worktree_dir(5);
    assert_eq!(p.workdir, wt);
    assert_eq!(p.worktree.as_deref(), Some(wt.as_path()));
    assert_eq!(p.branch.as_deref(), Some("agentlink/T5"));
    assert!(wt.join("a.txt").exists());
    assert!(git(&f.repo.path, &["branch", "--list"]).contains("agentlink/T5"));
    assert_eq!(git(&f.repo.path, &["branch", "--show-current"]), "main");
    // A second launch of the same task (a resume) reuses it.
    let again = prepare(
        &task(5, TaskKind::Task),
        LaunchMode::Write,
        &f.repo,
        &f.home,
        2,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    assert_eq!(again.workdir, wt);
}

/// A branch left by an earlier agentlink (its data reset or moved) keeps
/// its commits: the task takes the next free name instead of failing.
#[test]
fn write_skips_a_leftover_task_branch() {
    let f = fixture();
    git(&f.repo.path, &["branch", "agentlink/T5"]);
    let prep = |launch| {
        prepare(
            &task(5, TaskKind::Task),
            LaunchMode::Write,
            &f.repo,
            &f.home,
            launch,
            &RealRunner,
            &FakeRunner::default(),
        )
        .unwrap()
    };
    let p = prep(1);
    let wt = f.home.worktree_dir(5);
    assert_eq!(p.branch.as_deref(), Some("agentlink/T5-2"));
    assert_eq!(git(&wt, &["branch", "--show-current"]), "agentlink/T5-2");
    // A resume reports the branch the worktree is on.
    assert_eq!(prep(2).branch.as_deref(), Some("agentlink/T5-2"));
}

#[test]
fn prepare_chat_skips_a_leftover_chat_branch() {
    let f = fixture();
    git(&f.repo.path, &["branch", "agentlink/chat-6"]);
    git(&f.repo.path, &["branch", "agentlink/chat-6-2"]);
    let (wt, branch, _) = prepare_chat(6, &f.repo, &f.home, &RealRunner).unwrap();
    assert_eq!(branch, "agentlink/chat-6-3");
    assert_eq!(
        git(&wt, &["branch", "--show-current"]),
        "agentlink/chat-6-3"
    );
}

#[test]
fn review_branch_detached_worktree() {
    let f = fixture();
    git(&f.repo.path, &["switch", "-q", "-c", "feature"]);
    std::fs::write(f.repo.path.join("b.txt"), "two\n").unwrap();
    git(&f.repo.path, &["add", "."]);
    git(&f.repo.path, &["commit", "-q", "-m", "second"]);
    git(&f.repo.path, &["switch", "-q", "main"]);
    let mut t = task(6, TaskKind::Review);
    t.branch = Some("feature".into());
    let p = prepare(
        &t,
        LaunchMode::Review,
        &f.repo,
        &f.home,
        1,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    let wt = f.home.worktree_dir(6);
    assert_eq!(p.workdir, wt);
    assert!(wt.join("b.txt").exists());
    assert_eq!(git(&wt, &["branch", "--show-current"]), "", "detached");
    assert!(p.context.unwrap().contains("b.txt"));
}

#[test]
fn review_pr_uses_gh_output() {
    let f = fixture();
    // A local "origin" holding the PR head, as GitHub does.
    let origin = f.repo.path.parent().unwrap().join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap();
    git(
        &f.repo.path,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo.path, &["switch", "-q", "-c", "pr"]);
    std::fs::write(f.repo.path.join("c.txt"), "pr\n").unwrap();
    git(&f.repo.path, &["add", "."]);
    git(&f.repo.path, &["commit", "-q", "-m", "pr"]);
    let head = git(&f.repo.path, &["rev-parse", "HEAD"]);
    git(
        &f.repo.path,
        &["push", "-q", "origin", "HEAD:refs/pull/4/head"],
    );
    git(&f.repo.path, &["switch", "-q", "main"]);
    git(&f.repo.path, &["branch", "-q", "-D", "pr"]);

    let view = serde_json::json!({
        "number": 4, "title": "Add c", "body": "b", "author": {"login": "x"},
        "baseRefName": "main", "headRefName": "pr", "headRefOid": head,
        "url": "https://github.com/o/r/pull/4"
    })
    .to_string();
    let big_diff = "+x\n".repeat(20 * 1024);
    let gh =
        FakeRunner::default()
            .reply("gh pr view 4", 0, &view)
            .reply("gh pr diff 4", 0, &big_diff);
    let mut t = task(7, TaskKind::Review);
    t.pr = Some("4".into());
    let p = prepare(
        &t,
        LaunchMode::Review,
        &f.repo,
        &f.home,
        3,
        &RealRunner,
        &gh,
    )
    .unwrap();
    let calls = gh.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].starts_with("gh pr view 4 --json"), "{calls:?}");
    assert!(calls[1].starts_with("gh pr diff 4"), "{calls:?}");
    let ld: PathBuf = f.home.launch_dir(3);
    assert_eq!(
        std::fs::read_to_string(ld.join("review.diff"))
            .unwrap()
            .len(),
        big_diff.len()
    );
    assert!(ld.join("pr.json").exists());
    let ctx = p.context.unwrap();
    assert!(ctx.contains("Add c") && ctx.contains("pull/4"), "{ctx}");
    assert!(ctx.contains("Diff too large"), "{ctx}");
    assert!(f.home.worktree_dir(7).join("c.txt").exists());
}

#[test]
fn small_pr_diff_goes_inline() {
    let f = fixture();
    let head = git(&f.repo.path, &["rev-parse", "HEAD"]);
    let origin = f.repo.path.parent().unwrap().join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap();
    git(
        &f.repo.path,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(
        &f.repo.path,
        &["push", "-q", "origin", "HEAD:refs/pull/9/head"],
    );
    let view = serde_json::json!({
        "number": 9, "title": "Tiny", "baseRefName": "main", "headRefName": "t",
        "headRefOid": head, "url": "u"
    })
    .to_string();
    let gh = FakeRunner::default().reply("gh pr view", 0, &view).reply(
        "gh pr diff",
        0,
        "+tiny change\n",
    );
    let mut t = task(8, TaskKind::Review);
    t.pr = Some("9".into());
    let p = prepare(
        &t,
        LaunchMode::Review,
        &f.repo,
        &f.home,
        4,
        &RealRunner,
        &gh,
    )
    .unwrap();
    assert!(p.context.unwrap().contains("+tiny change"));
}

#[test]
fn gh_failure_is_an_error_naming_gh() {
    let f = fixture();
    let gh = FakeRunner::default().reply("gh pr view", 1, "");
    let mut t = task(9, TaskKind::Review);
    t.pr = Some("4".into());
    let err = prepare(
        &t,
        LaunchMode::Review,
        &f.repo,
        &f.home,
        5,
        &RealRunner,
        &gh,
    )
    .expect_err("gh failed");
    assert!(format!("{err:#}").contains("gh pr view"), "{err:#}");
}

#[test]
fn remove_worktree_keeps_branch() {
    let f = fixture();
    let p = prepare(
        &task(5, TaskKind::Task),
        LaunchMode::Write,
        &f.repo,
        &f.home,
        1,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    let wt = p.worktree.unwrap();
    remove_worktree(&f.repo, &wt, &RealRunner).unwrap();
    assert!(!wt.exists());
    assert!(git(&f.repo.path, &["branch", "--list"]).contains("agentlink/T5"));
}

/// Inside the review worktree `HEAD` is the branch itself, so the base must be
/// named (the live smoke's reviewer took "against HEAD" as an empty diff).
#[test]
fn review_branch_names_the_base_it_diffed_against() {
    let f = fixture();
    git(&f.repo.path, &["switch", "-q", "-c", "feature"]);
    std::fs::write(f.repo.path.join("b.txt"), "two\n").unwrap();
    git(&f.repo.path, &["add", "."]);
    git(&f.repo.path, &["commit", "-q", "-m", "second"]);
    git(&f.repo.path, &["switch", "-q", "main"]);
    let mut t = task(8, TaskKind::Review);
    t.branch = Some("feature".into());
    let p = prepare(
        &t,
        LaunchMode::Review,
        &f.repo,
        &f.home,
        1,
        &RealRunner,
        &FakeRunner::default(),
    )
    .unwrap();
    let ctx = p.context.unwrap();
    assert!(ctx.contains("against main"), "{ctx}");
    assert!(ctx.contains("git diff main...feature"), "{ctx}");
    assert!(!ctx.contains("HEAD"), "{ctx}");
}

// ---- group-chat worktree (M3) ----

#[test]
fn prepare_chat_commits_stash_snapshot() {
    let f = fixture();
    let repo_s = f.repo.path.to_string_lossy().into_owned();
    let git = FakeRunner::default()
        .reply(&format!("git -C {repo_s} stash create"), 0, "abc123\n")
        .reply(
            &format!("git -C {repo_s} config user.email"),
            0,
            "me@example.com\n",
        )
        .reply(
            &format!(
                "git -C {repo_s} commit-tree abc123^{{tree}} -p HEAD -m \
                 agentlink: snapshot of your working tree for chat C7"
            ),
            0,
            "def456\n",
        );
    let (wt, branch, base) = prepare_chat(7, &f.repo, &f.home, &git).unwrap();
    assert_eq!(wt, f.home.root.join("worktrees").join("C7"));
    assert_eq!(branch, "agentlink/chat-7");
    assert_eq!(
        base, "def456",
        "an ordinary commit on HEAD, not the stash commit"
    );
    let want = format!(
        "git -C {repo_s} worktree add -b agentlink/chat-7 {} def456",
        wt.display()
    );
    assert!(git.calls().contains(&want), "{:?}", git.calls());
    assert!(!git.calls().iter().any(|c| c.contains("rev-parse HEAD")));
}

#[test]
fn prepare_chat_clean_tree_uses_head() {
    let f = fixture();
    let head = git(&f.repo.path, &["rev-parse", "HEAD"]);
    let (wt, _, base) = prepare_chat(3, &f.repo, &f.home, &RealRunner).unwrap();
    assert_eq!(base, head);
    assert!(wt.join("a.txt").exists());
    assert_eq!(git(&f.repo.path, &["branch", "--show-current"]), "main");
}

#[test]
fn prepare_chat_snapshot_has_uncommitted_edits_and_leaves_user_tree() {
    let f = fixture();
    std::fs::write(f.repo.path.join("a.txt"), "edited\n").unwrap();
    let (wt, _, _) = prepare_chat(4, &f.repo, &f.home, &RealRunner).unwrap();
    assert_eq!(
        std::fs::read_to_string(wt.join("a.txt")).unwrap().trim(),
        "edited"
    );
    // The user's tree still has the edit, uncommitted, and nothing stashed.
    assert_eq!(
        std::fs::read_to_string(f.repo.path.join("a.txt"))
            .unwrap()
            .trim(),
        "edited"
    );
    assert_eq!(git(&f.repo.path, &["stash", "list"]), "");
    assert!(git(&f.repo.path, &["status", "--porcelain"]).contains("a.txt"));
}

#[test]
fn chat_shortstat_marks_untracked_then_diffs() {
    let f = fixture();
    let (wt, _, base) = prepare_chat(5, &f.repo, &f.home, &RealRunner).unwrap();
    assert_eq!(chat_shortstat(&wt, &base, &RealRunner).unwrap(), "");
    std::fs::write(wt.join("new.txt"), "x\ny\n").unwrap();
    let stat = chat_shortstat(&wt, &base, &RealRunner).unwrap();
    assert!(
        stat.starts_with("1 file changed, 2 insertions(+)"),
        "{stat}"
    );
    let fake = FakeRunner::default();
    chat_shortstat(&wt, &base, &fake).unwrap();
    let calls = fake.calls();
    let w = wt.to_string_lossy();
    assert_eq!(
        calls,
        [
            format!("git -C {w} add -A -N"),
            format!("git -C {w} diff --shortstat {base}")
        ]
    );
}
