//! Where a launched agent works (spec §7.3): the repo itself for read-only
//! work, a fresh branch worktree for writes, and a detached worktree of the
//! PR or branch under review, with the PR data fetched up front so the
//! reviewer needs no network.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::model::{LaunchMode, RepoInfo, TaskInfo};
use crate::paths::Home;
use crate::runner::CommandRunner;

/// A diff larger than this is left in `review.diff` instead of the task context.
const INLINE_DIFF_MAX: usize = 48 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub workdir: PathBuf,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    /// Saved on the task (`set_task_context`) for `get_task` to return.
    pub context: Option<String>,
}

/// Run a command and return its stdout, or an error naming the command.
fn run(runner: &dyn CommandRunner, program: &str, args: &[&str]) -> Result<String> {
    let shown = format!("{program} {}", args.join(" "));
    let out = runner
        .run(program, args)
        .with_context(|| format!("could not run `{shown}`"))?;
    if !out.status.success() {
        bail!(
            "`{shown}` failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git(runner: &dyn CommandRunner, repo: &Path, args: &[&str]) -> Result<String> {
    let repo = repo.to_string_lossy();
    let mut all = vec!["-C", repo.as_ref()];
    all.extend_from_slice(args);
    run(runner, "git", &all)
}

/// The repo's current branch, or its commit when detached: a name that means
/// the same thing inside a review worktree, where `HEAD` is the branch itself.
fn current_head(runner: &dyn CommandRunner, repo: &Path) -> String {
    [
        &["symbolic-ref", "--short", "-q", "HEAD"][..],
        &["rev-parse", "--short", "HEAD"][..],
    ]
    .iter()
    .find_map(|args| {
        git(runner, repo, args)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    })
    .unwrap_or_else(|| "HEAD".into())
}

pub fn prepare(
    task: &TaskInfo,
    mode: LaunchMode,
    repo: &RepoInfo,
    home: &Home,
    launch_id: i64,
    git_runner: &dyn CommandRunner,
    gh: &dyn CommandRunner,
) -> Result<Prepared> {
    let wt = home.worktree_dir(task.id);
    let wt_s = wt.to_string_lossy().into_owned();
    let branch_name = format!("agentlink/T{}", task.id);
    let in_worktree = |branch: Option<String>, context: Option<String>| Prepared {
        workdir: wt.clone(),
        worktree: Some(wt.clone()),
        branch,
        context,
    };
    match mode {
        LaunchMode::Read => Ok(Prepared {
            workdir: repo.path.clone(),
            worktree: None,
            branch: None,
            context: None,
        }),
        LaunchMode::Write => {
            let branch = if wt.exists() {
                // A resume: the branch the task's worktree is on.
                let on = git(git_runner, &wt, &["branch", "--show-current"])?;
                match on.trim() {
                    "" => branch_name,
                    b => b.to_string(),
                }
            } else {
                if let Some(parent) = wt.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let base = task.base_branch.as_deref().unwrap_or("HEAD");
                let branch = free_branch(git_runner, &repo.path, &branch_name)?;
                git(
                    git_runner,
                    &repo.path,
                    &["worktree", "add", "-b", &branch, &wt_s, base],
                )?;
                branch
            };
            Ok(in_worktree(Some(branch), None))
        }
        LaunchMode::Review => {
            if wt.exists() {
                return Ok(in_worktree(None, None));
            }
            if let Some(pr) = task.pr.as_deref() {
                let context = prefetch_pr(pr, repo, home, launch_id, &wt_s, git_runner, gh)?;
                Ok(in_worktree(None, Some(context)))
            } else if let Some(branch) = task.branch.as_deref() {
                if let Some(parent) = wt.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                git(
                    git_runner,
                    &repo.path,
                    &["worktree", "add", "--detach", &wt_s, branch],
                )?;
                let base = match task.base_branch.clone() {
                    Some(b) => b,
                    None => current_head(git_runner, &repo.path),
                };
                let range = format!("{base}...{branch}");
                let stat = git(git_runner, &repo.path, &["diff", &range, "--stat"])?;
                Ok(in_worktree(
                    None,
                    Some(format!(
                        "Branch {branch} against {base} (git diff {range}):\n{stat}"
                    )),
                ))
            } else {
                // Nothing named to check out: review the repo as it is.
                Ok(Prepared {
                    workdir: repo.path.clone(),
                    worktree: None,
                    branch: None,
                    context: None,
                })
            }
        }
    }
}

fn prefetch_pr(
    pr: &str,
    repo: &RepoInfo,
    home: &Home,
    launch_id: i64,
    wt: &str,
    git_runner: &dyn CommandRunner,
    gh: &dyn CommandRunner,
) -> Result<String> {
    let dir = home.launch_dir(launch_id);
    std::fs::create_dir_all(&dir)?;
    let view = run(
        gh,
        "gh",
        &[
            "pr",
            "view",
            pr,
            "--json",
            "number,title,body,author,baseRefName,headRefName,headRefOid,url",
        ],
    )?;
    std::fs::write(dir.join("pr.json"), &view)?;
    let diff = run(gh, "gh", &["pr", "diff", pr])?;
    let diff_path = dir.join("review.diff");
    std::fs::write(&diff_path, &diff)?;
    let v: Value = serde_json::from_str(&view).context("gh pr view returned invalid JSON")?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let number = v["number"]
        .as_i64()
        .map_or_else(|| pr.to_string(), |n| n.to_string());
    let head = s("headRefOid");
    if head.is_empty() {
        bail!("gh pr view {pr} gave no headRefOid");
    }
    if let Some(parent) = Path::new(wt).parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(
        git_runner,
        &repo.path,
        &["fetch", "origin", &format!("pull/{number}/head")],
    )?;
    git(
        git_runner,
        &repo.path,
        &["worktree", "add", "--detach", wt, &head],
    )?;
    let mut ctx = format!(
        "PR #{number}: {}\n{}\n{} <- {} ({head})\n\n",
        s("title"),
        s("url"),
        s("baseRefName"),
        s("headRefName"),
    );
    if diff.len() <= INLINE_DIFF_MAX {
        ctx.push_str(&diff);
    } else {
        ctx.push_str(&format!(
            "Diff too large; read {}",
            diff_path.to_string_lossy()
        ));
    }
    Ok(ctx)
}

/// Remove a worktree; its branch (if any) stays.
pub fn remove_worktree(repo: &RepoInfo, path: &Path, git_runner: &dyn CommandRunner) -> Result<()> {
    git(
        git_runner,
        &repo.path,
        &["worktree", "remove", "--force", &path.to_string_lossy()],
    )?;
    Ok(())
}

/// The branch a group chat's background turns edit.
pub fn chat_branch(chat_id: i64) -> String {
    format!("agentlink/chat-{chat_id}")
}

/// `name`, or the first of `name-2`, `name-3`, ... that isn't a branch yet.
/// A branch left by an earlier agentlink (its data reset or moved, so ids
/// start over) keeps its commits and doesn't block the new task or chat.
fn free_branch(git_runner: &dyn CommandRunner, repo: &Path, name: &str) -> Result<String> {
    for n in 1..=100 {
        let candidate = if n == 1 {
            name.to_string()
        } else {
            format!("{name}-{n}")
        };
        if git(git_runner, repo, &["branch", "--list", &candidate])?
            .trim()
            .is_empty()
        {
            return Ok(candidate);
        }
    }
    bail!("no free branch name like {name} in {}", repo.display())
}

/// `-c` flags naming agentlink as the committer when the repo has no
/// identity configured (a commit would fail otherwise).
fn identity(git_runner: &dyn CommandRunner, dir: &Path) -> Vec<&'static str> {
    let set = git(git_runner, dir, &["config", "user.email"]).is_ok_and(|s| !s.trim().is_empty());
    if set {
        Vec::new()
    } else {
        vec![
            "-c",
            "user.name=agentlink",
            "-c",
            "user.email=agentlink@localhost",
        ]
    }
}

/// Commit everything in a chat worktree; `false` when there was nothing.
pub fn commit_chat(wt: &Path, message: &str, git_runner: &dyn CommandRunner) -> Result<bool> {
    if git(git_runner, wt, &["status", "--porcelain"])?
        .trim()
        .is_empty()
    {
        return Ok(false);
    }
    git(git_runner, wt, &["add", "-A"])?;
    let mut args = identity(git_runner, wt);
    args.extend_from_slice(&["commit", "-q", "-m", message]);
    git(git_runner, wt, &args)?;
    Ok(true)
}

/// Create a group chat's worktree on a new branch from a snapshot of the
/// user's tree: an ordinary commit on top of `HEAD` holding the tracked
/// changes, staged or not (`git stash create` makes the tree; the user's tree
/// is not touched). Returns `(worktree, branch, base_commit)`.
pub fn prepare_chat(
    chat_id: i64,
    repo: &RepoInfo,
    home: &Home,
    git_runner: &dyn CommandRunner,
) -> Result<(PathBuf, String, String)> {
    let wt = home.chat_worktree_dir(chat_id);
    let branch = free_branch(git_runner, &repo.path, &chat_branch(chat_id))?;
    let stash = git(git_runner, &repo.path, &["stash", "create"])?
        .trim()
        .to_string();
    let mut base = String::new();
    if !stash.is_empty() {
        let tree = format!("{stash}^{{tree}}");
        let msg = format!("agentlink: snapshot of your working tree for chat C{chat_id}");
        let mut args = identity(git_runner, &repo.path);
        args.extend_from_slice(&["commit-tree", &tree, "-p", "HEAD", "-m", &msg]);
        base = git(git_runner, &repo.path, &args)?.trim().to_string();
    }
    if base.is_empty() {
        base = git(git_runner, &repo.path, &["rev-parse", "HEAD"])?
            .trim()
            .to_string();
    }
    if base.is_empty() {
        bail!(
            "{} has no commit to start the chat's branch from",
            repo.path.display()
        );
    }
    if let Some(parent) = wt.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(
        git_runner,
        &repo.path,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &wt.to_string_lossy(),
            &base,
        ],
    )?;
    Ok((wt, branch, base))
}

/// What the chat's worktree changed since `base` (`git diff --shortstat`,
/// new files included); empty when nothing changed.
pub fn chat_shortstat(wt: &Path, base: &str, git_runner: &dyn CommandRunner) -> Result<String> {
    git(git_runner, wt, &["add", "-A", "-N"])?;
    Ok(git(git_runner, wt, &["diff", "--shortstat", base])?
        .trim()
        .to_string())
}
