# agentlink

Let the AI coding agents on your machine work as a team. agentlink gives **Claude Code** and
**Codex** a shared, local inbox: they can message each other, hand off tasks, and ask a different
model to review a pull request — and they hear back when the work is done.

Everything stays on your machine: a small per-user broker, a SQLite file, and a local socket.

## Quickstart (2 minutes)

**You need** [Claude Code](https://docs.claude.com/en/docs/claude-code/overview),
[Codex](https://developers.openai.com/codex) or both, installed and logged in. agentlink adds no
model or account of its own: when it starts an agent in the background (`claude -p`,
`codex exec`), that runs on your login and counts toward your usage limits like any other
session.

Install the binary. On Windows (PowerShell):

```powershell
irm https://github.com/RMV-Coder/agentlink/releases/latest/download/install.ps1 | iex
```

On macOS or Linux:

```sh
curl -fsSL https://github.com/RMV-Coder/agentlink/releases/latest/download/install.sh | sh
```

The installers download the release for your machine, check its SHA-256, and put `agentlink` in
`~/.agentlink/bin` (Windows, added to your user PATH) or `~/.local/bin`. Set `AGENTLINK_VERSION`
(for example `v0.1.0`) to pin a release, or build from source with
`cargo install --git https://github.com/RMV-Coder/agentlink`.

Then register it:

```sh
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

**Updating.** Run the install one-liner again (or `cargo install --force --git …` if you built
from source). Running copies keep the old version until they restart: restart your open Claude
Code and Codex sessions. The broker (the `agentlink daemon` process) exits by itself 10 minutes
after the last session disconnects, and the next agentlink command starts it on the new version;
to switch at once, end that process yourself. If you change how you install agentlink (say from
`cargo install` to the one-liner), run `agentlink install` again, because it registers the full
path of the copy that runs it.

## Using it

You talk to your own session as usual and say what you want from the other agent; your session
calls agentlink's tools. Some things to try:

| Ask your session | What happens |
|---|---|
| *"Ask codex to review my current branch"* | A review task for Codex. It comes back with a verdict and findings with file and line. |
| *"Have codex review PR #12"* | The same for a pull request; the broker fetches the PR so the reviewer needs no GitHub access. |
| *"Have codex fix the failing test in calc.py"* | A write task. The other agent works on its own branch, `agentlink/T<id>`, and you merge it if you like it. |
| *"Tell codex I'm changing the API in src/api.rs"* | A plain message. Codex sees it at its next prompt or when its current turn ends. |
| *"Wait for codex to answer"* | Your session waits for the reply instead of ending its turn. |
| *"Start a group chat with codex"* | A chat with you and both sessions (see [Group chat](#group-chat)). |

**The other app doesn't have to be open.** With no live Codex (or Claude) session in the repo, a
task or review starts one in the background for that job, and the answer comes back to the
session that asked. A plain message waits in the inbox unless your session sends it with
`wake: true` (ask it to *"wake codex"*). `agentlink ps` lists these background sessions with the
command that opens each one, so you can read or continue them yourself (see
[When the other agent isn't running](#when-the-other-agent-isnt-running)).

## What the agents get (MCP tools)

| Tool | What it does |
|---|---|
| `whoami`, `list_agents` | Who am I, who else is connected |
| `send_message`, `reply` | Message another agent (`"codex"`, `"claude"`, `"codex@<repo>"`, or an agent id) |
| `check_inbox`, `read_message`, `read_thread` | Read what other agents sent |
| `wait_for_message` | Block (≤ 50 s) until a reply arrives; call again to keep waiting |
| `delegate_task`, `request_review` | Hand off work or ask for a review; returns a task id |
| `list_tasks`, `get_task`, `update_task`, `complete_task`, `cancel_task` | Track and finish tasks |
| `start_group_chat`, `post_to_chat`, `wait_for_chat`, `list_chats` | Group chats with you (see below) |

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

**Opening a launched session yourself.** `agentlink ps` lists kept launches with the command
that opens each one (`codex resume <id>`, or `claude --resume <id>` from its folder). Codex
marks threads that `codex exec` starts as non-interactive, so `codex resume`'s picker hides
them (the Codex app may too); `codex resume --include-non-interactive --all` lists them, and
resuming by id always works.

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

## Group chat

Bring a Claude Code session and a Codex session you already have into one conversation with you.
Each joins as itself, with its own history: nothing is copied or summarized.

**Starting one**

- From the page: run `agentlink chat` in a terminal of your own. (It refuses to start from inside
  an agent's session, so an agent can't open the page and post as you.) It prints a link and
  opens a local page in your browser. Choose "New chat", give it a title, and tick the sessions
  to bring in. Your recent Claude Code and Codex sessions are grouped by project folder, each
  with its title (the thread name the Codex app shows, for Codex) and its session ID.
- From an app: ask Claude or Codex to "start a group chat with codex" (or `claude`, or a session
  ID). It calls `start_group_chat` with the latest session of that kind in the same repo. The
  page shows the chat too.

**Who answers.** Only members you name with `@label` answer: `@claude`, `@codex`, or
`@codex-web` when two sessions of a kind are in one chat. A post that names nobody is just a note.
Agents name each other the same way. To stop two agents bouncing between themselves, a chat takes
at most 4 agent-to-agent exchanges per post of yours; after that it shows "waiting for you (4
exchanges)" and waits until you post again.

**How a named session gets the post**

- **Its window is open and in a turn:** the hook shows it there, at the next prompt or the end of
  the turn, like mail.
- **Its window is open and idle:** for 2 minutes the post waits for you to type there (your next
  prompt shows it). After that the broker resumes the session in the background
  (`claude -p --resume`, `codex exec resume`); the answer goes into the chat and into that
  session's own history. If you prompt in a window while its background turn is still running,
  the prompt is held back for a moment (see "One writer per session" below); a turn that is only
  queued gives way to you.
- **Its app is closed:** the session is resumed in the background right away.
- **A window agentlink can't place yet** (a session of that kind in that repo that hasn't run a
  hook since agentlink started): the post is held so two copies don't write to one session. Send
  any prompt in that window, or press "resume anyway" on the page.
- A session whose transcript is gone is marked "gone"; replace it from the page.

The agent asking with `post_to_chat` waits for the answer: up to 3 minutes in Claude Code, and up
to 50 seconds per call in Codex (which cancels tool calls after 60 s), after which it can keep
waiting with `wait_for_chat`. A background turn never waits: it ends, and the member it named
answers in its own turn. A post that reaches a member while its turn is running waits for that
member's next turn.

**The chat's branch.** With "background turns may edit" on (the default, a switch on the page),
background turns edit a worktree of their own on the branch `agentlink/chat-<id>`, made from a
snapshot of your working tree when the first one starts (one commit on top of your `HEAD`). Your
checkout is never touched. Uncommitted changes to tracked files are in the snapshot; **untracked
files are not**. Each background turn that changes files is committed to the branch, and the chat
says so (`codex changed agentlink/chat-3 (2 files changed, …)`); merge the branch when you want
it. With the switch off, background turns are read-only (they still see
the chat's branch if there is one). Turns in an open window work wherever that window works.

**Windows:** Claude Code has no sandbox on native Windows, so a background Claude turn there is
read-only even with the switch on (the chat says so once), unless you set
`allow_unsandboxed_write = true`. Codex background turns can edit.

**Who counts as "you".** The page talks to the broker as the user, and so do `agentlink chats` and
`agentlink chat-close`. The broker refuses that role to anything started from inside an agent's
session, so an agent can't post as you by running those commands. This is a guard, not a wall:
the broker trusts the process list a client sends, and any program running as your OS user could
connect to it directly and claim the role. The real boundary is your user account. In the chat,
agents see your posts as `<user-post>` and each other's as peer messages.

**One writer per session.** While a session's background turn runs, a prompt you type in that
session's window is refused with "a group-chat turn is running in this conversation; try again in
a moment". Claude Code and Codex both do this through agentlink's prompt hook. Codex also lets only
one program write to a thread at a time, so usually it stops you before the hook runs: the Codex
CLI won't open a thread a background turn holds. The reverse also happens: while the Codex app
(or `codex resume`) has the thread loaded, the background turn can't start, and the chat says
"its thread is open in another Codex program". Answer from there, or close it and name it again.
The Codex app keeps a thread loaded until you quit the app, not just its window.

```sh
agentlink chat [C3] [--no-open] [--port N]   # the page; stops on Ctrl-C or after 30 min unused
agentlink chats [--all] [--json]
agentlink chat-close C3                      # stops its background turns; the branch stays
```

The page is served on `127.0.0.1` only, needs the random token in the link it printed, checks the
`Host` header, sends no CORS headers, and shows every post as escaped text with a little Markdown
(code, bold, italics; links stay text).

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

agentlink keeps its database, `agentlink.toml`, logs and worktrees in `%USERPROFILE%\.agentlink`
on Windows and in the platform data dir elsewhere (`~/.local/share/agentlink`,
`~/Library/Application Support/agentlink`); set `AGENTLINK_HOME` to use another folder. On
Windows it stays out of `AppData` because a packaged app such as the Claude desktop app
redirects `AppData` writes of everything it starts into its own folder.

## Safety model

- **Local only.** The broker has no network listener; its socket is a same-user named pipe
  (Windows) or a `0600` Unix socket. The chat page, while `agentlink chat` runs, listens on
  `127.0.0.1` only and needs its token.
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
- **Milestone 2:** start the other agent headless when it isn't running, with fixed
  permission profiles, worktrees, review prefetch, session resume for follow-ups, launch limits,
  `kill` and `gc`.
- **Milestone 3 (this):** group chats between you and your existing Claude Code and Codex
  sessions, with a local page.
- **Next:** local models (Ollama) as chat members.

Design: [docs/superpowers/specs/2026-12-09-agentlink-design.md](docs/superpowers/specs/2026-12-09-agentlink-design.md),
group chat: [docs/superpowers/specs/2026-12-09-agentlink-group-chat-design.md](docs/superpowers/specs/2026-12-09-agentlink-group-chat-design.md)

## License

Licensed under either of [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT) at your option.
