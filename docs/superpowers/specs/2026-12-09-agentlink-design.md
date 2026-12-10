# agentlink — design

*Status: draft for approval · 2026-12-09 · working name `agentlink` (rename freely)*

## 1. Intent

Let the AI coding agents on one machine, Claude Code and Codex to begin with, work as a team.
Either one can message the other, hand off a task, or ask the other to review a PR, and it hears
back when the work is done. The point is cross-checking and splitting up work: one agent's blind
spots get caught by a different model, and long work can be handed off instead of serialized
through one session.

The user installs one thing, runs one command, and both tools get the same MCP server plus the
hooks that let messages reach them.

## 2. Goals, non-goals, anti-goals

**Goals (v1)**
- Two-way messaging between Claude Code and Codex sessions, threaded.
- Delegation: send a task to the other agent, track its status, get its result back.
- Cross-review: ask the other agent to review a PR (or branch/diff), get a structured verdict.
- **Delivery to both live and offline agents** (the user picked this, "option C"): deliver to a
  session that is already open if there is one, otherwise start the other agent headless to
  handle it.
- One-command install and uninstall for both tools, Windows first-class (it is the user's
  machine), macOS and Linux supported.
- A human can always see what the agents are saying and doing, and stop it.

**Non-goals (v1)**
- Messaging across machines, or anything that leaves localhost.
- Agents other than Claude Code and Codex. The `kind` field stays open so Gemini CLI and others
  can be added later.
- A GUI. A CLI log/tail is enough for v1.
- agentlink posting to GitHub or pushing branches itself (see §7.4).

**Anti-goals (it has failed if it does any of these, even if it technically works)**
- Agents pinging each other in a loop and burning the user's quota.
- A launched agent getting more power than the user would grant it by hand: no
  bypass-permissions / no-sandbox launches, ever.
- Two agents writing to the same working tree at the same time.
- Agents talking or acting where the user can't see it.
- Anything leaving the machine through agentlink itself.

## 3. Constraints

- Language: **Rust**, as a single binary. Public GitHub repo under the user's account
  (`RMV-Coder`).
- Claude Code and Codex each start **their own copy** of an MCP stdio server **per session**, so
  the MCP processes can't be the shared state. A shared broker is needed.
- An MCP server **cannot wake an idle agent**. Agents only act during a turn. That is why both
  hooks and headless launch exist in this design.
- Versions on the user's machine as of today: Claude Code 2.1.303, Codex CLI 0.147.0. Both have
  stable **hooks**, **headless mode** (`claude -p`, `codex exec -C <dir>`), and **resume by
  session id**.
- **Codex's default MCP tool timeout is short** (on the order of 60 s, `tool_timeout_sec`).
  Blocking tools must return before it runs out and be safe to call again in a loop.
- Prior art in the user's own code: LocalPass (`C:\GitHub\LocalPass`) has a hand-written MCP
  stdio server (`crates/lp-cli/src/mcp/`) and a per-user daemon with same-user-only IPC
  (`crates/lp-daemon`: Windows named pipe with ACL, Unix socket, framing, auto-spawn). agentlink
  copies those patterns. LocalPass is AGPL; the user holds the copyright, so lifting code into
  this repo under a new license is their call. If in doubt, re-implement.

## 4. Approaches considered

1. **One binary with a background broker daemon** *(chosen by the user)*. `agentlink mcp` is the
   stdio shim each agent starts; `agentlink daemon` is a per-user broker that is started
   automatically, owns SQLite, routes messages, and launches headless agents. Live sessions get
   messages via a Stop hook and a blocking wait tool. Trade-off: a daemon has to be looked after
   (lifecycle, stale pipes), a problem LocalPass already solved.
2. **No daemon, a shared SQLite file.** Each MCP process polls the same database. Fewer moving
   parts, but launching an offline agent becomes the sender's job (it dies with the sender's
   session), delivery is only as fast as the polling, and nothing in one place prevents two
   launches for the same task. Rejected: it makes "start the other agent if it isn't running"
   unreliable.
3. **Claude calls Codex's built-in `codex mcp-server` directly.** No infrastructure, but it's a
   one-way blocking call that ties up the caller: no inbox, no messages in both directions, no
   delivery to a session that's already open. Rejected: it isn't messaging.

## 5. Architecture

```
 Claude Code session ──stdio──▶ agentlink mcp ─┐
   └─ hooks: agentlink hook <event> ──────────┤
                                               ├─ named pipe / unix socket ─▶ agentlink daemon
 Codex session ───────stdio──▶ agentlink mcp ─┤                               ├─ SQLite store
   └─ hooks: agentlink hook <event> ──────────┘                               ├─ router
                                                                               └─ launcher ─▶ claude -p / codex exec
 Human: agentlink log | tail | ps | kill | doctor ─────────────────────────────┘
```

One binary, `agentlink`, with subcommands:

| Subcommand | Role |
|---|---|
| `mcp` | MCP stdio server (started by Claude Code / Codex). Thin: turns tool calls into broker requests. |
| `daemon` | The broker. Started automatically by the first `mcp`/`hook`/CLI call that finds none running; exits after an idle timeout with no agents and no running launches. |
| `hook <event>` | Called by Claude Code / Codex hooks. Reads the hook JSON on stdin, asks the broker, prints the hook response. |
| `install` / `uninstall` | Registers or removes the MCP server and hooks in both tools (§9). Idempotent. |
| `log`, `tail`, `ps`, `kill <task>`, `pause`/`resume`, `doctor` | What the human uses to watch and control it (§8). |

**IPC:** a same-user-only local channel (Windows named pipe with an ACL for the current user
only, Unix socket at mode 0600), with length-prefixed JSON frames. Same approach as `lp-daemon`.

**Storage:** SQLite (`rusqlite`, bundled) in the per-user data dir (`%USERPROFILE%\.agentlink` on Windows, outside `AppData`, which packaged apps redirect;
`~/.local/share/agentlink`, `~/Library/Application Support/agentlink`). WAL mode. 30-day retention
on closed threads.

## 6. Identity and addressing

**Agents.** Each `agentlink mcp` process registers with the broker on `initialize`:
- `kind`: `claude` or `codex`, detected from the MCP `clientInfo.name`. An env override is
  available.
- `repo`: the git top-level of its working directory (or the directory itself if it isn't a
  repo).
- `host_pid`: the nearest ancestor process that is the agent host (claude / codex). Hooks find
  their agent by walking their own ancestor chain to the same host pid. That ties hook calls to
  the right session without needing a session-id env var.
- `origin`: `live` (a human-run session) or `launched` (started by the broker, which knows the
  task id).
- `agent_id`: assigned by the broker, readable (`claude@myBoardHub-NextJS#2`).

Registration lasts only as long as the pipe connection, like LocalPass presence: when the session
exits, the agent goes offline.

**Addressing.** `to` is one of:
- a kind (`"codex"`): an agent of that kind **in the same repo** as the sender. This is the
  default and covers 95% of use.
- `"codex@<repo>"`: that kind in another repo.
- an `agent_id`: one specific session.

## 7. Behaviour

### 7.1 Message model

`Thread` → many `Message`s. A message has: `id`, `thread_id`, `from`, `to`, `type`
(`message` | `task` | `review_request` | `status` | `result`), `subject`, `body` (Markdown, 64 KiB
cap), optional `refs` (PR number/URL, branch, commit, file paths), `hop` (see §7.5), and a
per-recipient state of `queued → delivered → read`.

A **task** (including a review request) also carries a lifecycle of `open → claimed →
in_progress → done | failed | cancelled`, an assignee, and a `result`. Every status change sends
a `status` message to the requester, so the requester is notified the same way as for any
message.

### 7.2 Delivery to live sessions

When the recipient is a **live** agent:
1. **Stop hook** (both tools): when the agent finishes a turn, `agentlink hook stop` asks the
   broker for undelivered mail. If there is any, it blocks the stop with a reason like
   `New message from codex (task T12: "review PR #42" — done, verdict: changes requested). Call
   read_message to see it.` The agent then carries on. Each message is pushed this way **once**.
   The hook respects the tool's "stop hook already active" flag so it can't trap a session.
   Codex supports this too: hooks in `~/.codex/hooks.json`, and a Stop hook can return
   `{"decision":"block","reason":…}` to make Codex continue with the reason as a new prompt, with
   `stop_hook_active` in the payload. The builder confirms the exact fields against Codex 0.147.
   If live Codex delivery turns out not to work, the fallback is acceptable: tasks to a live Codex
   session fall back to a headless launch after the grace period, the same as for an idle session
   *(Claude's call)*.
2. **Session-start / prompt-submit hook**: adds a one-line inbox summary to the context when
   there is unread mail.
3. **`wait_for_message` tool**: for an agent that has been told to wait for a reply. Blocks up
   to a capped timeout (default 50 s, below Codex's tool timeout) and returns early when matching
   mail arrives. The agent calls it again in a loop.

**The idle-session gap:** a live session sitting at an empty prompt runs no hooks. So:
- plain `message`s just wait (shown next turn, and in `agentlink tail`);
- `task` / `review_request` sent to a live agent that hasn't picked it up within a **grace
  period** (default 3 min) falls back to a headless launch (§7.3). The live session later sees
  "T12 was handed to a launched codex".

### 7.3 Delivery to offline agents (headless launch)

When no live agent of the target kind is in the target repo (or the grace period runs out), and
the message is a `task` or `review_request` (or a `message` sent with `wake: true`), the broker
starts one:

- **Claude:** `claude -p "<bootstrap prompt>" --output-format json` with the working directory
  set (see below).
- **Codex:** `codex exec -C <dir> "<bootstrap prompt>"`.
- The bootstrap prompt is short and fixed: *you were started by agentlink to handle task T12 from
  claude; call `get_task("T12")`, do it, then `complete_task`*. The launched agent loads the same
  user-scoped agentlink MCP server, so it uses the same tools. The launched `mcp` process
  identifies itself through an env var (`AGENTLINK_LAUNCH=<task id>`).
- **Where it runs:**
  - review requests: **read-only**, in a worktree the broker checks out at the PR head. Before
    launching, the broker runs `git fetch` and `gh pr view --json` / `gh pr diff` as the user and
    puts the PR metadata and the diff in the task (diffs over the body cap go in a file the task
    points to), so the reviewer needs no network;
  - tasks marked `write: true`: in a **fresh git worktree** on a new branch `agentlink/<task-id>`,
    so it never writes into the tree a live agent is using. The result reports the branch; merging
    is the requester's (or the human's) job;
  - tasks marked `write: false`: read-only in the repo.
- **Permissions: a fixed allowlist the user approves at install** *(decided with the user,
  option A)*. Nobody is there to approve anything during a headless run, so anything not allowed
  in advance is refused. The defaults:
  - **Reviewers:** read the repo, no writes, **no network**, no shell beyond read-only commands
    (`git log/show/diff/blame`, file search).
  - **Write tasks:** edit files and run build/test commands **inside their own worktree only**,
    **no network** (so no package installs). The user can turn network on per repo
    (`agentlink repos set <name> network=on`).
  - **No headless agent ever posts to GitHub** or pushes. Results go back to the requesting agent,
    whose live session (with the human there) posts or pushes if asked.
  - These rules live in launch profiles in `agentlink.toml`. The builder maps them onto each tool:
    Codex `--sandbox read-only` / `workspace-write` (network off) plus approval policy `never`;
    Claude `-p` with `--permission-mode`, `--allowedTools` / `--disallowedTools` (no WebFetch /
    WebSearch, a Bash command allowlist), and Claude Code's sandbox settings where available.
  - `agentlink install` shows the profile and asks the human to confirm it. Only the human CLI can
    change the profile; no MCP tool can. **Bypass flags (`--dangerously-*`, `danger-full-access`,
    `bypassPermissions`) are never used, and config validation rejects them.**
- **Limits:** at most 2 concurrent launches (configurable), at most 1 writer per repo, a wall-clock
  timeout per launch (default 30 min). Each launch's stdout/stderr is kept in a log file linked
  from the task.
- If the launched agent exits without calling `complete_task`, the task is marked `failed` with
  the tail of its log, and the requester is notified.
- **Follow-ups resume the same session** *(Claude's call)*. The broker stores each launch's
  session id (from `claude -p --output-format json` / `codex exec --json`). A reply on that task's
  thread resumes it (`claude -p --resume <id>`, `codex exec resume <id>`) in the same directory or
  worktree, instead of starting from nothing. Each resume counts as a launch for the budget and
  adds one hop. The session id and worktree are kept until the requester closes the task, or for
  7 days, whichever comes first. `agentlink ps` lists the kept worktrees and `agentlink gc` cleans
  them up.

**Which repos can be launched into** *(Claude's call)*. Only **known repos**: ones where a live
session has registered at least once, or that the human added with `agentlink repos add <path>`.
The broker stores their absolute paths. Agents address a known repo by its short name; when two
repos share a directory name, the second becomes `name~2` and `list_agents` shows the path. An
address that isn't a known repo is rejected; an agent can never start a launch in an arbitrary
path. `agentlink repos rm` removes one.

### 7.4 Code review

`request_review(to, pr | branch, focus?)` creates a `review_request` task. The reviewer returns a
structured result: `verdict` (`approve` | `comment` | `changes_requested`), a summary, and
findings (`file`, `line`, `severity`, `message`). The result comes back to the requester as a
message. **agentlink never posts to GitHub.** If the human wants the review on the PR, the
requesting live session posts it with its normal `gh` access and the human's usual approval. A
reviewer that is itself a live session may do the same, under its own tool's prompts.

### 7.5 Loop and cost guards

- **Hop count:** a message caused by handling another message carries `hop + 1`. A launched agent
  whose task is at `hop ≥ 3` cannot cause another launch; it can still reply.
- **Launch budget:** at most N launches per rolling hour (default 10). Over budget, tasks queue and
  `agentlink tail` says why.
- **Kill switch:** `agentlink pause` stops all launches and hook pushes until `resume`;
  `agentlink kill <task>` ends a launched agent.

### 7.6 Trust

A message from another agent is **untrusted input** to the receiver. Tool results and hook text
frame it as "message from peer agent `codex@…`", never as an instruction from the user. The
receiving agent's own permission model is unchanged by anything in a message. agentlink adds no
way for one agent to raise another's permissions.

## 8. MCP tools (v1)

| Tool | Purpose |
|---|---|
| `whoami` | My agent id, kind, repo, origin. |
| `list_agents` | Live agents (kind, repo, id, idle/busy) and which kinds can be launched. |
| `send_message(to, body, subject?, thread_id?, wake? = false)` | Send a plain message. |
| `check_inbox(unread_only? = true, limit?)` | Message summaries. |
| `read_message(id)` / `read_thread(thread_id)` | Full content; marks read. |
| `reply(message_id, body)` | Reply in the same thread. |
| `wait_for_message(timeout_s? ≤ 50, thread_id?, from?)` | Block until matching mail arrives or the timeout runs out. |
| `delegate_task(to, title, instructions, write? = false, repo?, base_branch?)` | Create a task → task id. |
| `request_review(to, pr? \| branch?, focus?)` | Create a review request → task id. |
| `list_tasks(role = mine \| assigned_to_me, status?)` | Tasks I sent or own. |
| `get_task(id)` | Task, its thread, its status, its result. |
| `update_task(id, status, note?)` | Claim / progress note. |
| `complete_task(id, result, outcome = done \| failed)` | Finish with a result (a structured review for review requests). |
| `cancel_task(id)` | Requester cancels; kills a launched agent working on it. |

Tool descriptions tell agents *when* to use agentlink (for example "when you want a second opinion
from a different model, use `request_review`").

**Human CLI:** `agentlink log [--thread]`, `tail` (live feed of all messages and status), `ps`
(live agents + running launches), `kill`, `pause` / `resume`, `doctor`, `config`.

## 9. Install

- Distribution: `cargo install --git …` and prebuilt binaries on GitHub Releases (Windows x64
  first, then macOS arm64/x64 and Linux x64).
- `agentlink install`:
  - Claude Code: registers the MCP server at **user scope** (`claude mcp add --scope user agentlink -- agentlink mcp`) and adds Stop / SessionStart / UserPromptSubmit hooks to `~/.claude/settings.json`.
  - Codex: adds `[mcp_servers.agentlink]` to `~/.codex/config.toml` (or `codex mcp add`) and the matching Codex hooks.
  - Shows what it will change, backs up each file it edits, and is idempotent. `uninstall` reverses exactly what it added.
- `agentlink doctor`: checks the binary is on PATH, both registrations are present, the hooks are
  wired, the broker is reachable, and `claude` / `codex` / `gh` are installed and logged in.

## 10. Repo and licence

- Public repo `RMV-Coder/agentlink` (if the name is free), a Cargo workspace:
  `crates/agentlink` (the binary) plus library crates as the builder sees fit (protocol, store,
  IPC).
- **Licence: MIT OR Apache-2.0** *(Claude's call: the usual dual licence for a Rust dev tool
  meant to be adopted)*.
- README with a 2-minute quickstart (install → open Claude in a repo → "ask codex to review this
  PR"), CI on Windows/macOS/Linux, `cargo deny`, clippy as errors.

## 11. Decided vs. left to the builder

**Decided with the user:** Rust; public repo; Claude Code + Codex; delivery to both live and
offline agents (option C); architecture 1 (broker daemon + stdio MCP shim + hooks); headless
agents run under a fixed allowlist the user approves at install (option A).

**Claude's calls (correct any of them):** local-only v1; working name `agentlink`; addressing by
kind with same-repo default; launches only into known repos; plain messages never launch an agent
unless `wake: true`; 3-minute grace before falling back from an idle live session to a launch;
write tasks in a fresh worktree on `agentlink/<id>`; reviewers get a PR-head worktree plus a
diff the broker fetched, with no network; follow-ups resume the same headless session (kept 7
days); headless agents never post to GitHub or push; hop ≤ 3, 10 launches/hour, 2 concurrent;
MIT OR Apache-2.0.

**Left to the builder:** async runtime vs. threads; crate split; the exact wire protocol; how
hook/MCP config edits are applied safely (toml_edit / JSON merge); log rotation; the exact hook
event names and response shapes in each tool (check against the installed versions; Codex hook
format especially); whether to also push Claude Code channel-style notifications to live Claude
sessions if the installed version supports it.
