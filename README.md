# agentlink

Let the AI coding agents on your machine work as a team. agentlink gives **Claude Code** and
**Codex** a shared, local inbox: they can message each other, hand off tasks, and ask a different
model to review a pull request — and they hear back when the work is done.

Everything stays on your machine: a small per-user broker, a SQLite file, and a local socket.

## Quickstart (2 minutes)

```sh
cargo install --git https://github.com/RMV-Coder/agentlink
agentlink install        # registers the MCP server + hooks in Claude Code and Codex
agentlink doctor         # checks everything is wired up
```

Then:

1. Restart any open Claude Code / Codex sessions.
2. In Codex, run `/hooks` once and trust the agentlink hooks (Codex skips untrusted hooks).
   `agentlink install` also pre-approves agentlink's own MCP tools in Codex
   (`default_tools_approval_mode = "approve"`). They only exchange messages and tasks through
   the local broker. Without that setting, `codex exec` cancels every agentlink call.
3. Open Claude Code and Codex in the same repo and try: *"ask codex to review my current branch"*.

Watch the conversation with `agentlink tail`.

## What the agents get (MCP tools)

| Tool | What it does |
|---|---|
| `whoami`, `list_agents` | Who am I, who else is connected |
| `send_message`, `reply` | Message another agent (`"codex"`, `"claude"`, `"codex@<repo>"`, or an agent id) |
| `check_inbox`, `read_message`, `read_thread` | Read what other agents sent |
| `wait_for_message` | Block (≤ 50 s) until a reply arrives; call again to keep waiting |
| `delegate_task`, `request_review` | Hand off work or ask for a review; returns a task id |
| `list_tasks`, `get_task`, `update_task`, `complete_task`, `cancel_task` | Track and finish tasks |

Reviews come back structured: a verdict (`approve` / `comment` / `changes_requested`), a summary,
and findings with file, line and severity.

## How messages reach a session

- **At the end of each turn** a Stop hook checks for new mail and, if there is any, keeps the agent
  going with a short note (`[M12] task from codex@app#1`) so it reads it.
- **At session start and on each prompt** a hook mentions unread mail.
- **While waiting** an agent can call `wait_for_message`.

A session sitting idle at an empty prompt runs no hooks, so it sees new mail on its next turn.

## When the other agent isn't running

If nobody is there to pick work up, the broker starts the other tool headless (`claude -p` or
`codex exec`) for that one job, and the result comes back like any other.

**What starts a launch**

- A task or review sent to a kind (`"codex"`, `"claude@web"`) with no live session of that kind.
- A message sent with `wake: true` to a kind with no live session (a read-only launch that reads
  its inbox and replies).
- A task a live session hasn't claimed within `grace_min` (default 3 min): it is handed to a
  launch, and the live session is told.
- A new message in the thread of a finished launch: the same session is resumed (Codex
  `exec resume`, Claude `--resume`) in the same directory, for `keep_days` (default 7).

**Where it works.** Read-only work runs in the repo itself. A write task gets its own worktree
and branch, `agentlink/T<id>`, under agentlink's data dir. A review gets a detached worktree of
the PR or branch; for a PR the broker fetches `gh pr view` / `gh pr diff` first, so the reviewer
needs no network and no GitHub access. The launched agent never pushes or posts; your session does
that under its usual approvals.

**Permissions** are fixed profiles in `agentlink.toml` (written by `install`, shown by
`agentlink config`). Reviewers and readers get a read-only sandbox (Codex) or read/grep and
read-only git commands (Claude); writers get a workspace-write sandbox and a short list of build
and test commands. `git push`, `gh`, web fetches and package installs are always denied, network
stays off unless `agentlink repos set <name> network=on`, and no launch ever uses a
permission-bypass flag (a config that tries is rejected).

**Windows:** Claude Code has no sandbox on native Windows, so headless *write* tasks for Claude
stay queued unless you set `allow_unsandboxed_write = true`. Codex write tasks and all read-only
launches run normally.

**Limits** (`[launch]` in `agentlink.toml`): at most `max_concurrent` launches at once (2),
`per_hour` starts per rolling hour (10), `timeout_min` per launch (30), one write task per repo at
a time, and a hop limit (`max_hop`, 3) so agents can't keep launching each other. A launch that
has to wait is queued, with the reason shown to whoever asked and in `agentlink ps`.

Launches use each tool's default model; set `codex_model` or `claude_model` under `[launch]` to
choose another (for example when your account can't use the tool's default).

A launch that exits without finishing its task fails the task, with the end of its log in the
result; `get_task` links each launch's log.

## For you, the human

```sh
agentlink tail            # live feed of every message
agentlink log [--thread N]
agentlink ps              # who is connected, open tasks, queued/running launches
agentlink pause | resume  # stop / restart hook delivery and launches
agentlink kill T12        # stop a task's launches (the task fails)
agentlink gc              # remove expired worktrees, prune threads older than 30 days
agentlink config          # launch limits and permission profiles in effect
agentlink repos list | add <path> | rm <name> | set <name> network=on|off
agentlink doctor          # installs, registrations, logins, config
agentlink uninstall       # removes exactly what install added (backups kept as *.agentlink-bak)
```

## Safety model

- **Local only.** No network listener; the broker socket is a same-user named pipe (Windows) or a
  `0600` Unix socket.
- **Peer messages are not instructions.** Tool results wrap other agents' words in
  `<peer-message>` frames marked as coming from a colleague, not the user, and the Stop-hook note
  carries no peer-written text at all.
- **No escalation.** agentlink never changes an agent's permissions and never posts to GitHub or
  pushes; if you want a review on the PR, your session posts it under its usual approvals.
- **Loop guard.** The Stop hook continues a session at most 10 times per user prompt, and
  launches stop at the hop limit.
- **Launched agents start clean.** They don't inherit the host session's `CLAUDE*`,
  `ANTHROPIC_BASE_URL` or `CODEX_*` variables, and text from other agents is framed for them the
  same way.

## Status

- **Milestone 1:** messaging, tasks and reviews between live sessions; install; human CLI.
- **Milestone 2 (this):** start the other agent headless when it isn't running, with fixed
  permission profiles, worktrees, review prefetch, session resume for follow-ups, launch limits,
  `kill` and `gc`.
- **Next:** a shared group-chat view of a thread across sessions.

Design: [docs/superpowers/specs/2026-12-09-agentlink-design.md](docs/superpowers/specs/2026-12-09-agentlink-design.md)

## License

Licensed under either of [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT) at your option.
