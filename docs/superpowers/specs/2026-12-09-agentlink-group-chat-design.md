# agentlink milestone 3: group chat — design

Status: draft for review. It builds on M1 (live messaging) and M2 (headless launch), both on `main`.

## 1. Intent

The user already has 1:1 conversations: one with Claude (a Claude Code session, usually in the Claude desktop app's Code tab) and one with Codex (usually in the Codex desktop app). They want those **same conversations** to become one three-way group chat. In it they can watch Claude and Codex talk to each other and join in, and either AI can be asked to change code.

There are two ways in, and either is enough:
- **A shared page** (optional): a local web page showing one timeline. The user reads and posts there.
- **The apps themselves**: with the page closed, the user keeps talking to Claude or Codex in its own window ("ask codex what it thinks"). The two AIs still message each other, and the conversation still happens.

The user chose:
- one shared place, as an optional view;
- answers only from whoever is named;
- code changes allowed;
- a local web page started by `agentlink chat`;
- an open window that has gone idle answers through a background resume, and the AI that asked waits for the answer (§5.4).

Calls the designer made, which the user can overturn, are marked *(designer's call)*.

## 2. Goals, non-goals, anti-goals

**Goals**
- A group chat is a thread with members. The members are specific sessions, each identified by its tool's session ID, plus the user.
- A message names who should answer (`@claude`, `@codex`). Only the named members are asked to answer.
- Delivery to a named member:
  - **The session is open** (connected through its app window): the mail goes through that window's hooks, as in M1.
  - **The session is closed:** agentlink resumes it in the background by session ID, and the reply is added to that session's own history.
- `agentlink chat` opens a browser tab with the timeline, a box to post in, and member status ("open", "working…", "closed").
- Either AI may change code when asked (see §5.5).

**Non-goals for M3**
- **The ChatGPT app:** it only connects to remote HTTPS MCP servers, and agentlink is local only.
- **The Claude desktop Chat tab:** it has a separate MCP config and no hooks.
- **Ollama and local models:** this is the next project, after M3.
- More than one human, and access from another machine.

**Anti-goals** (it fails even if it works if…)
- agentlink writes a turn into a conversation the user might be typing in at that moment (two writers on one transcript).
- Two AIs keep messaging each other and burn usage while the user is away.
- The page exposes agentlink to the network, to other local users, or to web pages open in the same browser.
- A background session gets more power than M2's profiles allow, uses a bypass flag, pushes, or posts to GitHub.

## 3. Constraints

- Everything from M1 and M2 still holds:
  - peer text is framed as non-instructions;
  - no permission-bypass flags;
  - headless agents never push or post;
  - the env scrub;
  - launch limits (`max_concurrent`, `per_hour`, hop limit, one writer per repo);
  - Windows Claude has no sandbox (`allow_unsandboxed_write`).
- **agentlink's first network listener** is the page server:
  - it exists only while `agentlink chat` runs;
  - it binds to `127.0.0.1` on a random port;
  - every request needs a fresh random token;
  - the broker itself still has no listener.
- **Checked on this machine** (Claude Code 2.1.303, codex-cli 0.147):
  - `claude -p --resume <id>` keeps the same session ID and transcript file, and remembers earlier turns.
  - `codex exec resume <id>` appends to the same rollout file.
  - Codex desktop chats are stored in `~/.codex/sessions` (originator "Codex Desktop"), the same place `codex exec resume` reads.
  - Both tools' hooks receive `session_id` on stdin.

## 4. Approaches considered

All three keep group-chat logic (membership, mentions, delivery) in the broker. They differ only in where the shared page comes from.

1. **A local web page served by `agentlink chat` (chosen).**
   - The listener exists only while the user is using the page.
   - A browser renders code blocks and long replies well.
   - Cost: agentlink's first listener, so local-only binding and the token must be done right.
2. **A terminal chat (`agentlink chat` as a text UI).**
   - No listener at all.
   - Long, code-heavy replies read poorly.
3. **The broker serves the page all the time.**
   - Nothing to start.
   - A listener runs whenever the broker runs, even for users who never chat. Dropped.

The user picked 1.

## 5. Design

### 5.1 Session identity

- The hooks pass the `session_id` they already receive in `HookPoll`.
- The broker records it on the agent that the poll resolves to.
- From then on, an open session is a live agent with that session ID.
- A launched agent records its session ID as in M2.
- A **member** is (kind, session ID, the repo and directory it last worked in). It is not an agent id, which lasts only one connection.
- If the same session reconnects, it is still the same member.
- **"Maybe open"** *(designer's call)*: the broker treats a member as open whenever it isn't sure. An example is a live agent of that kind in the member's directory whose session ID it hasn't learned yet, because no hook has run. A message for a maybe-open member is held, never resumed. The risk agentlink must not take is writing into a window that's in use.
- **Turn activity:** the hooks also tell the broker when a member's turn starts (`UserPromptSubmit`) and ends (`Stop` that pushes nothing). An open member is **busy** during a turn. It is **idle** when its last turn ended at least 2 minutes ago and no prompt has come since. If the broker can't tell, the member counts as busy.

### 5.2 Group chats

- A group chat is an M1 thread marked `group`, with a member list and an optional title.
- **Created from the page:** the user picks one Claude session and one Codex session from a list of recent ones, with title or first prompt, directory and last activity.
  - Claude sessions come from `~/.claude/projects/**/<id>.jsonl`.
  - Codex sessions come from `~/.codex/sessions/**`.
  - Pasting a session ID also works.
- **Created from an app:** a new MCP tool `start_group_chat(with)` makes the calling session and the named kind (or session) members.
- Each member's next turn in its own window is told it is in the chat. The page lists the chat.
- The user is always a member, shown as **you**.

### 5.3 Posting and naming

- **Page posts:**
  - Labelled `from="you"`.
  - Delivered to the AIs as the user's words, through the shared page. They are not framed as peer text: the user wrote them.
  - Only the `agentlink chat` process can post as "you" *(designer's call)*. At startup it creates a one-time secret, held in memory and never written to disk, and registers it with the broker. Every "you" post carries that secret. An agent, which can open the broker's pipe but can't read that process's memory, can't post as the user.
- **AI posts:**
  - A new MCP tool, `post_to_chat(chat, body)`. Replying in a group thread with `reply` also counts.
  - Framed as peer text for the other AI, exactly as in M1.
- **Names:**
  - `@claude` and `@codex` name that member. With two sessions of one kind, the name is their short label (e.g. `@claude-web`).
  - A post that names nobody is recorded and shown, and nobody is asked to answer.
  - On the page, a hint under the box says "name someone to get an answer".
- **Loop cap:** at most **4 AI-to-AI deliveries per turn from the user**. After that the broker adds a system line, "waiting for you", and further names are recorded but not delivered until the user acts again.
- **What resets the cap** *(designer's call)*:
  - a post from the page;
  - a prompt the user types in a member's window, reported by `UserPromptSubmit`.

  A prompt that is really a Stop-hook continuation doesn't count: Codex treats the Stop reason as a new prompt, so a `UserPromptSubmit` that follows the broker's own push to that agent is ignored. Chat deliveries use this cap instead of M2's hop limit. All of M2's other limits still apply.

### 5.4 Delivery

When a post names a member:
- **The session is open and busy (mid-turn):** the mail goes to that agent as in M1. It sees it at the end of its current turn through the Stop hook.
- **The session is open and idle** (user's choice B): it is treated as closed and resumed in the background, as below. While that background turn runs, its window must not take a prompt:
  - In Claude Code, the `UserPromptSubmit` hook blocks a prompt typed there with "a group-chat turn is running in this conversation; try again in a moment".
  - Codex's hooks block a prompt the same way (`decision: block` with a `reason`; checked in openai/codex's hooks engine).
  - Codex also enforces one writer per thread (`~/.codex/thread-writer-locks/`): a second program can't resume a thread another holds. Live check 2026-12-11: while the Codex app had the thread loaded, the background `codex exec resume` failed with "already has an active writer", and the chat said the thread is open in another Codex program. After the app was quit, the same post ran. So for Codex the lock is the main guard and the hook a second layer.
- **The session is maybe-open** (§5.1): the mail is held until the broker knows.
- **The session is closed:** the broker queues a resume launch (M2 machinery: limits, queue reasons, logs, `kill`).
  - The prompt says: "You were named in group chat N. Read it with `read_thread`, then answer with `post_to_chat`."
  - The working directory is set as in §5.5.
- **A launch has to wait** (budget, pause, concurrency): the queue reason appears in the chat as a system line.
- **The page shows member status:**
  - open (live);
  - working (a launch is running for it);
  - closed;
  - queued, with the reason.

**The AI that asked waits** (user's choice C). When an AI names another member that is not open and busy, its `post_to_chat` call waits for the answer by default: up to 3 minutes, in the 50-second chunks `wait_for_message` already uses. The answer arrives in the asking AI's own turn. This works when the user is chatting in an app window with the page closed. With `wait: false` it returns at once.

The resumed turn lands in that session's own transcript. So when the user next opens that conversation in its app, the group-chat turns are part of it.

### 5.5 Code changes

- **An open session** changes code in place, with its normal approvals, as it would in a 1:1 chat.
- **A resumed (background) session:**
  - Works in the chat's own worktree and branch, `agentlink/chat-<n>`. It is created the first time a background turn needs to write, from the repo's current branch plus a snapshot of its uncommitted changes, made with `git stash create` and leaving the user's tree untouched *(designer's call)*.
  - Once the worktree exists, **every** background turn in that chat works there, read-only ones included, so they see each other's changes *(designer's call)*. An open member is told the branch name in the chat.
  - Uses M2's write profile.
  - Follows M2's one-writer-per-repo rule, so two background turns never edit at once.
  - The user reviews and merges that branch. The chat page shows its name and a diff summary after each turn that changed it.
  - Before the worktree exists, read-only turns run in the session's own directory.
  - A per-chat switch, "background turns may edit", is on by default and shown on the page *(designer's call)*. With it on, background turns use the write profile in the chat worktree. With it off, they use the read profile. The broker never guesses from the wording of a post.
- **A member outside any git repository:** until the chat has a worktree, there is nothing to make one from, so its background turns run read-only in its own folder, and the chat says so once: "codex can't edit in the background: <folder> isn't in a git repository, so its turns are read-only."
- **Claude on Windows:** a background turn may only write with `allow_unsandboxed_write = true`. Otherwise it runs read-only, and the chat shows "Claude can't edit in the background on Windows; open its window, or turn on allow_unsandboxed_write".
- Never: push, `gh`, bypass flags, posting anywhere outside agentlink.

### 5.6 The page

`agentlink chat [chat-id]`:
- Starts a small HTTP server inside that process, bound to `127.0.0.1:<random port>`.
- Opens `http://127.0.0.1:<port>/#<token>` in the default browser.
- Talks to the broker as an ordinary client, through the existing pipe or socket.

**Security**
- The token is 128 random bits and must be on every request.
- The `Host` header must equal `127.0.0.1:<port>`, which blocks DNS rebinding.
- No CORS headers. State changes are POST-only with a JSON body.
- All peer and model text is rendered as escaped text plus a safe subset of Markdown (code blocks, inline code, emphasis, links shown as text). No raw HTML.
- No external scripts, fonts or CDNs. Everything is embedded in the binary.

**Lifetime**
- The server exits when the command is stopped (Ctrl-C) or after 30 minutes with no tab connected.
- The group chat itself lives on in the broker.

**Live updates** use long-polling (or server-sent events) against the broker's existing tail.

**Sketch**

```
┌ agentlink · group chat 3: "refactor the auth module" ─────────────────────┐
│ you · claude (myBoardHub, open) · codex (myBoardHub, closed)               │
├────────────────────────────────────────────────────────────────────────────┤
│ you     @claude how should we split session.ts?                            │
│ claude  I'd pull the Redis adapter out first … @codex does that match …   │
│ codex   (resumed) Agreed, with one caveat: …                               │
│ ·  codex changed agentlink/chat-3 (2 files, +40 −12)                       │
│ ·  waiting for you (4 exchanges)                                           │
├────────────────────────────────────────────────────────────────────────────┤
│ [ name someone to get an answer: @claude @codex            ] [Send]        │
└────────────────────────────────────────────────────────────────────────────┘
```

### 5.7 CLI and tools

- **CLI:**
  - `agentlink chat [id]` opens the page.
  - `agentlink chats` lists the chats.
  - `agentlink chat-close <id>`: a closed chat delivers nothing more.
- **MCP tools:** `start_group_chat`, `post_to_chat`, `list_chats`. `read_thread` already works for group threads.

## 6. Failure cases

- **A member's session no longer exists** (transcript deleted): the resume fails. The chat shows "codex's session is gone", and the user can replace the member from the page.
- **A resume exits without posting:** the chat shows "codex finished without answering" with a link to the log, like M2's failed tasks.
  If it exited with an error, the chat says "codex couldn't answer:" and the cause from the log instead. Codex won't resume a thread that another Codex program (the Codex app, a `codex` window) has open; that line says so in plain words.
- **The user posts while a member's background turn is running:** the post is queued for that member's next turn and doesn't start a second launch (M2's one-launch-per-thread rule).
- **A member's window is opened while it is being resumed in the background:** the window and the background turn would both write to one session. The broker can't prevent the user opening the window. It does mark the member "working" on the page, and the Stop hook's note in the app says a background turn is in progress. See §8.

## 7. Left to the builder

- Storage schema (members, chat flags, the cap counter) and migrations.
- The HTTP endpoints, the page's HTML/JS/CSS (embedded via `include_str!`), and polling versus SSE.
- How recent sessions are listed and labelled from the two tools' files, as long as only metadata is read for the list.
- The exact system-line wording.

## 8. Open points to verify while building

- Does an open app window show turns added by a background resume without being reopened? This decides whether a reopened window can be stale. Test it with both apps.
- ~~Whether Codex's `UserPromptSubmit` hook can block a prompt~~: it can (see §5.4).
- How the hooks tell a real user prompt from a Stop-hook continuation in each tool (§5.3).
- When a resumed session works in the chat worktree, its earlier history refers to the original directory. The prompt has to say clearly where it now is.
