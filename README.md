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
Milestone 2 will start the other agent headless when nobody is there to pick up a task.

## For you, the human

```sh
agentlink tail            # live feed of every message
agentlink log [--thread N]
agentlink ps              # who is connected, which tasks are open
agentlink pause | resume  # stop / restart hook delivery
agentlink repos list | add <path> | rm <name>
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
- **Loop guard.** The Stop hook continues a session at most 10 times per user prompt.

## Status

- **Milestone 1 (this):** messaging, tasks and reviews between live sessions; install; human CLI.
- **Milestone 2 (next):** start the other agent headless when it isn't running (with a fixed,
  user-approved permission allowlist), resume sessions for follow-ups, launch budgets.

Design: [docs/superpowers/specs/2026-12-09-agentlink-design.md](docs/superpowers/specs/2026-12-09-agentlink-design.md)

## License

Licensed under either of [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT) at your option.
