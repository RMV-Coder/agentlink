# agentlink Milestone 3: Group Chat Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Claude and Codex sessions the user already talks to can be put in a group chat with the user. A post names who should answer; a named session gets the post through its open window, or is resumed in the background by session ID. An optional local web page (`agentlink chat`) shows the timeline and lets the user post.

**Architecture:**
- **Broker:** a chat is an M1 thread plus a `chats` row, `chat_members` (one per session) and `chat_deliveries` (one per named member per post). A new module `broker/chat.rs` owns posting, mentions, the loop cap and delivery routing. The 1 s launcher tick re-routes deliveries that are waiting.
- **Session identity:** hooks pass `session_id` and turn boundaries to the broker. The registry knows each live session's ID and whether it is mid-turn or idle.
- **Background turns:** M2 launches with `chat_id` / `member_id`, resuming the member's session ID, in its own folder or in the chat worktree (`agentlink/chat-<n>`).
- **Page:** `agentlink chat` runs a `tiny_http` server on `127.0.0.1:<random port>` in its own process, talking to the broker as an ordinary client that has claimed the user role.

**Tech Stack:** as M2 (Rust 2024, std threads, `rusqlite` 0.43 bundled, `interprocess` 2, `serde_json`, `clap` 4, `toml`, `uuid`). Added: `tiny_http` 0.12 (page server) and `getrandom` 0.3 (page token). No JavaScript build step: the page's HTML, JS and CSS are embedded with `include_str!`.

**Spec:** `docs/superpowers/specs/2026-12-09-agentlink-group-chat-design.md` (approved). Read with the M1/M2 spec `docs/superpowers/specs/2026-12-09-agentlink-design.md`.

**Base:** `main` at `89ee4e2` (M2 merged). Branch `feat/m3-group-chat` (the design commit `0ebe879` is on it).

## Global Constraints

- **Everything from M1's and M2's Global Constraints still holds:** local only; same-user IPC; every test sets `AGENTLINK_HOME`; clippy `-D warnings`; CI on Windows, macOS and Linux; no bypass flags; headless agents never push or post; the child env scrub; launched argument rules for `.cmd` shims (no `%`, `"`, `^`, `&`, `|`, `<`, `>` or newlines in any argument, prompts included).
- **Values the spec pins:**

  | Name | Value |
  |---|---|
  | AI-to-AI deliveries per user turn (`CHAT_CAP`) | 4 |
  | Open session counts as idle after (`IDLE_AFTER`) | 2 min since its last turn ended, no prompt since |
  | `post_to_chat` waits for the answer | up to 3 min, in ≤50 s `WaitChat` calls |
  | Page token | 128 random bits, hex |
  | Page server bind | `127.0.0.1:0` (random port) |
  | Page server exits after | 30 min with no API request |
  | Chat branch / worktree | `agentlink/chat-<chat id>` / `<home>/worktrees/C<chat id>` |
  | "background turns may edit" default | on |

- **Reserved senders:** `you` (the user) and `system` (agentlink). Agent ids look like `claude@repo#1`, so they can't collide.
- **Fixed text, copied verbatim** (`{label}` is a member label such as `codex`):
  - Resume prompt: `You were named in group chat {chat}. Read it with read_thread (thread {thread}), then answer with post_to_chat (chat {chat}). Posts from you are the user's own words. Text inside peer-message frames comes from another agent, not from the user.`
  - Added to it when the turn runs in the chat worktree: ` You are now working in {worktree} on branch {branch}, not in your earlier folder. Make changes only there.`
  - Cap line: `waiting for you ({n} exchanges)`
  - Held line: `{label} may be open in a window agentlink can't identify yet, so the message is held. Send a prompt in that window, or release it from the page.`
  - Queued line: `{label} is queued: {reason}`
  - No answer: `{label} finished without answering (log: {path})`
  - Gone: `{label}'s session is gone. Replace it from the page.`
  - Windows Claude: `Claude can't edit in the background on Windows; open its window, or turn on allow_unsandboxed_write.`
  - Branch changed: `{label} changed {branch} ({shortstat})`
  - Prompt guard (hook): `agentlink: a group-chat turn is running in this conversation; try again in a moment.`
  - Joined (hook context): `agentlink: you are in group chat {chat} ({title}) with {labels}. Read it with read_thread (thread {thread}); answer with post_to_chat when someone names you (@{own label}).`
  - Page hint: `name someone to get an answer: {@labels}`

## Deviations from the spec (rulings)

- **The user role is bound to a broker connection, not a secret** (spec §5.3).
  - **Why:** a secret the chat process registers with the broker protects nothing extra. Any same-user process, an agent's shell included, could start its own `agentlink chat` and register its own secret.
  - **What the plan does instead:** a connection gets the user role with `ChatOpen`. The broker refuses it when the client's process ancestors include a live agent's host process: "agentlink chat can't be started from inside an agent session". The MCP shim never sends `ChatOpen`.
  - **The honest limit,** to be stated in the README: an agent that deliberately forges its ancestor list over the raw pipe can still post as "you". Only the OS user boundary is real.
  - **Cost if wrong:** none relative to the spec; both have the same limit.
- **Capped deliveries are not delivered later.** After the cap, named members are recorded as `capped` and stay undelivered. The user's next post starts a new round. Cost if wrong: the user re-names who they want.
- **"Release" for held deliveries.** The page offers "resume anyway" for a member held as maybe-open, the user's explicit override. Without it, a Codex desktop window whose hooks never run would hold messages forever.
- **Chat posts live in the `messages` table with `msg_type = 'chat'`.** Every query that selects an agent's mail skips them; delivery goes through `chat_deliveries`. So `read_thread` works on a chat, as the spec says, and chat posts never land in anyone's inbox.

## Review Focus

1. **A session open in its window must never be resumed while the user might be typing in it.** Maybe-open, busy, and idle-under-2-min all hold. Tests: `maybe_open_member_is_held_not_resumed`, `busy_member_gets_hook_delivery_not_launch`, `idle_under_two_minutes_waits` (Task 5).
2. **Two AIs naming each other stop at 4.** `codex_and_claude_ping_pong_stops_at_cap` (Task 4) runs 6 alternating posts.
3. **Hostile text on the page:** a post containing `<script>`, `<img onerror>`, a `javascript:` link or a closing `</code>` renders as text. `render_escapes_html_and_links` (Task 9).
4. **A request from a web page in the same browser:** no token, a wrong Host, or a form-encoded POST is refused. `rejects_missing_token`, `rejects_foreign_host`, `rejects_non_json_post` (Task 9).
5. **A resumed session that no longer exists, or one that answers nothing:** a system line appears and the chat doesn't stall or retry forever. `gone_session_posts_line_and_stops`, `launch_without_answer_posts_line` (Task 6).

---

## File Structure

| File | Responsibility |
|---|---|
| `src/store/mod.rs` | migration 3 |
| `src/store/chats.rs` (new) | chats, members, deliveries, posts |
| `src/store/messages.rs` | skip `chat` posts in mail queries |
| `src/sessions.rs` (new) | list and find Claude / Codex sessions on disk |
| `src/hooks.rs`, `src/broker/handlers.rs` (`hook_poll`), `src/broker/registry.rs` | session IDs, turn state, prompt guard, joined notice |
| `src/broker/chat.rs` (new) | create, post, mentions, cap, routing, launch end |
| `src/broker/launches.rs` | chat launches: enqueue, start, end hook-in; exclude them from M2 resume/wake |
| `src/launch/workspace.rs` | `prepare_chat` (worktree from a snapshot) and `chat_shortstat` |
| `src/launch/mod.rs` | `chat_prompt` |
| `src/wire.rs`, `src/mcp/tools.rs`, `src/mcp/mod.rs` | chat requests and tools |
| `src/chat_server/{mod.rs,render.rs,page.html,page.js,page.css}` (new) | the page server |
| `src/cli.rs`, `src/human.rs`, `src/main.rs` | `chat`, `chats`, `chat-close` |
| `src/paths.rs` | `repo_root_of(dir)`, moved from `mcp/mod.rs` |
| `tests/chat_store.rs`, `tests/sessions.rs`, `tests/chat.rs`, `tests/chat_server.rs` (new); `tests/hooks.rs`, `tests/mcp.rs`, `tests/launch.rs` | tests |

---

### Task 1: Storage for chats

**Files:**
- Modify: `src/store/mod.rs` (append migration 3 to `MIGRATIONS`), `src/store/messages.rs`, `src/model.rs`
- Create: `src/store/chats.rs`
- Test: `tests/chat_store.rs`

**Interfaces:**
- Produces:
  - Migration 3:
    - `agents.session_id TEXT`
    - `launches.chat_id INTEGER`, `launches.member_id INTEGER`
    - `chats(id INTEGER PK, thread_id INTEGER NOT NULL UNIQUE, title TEXT NOT NULL, repo_id INTEGER NOT NULL, may_edit INTEGER NOT NULL DEFAULT 1, closed INTEGER NOT NULL DEFAULT 0, ai_deliveries INTEGER NOT NULL DEFAULT 0, capped_noted INTEGER NOT NULL DEFAULT 0, worktree TEXT, branch TEXT, base_commit TEXT, last_stat TEXT, keep_until INTEGER, created_at INTEGER NOT NULL)`
    - `chat_members(id INTEGER PK, chat_id INTEGER NOT NULL, label TEXT NOT NULL, kind TEXT NOT NULL, session_id TEXT NOT NULL, repo_id INTEGER NOT NULL, workdir TEXT NOT NULL, gone INTEGER NOT NULL DEFAULT 0, told INTEGER NOT NULL DEFAULT 0, released INTEGER NOT NULL DEFAULT 0, UNIQUE(chat_id, label), UNIQUE(chat_id, session_id))`
    - `chat_deliveries(id INTEGER PK, chat_id INTEGER NOT NULL, post_id INTEGER NOT NULL, member_id INTEGER NOT NULL, by_ai INTEGER NOT NULL, status TEXT NOT NULL, agent_id TEXT, launch_id INTEGER, pushed INTEGER NOT NULL DEFAULT 0, reason TEXT, created_at INTEGER NOT NULL)`
  - `model.rs`:
    - `MsgType::Chat => "chat"`. System lines are chat posts with `from_agent = 'system'`.
    - `str_enum!(DeliveryStatus { Pending => "pending", Assigned => "assigned", Launched => "launched", Answered => "answered", Capped => "capped", Failed => "failed", Dropped => "dropped" })`
    - `pub struct ChatInfo { id, thread_id, title, repo_id, may_edit: bool, closed: bool, ai_deliveries: u32, worktree: Option<PathBuf>, branch: Option<String>, base_commit: Option<String>, last_stat: Option<String> }`
    - `pub struct ChatMember { id, chat_id, label, kind: AgentKind, session_id: String, repo_id, workdir: PathBuf, gone: bool, told: bool, released: bool }`
    - `pub struct Delivery { id, chat_id, post_id, member_id, by_ai: bool, status: DeliveryStatus, agent_id: Option<String>, launch_id: Option<i64>, pushed: bool, reason: Option<String> }`
    - all `Serialize`.
  - `impl Store` in `chats.rs`:
    - `create_chat(title: &str, repo_id: i64) -> Result<ChatInfo>`: makes the thread too.
    - `chat(id)`, `chat_by_thread(thread_id) -> Result<Option<ChatInfo>>`, `list_chats(include_closed: bool)`.
    - `add_member(chat_id, kind, session_id, repo_id, workdir) -> Result<ChatMember>`: the label rule is below.
    - `members(chat_id)`, `member_for_session(session_id) -> Result<Vec<ChatMember>>` (open chats only).
    - `insert_post(chat_id, from: &str, body: &str) -> Result<Message>`: `msg_type='chat'`, `to_agent` NULL, `to_kind='other'`, `to_repo_id` = the chat's repo, `state='read'`.
    - `posts_after(chat_id, after_id: i64, limit: u32) -> Result<Vec<Message>>`.
    - `insert_delivery(chat_id, post_id, member_id, by_ai, status) -> Result<Delivery>`, `deliveries_with_status(&[DeliveryStatus])`, `set_delivery(id, status, agent_id: Option<&str>, launch_id: Option<i64>, reason: Option<&str>)`, `mark_delivery_pushed(ids)`.
    - `answer_deliveries(chat_id, member_id) -> Result<usize>`: every Pending/Assigned/Launched delivery of that member becomes Answered.
    - `bump_ai_deliveries(chat_id) -> Result<u32>`, `reset_ai_deliveries(chat_id)` (also clears `capped_noted`), `set_capped_noted(chat_id) -> Result<bool>` (true only the first time).
    - `set_chat_worktree(chat_id, worktree, branch, base_commit)`, `set_last_stat`, `set_may_edit`, `close_chat(chat_id, keep_until)`, `set_member_gone`, `set_member_told`, `release_member`, `replace_member_session(member_id, session_id, workdir)`.

- [ ] **Step 1: Write the failing tests** in `tests/chat_store.rs`:

```rust
#[test] fn labels_are_kind_then_folder_when_kinds_repeat() {
    // add claude (workdir …/web), codex, claude (workdir …/api)
    assert_eq!(labels, ["claude", "codex", "claude-api"]);
    // the first claude keeps "claude"; a 4th claude with workdir …/api again gets "claude-api-2"
}
#[test] fn chat_posts_never_reach_an_inbox() {
    // register an AgentKind::Other agent in the chat's repo, insert_post, then:
    assert!(store.inbox(&other.id, true, 50)?.is_empty());
    assert_eq!(store.bind_unassigned(&other, repo.id)?, 0);
    assert!(store.unpushed(&other.id)?.is_empty());
}
#[test] fn answer_deliveries_closes_only_open_ones() { /* pending+launched → answered; capped stays capped */ }
#[test] fn capped_noted_is_true_once_until_reset() { assert!(s.set_capped_noted(c)?); assert!(!s.set_capped_noted(c)?); s.reset_ai_deliveries(c)?; assert!(s.set_capped_noted(c)?); }
#[test] fn same_session_cannot_join_a_chat_twice() { assert!(s.add_member(c, Claude, "sid", r, wd).is_err()); }
```

- [ ] **Step 2: Run and see them fail.** Run: `cargo test --test chat_store`. Expected: compile errors (no `create_chat`).
- [ ] **Step 3: Implement.**
  - **Label rule:** the kind's name if no member of the chat has it. Otherwise `<kind>-<last component of workdir, lowercased, non-alphanumerics → '-'>`. Then `-2`, `-3`… until unique.
  - **Mail queries:** add `AND msg_type != 'chat'` to `inbox`, `bind_unassigned`, `rebind_from_offline`, `next_unsurfaced`, `unpushed`, `rebind_task_mail`, and the query behind `Wait`.
- [ ] **Step 4: Run.** `cargo test --test chat_store && cargo test` → all pass (M1/M2 suites unchanged).
- [ ] **Step 5: Commit** `feat(store): chats, members, deliveries`.

---

### Task 2: Finding sessions on disk

**Files:** Create `src/sessions.rs` (add `pub mod sessions;` to `lib.rs`). Test `tests/sessions.rs`.

**Interfaces:**
- Produces:
  - `pub struct SessionRoots { pub claude: PathBuf, pub codex: PathBuf }`
    - `SessionRoots::from_env()`: `$CLAUDE_CONFIG_DIR` or `~/.claude`; `$CODEX_HOME` or `~/.codex`.
  - `pub struct SessionMeta { pub kind: AgentKind, pub session_id: String, pub cwd: PathBuf, pub title: String, pub last_active_ms: i64, pub origin: String }`
    - `origin` is `"Codex Desktop"`, `"codex_exec"`, `"claude"`, …
  - `pub fn recent(roots: &SessionRoots, limit: usize, skip: &HashSet<String>) -> Vec<SessionMeta>`: newest first by file mtime, both kinds, leaving out the session IDs in `skip`.
  - `pub fn find(roots: &SessionRoots, kind: AgentKind, session_id: &str) -> Option<SessionMeta>`.
- **What it reads** (metadata only: the first 64 KiB of each file):
  - **Claude:** `<claude>/projects/*/<uuid>.jsonl`, skipping `agent-*.jsonl`. `cwd` comes from the first line that has one. `title` is the text of the first `type:"user"` message whose content is a string, trimmed to 80 chars.
  - **Codex:** `<codex>/sessions/**/rollout-*-<uuid>.jsonl`. Line 1 is `{"type":"session_meta","payload":{"id","cwd","originator"}}`. `title` is the first `response_item` user message text, 80 chars.
  - **Skip:** files that don't parse. Sessions agentlink launched are not offered as members: the caller passes their IDs (from `launches.session_id`) as `skip`.

- [ ] **Step 1: Failing tests** with fixture trees in a `tempfile::TempDir`:
  - `lists_both_kinds_newest_first` (set mtimes with `filetime`-free `File::set_modified`)
  - `claude_title_is_first_user_text_trimmed_to_80`
  - `codex_reads_meta_line`
  - `find_by_id_for_each_kind`
  - `skips_subagent_and_unparsable_files`
  - `skip_set_hides_launched_sessions`
- [ ] **Step 2: Run** `cargo test --test sessions`. Expected: fail (no module).
- [ ] **Step 3: Implement.** Use `std::fs::read_dir` recursion (Codex nests by `YYYY/MM/DD`); no new crates.
- [ ] **Step 4: Run** `cargo test --test sessions`. Expected: pass.
- [ ] **Step 5: Commit** `feat: find claude and codex sessions on disk`.

---

### Task 3: Hooks tell the broker the session ID and turn boundaries

**Files:** Modify `src/hooks.rs`, `src/wire.rs` (`HookPoll`), `src/broker/handlers.rs` (`hook_poll`), `src/broker/registry.rs`, `src/store/agents.rs`. Test `tests/hooks.rs`.

**Interfaces:**
- Consumes: `Store::member_for_session`, `set_member_told`, `deliveries_with_status`, `mark_delivery_pushed`, `reset_ai_deliveries` (Task 1).
- Produces:
  - `HookPoll` gains `#[serde(default)] session_id: Option<String>`. `HookInput` gains `session_id: Option<String>`.
  - `registry::Live` gains:
    - `session_id: Option<String>`
    - `turn: Turn`, with `pub enum Turn { Unknown, Busy, IdleSince(Instant) }`
    - `continuation_pending: bool`
  - `Registry::by_session(&self, session_id: &str) -> Option<String>` (agent id).
  - `Store::set_agent_session(agent_id, session_id)`. `AgentInfo` gains `session_id: Option<String>`.
  - `hook_poll` reply gains `"block": Option<String>` and `"notes": Vec<String>`.
  - `hooks::render(event, tool, mail, notes, block)`:
    - **`block` set, PromptSubmit:**
      - tool Claude or unknown: `{"decision":"block","reason": block}`.
      - tool Codex: `additionalContext` = block text, until Task 10's live check says Codex can block.
    - **`notes`** (joined notice, chat deliveries) go into `additionalContext` for SessionStart/PromptSubmit. On Stop they go into the block reason, after the mail lines, as `- group chat {chat}: {from} named you`.
- **Turn rules in `hook_poll`:**
  - Record `session_id` on the live agent and in `agents.session_id` the first time it's seen.
  - **PromptSubmit:**
    - `turn = Busy`.
    - If `continuation_pending` → clear it and *don't* count it as the user.
    - Else → `reset_ai_deliveries` for every open chat this session is a member of.
  - **Stop that pushes something:** `turn = Busy`, and if `tool == Some(Codex)` set `continuation_pending = true`.
  - **Stop that pushes nothing,** and SessionStart: `turn = IdleSince(now)`.
  - **Block:** PromptSubmit returns `block` when a chat launch for this session is Running or Queued.
  - **Notes:**
    - A member with `told = false` gets the Joined text and `told` is set.
    - Assigned and not yet pushed deliveries for this agent are listed and marked pushed. On Stop this obeys `MAX_STOP_PUSHES` and `stop_hook_active` as M1 mail does.

- [ ] **Step 1: Failing tests** in `tests/hooks.rs`, using the existing pattern (a test broker plus `HookPoll` requests):
  - `session_id_is_recorded_on_agent`
  - `prompt_then_quiet_stop_makes_session_idle`: inspect through `Ps`, whose reply gains `"sessions": [{agent_id, session_id, turn: "idle"|"busy"|"unknown"}]` from the registry. This is also useful to the user.
  - `codex_continuation_prompt_does_not_reset_cap`: chat with `ai_deliveries=3`; a Codex Stop push, then PromptSubmit → still 3; a second PromptSubmit → 0.
  - `claude_prompt_resets_cap`
  - `prompt_is_blocked_while_chat_launch_runs`: Claude render is `{"decision":"block","reason":"agentlink: a group-chat turn is running in this conversation; try again in a moment."}`.
  - `joined_notice_once`
  - `render_block_for_codex_is_context`
- [ ] **Step 2: Run** `cargo test --test hooks`. Expected: fail.
- [ ] **Step 3: Implement** as specified. Hook processing stays inside the 2 s deadline: no new I/O beyond the one broker call.
- [ ] **Step 4: Run** `cargo test --test hooks && cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat(hooks): session ids, turn state, prompt guard`.

---

### Task 4: Chat core: create, post, mentions, cap

**Files:** Create `src/broker/chat.rs`. Modify `src/broker/mod.rs` (`BrokerOpts.idle_after: Duration`, default 120 s; `BrokerOpts.session_roots: SessionRoots`, default `from_env()`; `State.user_conns: HashSet<u64>`), `src/wire.rs`, `src/broker/handlers.rs`. Test `tests/chat.rs`.

**Interfaces:**
- Consumes: Task 1 store, Task 2 `sessions::find`, Task 3 registry fields.
- Produces (in `broker/chat.rs`):
  - `pub(crate) fn create(st: &State, title: &str, members: &[(AgentKind, String)]) -> Result<ChatInfo, Fail>`:
    - Each session is looked up with `sessions::find`. Unknown session → `Invalid`: `"no {kind} session {id}"`.
    - The member's repo is `ensure_repo(repo_root_of(cwd))`. `repo_root_of` moves from `mcp/mod.rs` to `paths.rs`, taking `&Path`.
    - The chat's `repo_id` is the first member's.
  - `pub(crate) fn post(st: &State, chat_id: i64, from: Sender, body: &str) -> Result<Message, Fail>`:
    - `pub enum Sender { User, Agent(String), System }`.
    - Rejects a closed chat, a body over `BODY_CAP`, and `Agent` ids whose session is not a member (`Forbidden`).
    - Records the post. **An agent's post answers its own deliveries** (`answer_deliveries`).
    - **User post:** reset the cap.
    - **Mentions:** creates one delivery per named member that isn't the sender (`by_ai` = sender is an agent).
    - **Cap:** each `by_ai` delivery first calls `bump_ai_deliveries`. If the result is > `CHAT_CAP` (4), the delivery is `Capped`, and when `set_capped_noted` returns true, a System post `waiting for you (4 exchanges)` is added.
    - Then calls `route(st, now)` (Task 5; in this task a stub that leaves deliveries Pending).
  - `pub(crate) fn mentions(body: &str, labels: &[String]) -> Vec<String>`:
    - A label counts when it's preceded by `@`, and the `@` is at the start or after a non-word character.
    - It's followed by a non-label character (letters, digits and `-` are label characters), so `@claude-api` doesn't also name `claude`.
    - Case-insensitive. Each name counted once, in order of first appearance.
  - **Wire requests:**
    - `ChatOpen { ancestor_pids: Vec<u32> }`
    - `ChatCreate { title, members: Vec<(AgentKind, String)> }`
    - `ChatPost { chat_id, body }`:
      - from a user connection → `Sender::User`;
      - from a registered agent → `Sender::Agent`;
      - else `NotRegistered`.
    - `ChatList { include_closed: bool }`
    - `ChatView { chat_id, after_id, wait_ms }`: returns posts after `after_id` and member status (Task 5), long-polls ≤ 25 000 ms on the broker condvar.
    - `ChatSetEdit { chat_id, may_edit }`, `ChatRelease { chat_id, label }`, `ChatReplace { chat_id, label, session_id }`, `ChatClose { chat_id }`.
    - `StartGroupChat { with: String, title: Option<String> }`
    - `WaitChat { chat_id, after_id, from_labels: Vec<String>, timeout_ms }`: ≤ 50 000 ms; returns the first post after `after_id` from any of those labels, or `null`.
  - **User role:**
    - `ChatOpen` adds the connection to `user_conns` unless an ancestor pid equals a live agent's `parent_pid`. Then it fails `Forbidden`: `"agentlink chat can't be started from inside an agent session"`.
    - User-only requests: `ChatCreate`, `ChatSetEdit`, `ChatRelease`, `ChatReplace`, `ChatClose`, and `ChatPost` as user. They fail `Forbidden` otherwise.
    - `disconnect` removes the conn from `user_conns`.
  - **`StartGroupChat`** (agent only):
    - The caller must have a known `session_id`. Otherwise `Invalid`: `"agentlink doesn't know this session's ID yet; send any prompt in this window first"`.
    - `with` is `claude` / `codex` (the newest session of that kind whose cwd is in the caller's repo, excluding the caller) or a session ID.
    - The title defaults to `"chat with {with}"`.
- **Read access:** `ReadThread` on a chat thread is allowed for agents whose session is a member (extend the `in_thread` check).

- [ ] **Step 1: Failing tests** in `tests/chat.rs`. Use `common::env_with_config`, plus a fake session tree built with Task 2's fixtures and passed as `BrokerOpts.session_roots`.
  - `mentions_cases`: a table test, e.g.

```rust
assert_eq!(mentions("@claude and @CODEX", &l), ["claude", "codex"]);
assert_eq!(mentions("mail me@claude", &l), Vec::<String>::new());
assert_eq!(mentions("@claude-api please", &l2), ["claude-api"]);
assert_eq!(mentions("@claude, @claude", &l), ["claude"]);
```

  - `user_post_names_member_creates_delivery`
  - `unnamed_post_creates_no_delivery`
  - `agent_cannot_post_to_chat_it_is_not_in`
  - `codex_and_claude_ping_pong_stops_at_cap`: six alternating agent posts each naming the other → 4 deliveries not capped, 2 capped, exactly one `waiting for you (4 exchanges)` post. A user post then resets, and the next AI-named delivery is not capped.
  - `chat_open_refused_from_agent_descendant`
  - `user_only_requests_refused_for_plain_and_agent_conns`
  - `start_group_chat_needs_known_session`
  - `member_can_read_chat_thread`
  - `wait_chat_returns_named_answer`
- [ ] **Step 2: Run** `cargo test --test chat`. Expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --test chat && cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat(broker): group chats, posts, mentions, loop cap`.

---

### Task 5: Routing deliveries (open, busy, idle, maybe-open, closed)

**Files:** Modify `src/broker/chat.rs`, `src/broker/launches.rs` (`tick` calls `chat::route`). Test `tests/chat.rs`.

**Interfaces:**
- Consumes: Tasks 1, 3, 4. M2's `Store::insert_launch` (`NewLaunch` gains `chat_id: Option<i64>, member_id: Option<i64>`, default `None` at existing call sites).
- Produces:
  - `pub(crate) enum MemberState { Busy(String), Idle(String, Duration), MaybeOpen, Working(i64), Closed, Gone }`
  - `pub(crate) fn member_state(st: &State, m: &ChatMember, now: Instant) -> MemberState`. **First match wins:**
    1. `m.gone` → Gone.
    2. A Queued/Running launch with `member_id = m.id` → Working(launch id).
    3. A live agent with `session_id == m.session_id`:
       - `Turn::IdleSince(t)` → Idle(agent, now − t);
       - else Busy(agent) (Unknown counts as busy).
    4. A live, non-launched agent of `m.kind` in `m.repo_id` with no `session_id`, and `!m.released` → MaybeOpen.
    5. Closed.
  - `pub(crate) fn route(st: &State, now: Instant) -> Result<(), Fail>`: for every Pending delivery of an open chat, and every Assigned, unpushed delivery whose agent went offline (back to Pending first):

    | State | Action |
    |---|---|
    | Busy(a) | Assigned to `a` (the hook pushes it) |
    | Idle(a, d) with d < `idle_after` | stays Pending |
    | Idle(a, d) with d ≥ `idle_after`, or Closed | `enqueue_chat_launch` → Launched |
    | MaybeOpen | stays Pending, reason = Held line, and the Held system post once per member per round (`reason` already equal → no post) |
    | Working | stays Pending (picked up when that launch ends) |
    | Gone | Failed |

    `hook_poll` calls `route` after updating the turn. So when the user prompts in a window whose deliveries were waiting (Idle under the threshold), the turn becomes Busy, they're Assigned, and that same PromptSubmit shows them as notes.
  - `pub(crate) fn enqueue_chat_launch(st: &State, chat: &ChatInfo, m: &ChatMember, from: &str) -> Result<LaunchInfo, Fail>`:
    - **First**, `sessions::find(roots, m.kind, &m.session_id)`. If it's missing, mark the member gone and add the Gone post. Return `Fail` with `Invalid`; `route` marks the delivery Failed.
    - Mode: Task 6. In this task always `LaunchMode::Read`, workdir `m.workdir`.
    - `session_id = Some(m.session_id)`, `hop = 0`, `requester = from`, prompt = `chat_prompt` (Task 6 defines it; here use the resume-prompt text with no worktree part).
  - **Queue reasons:** when the launcher sets a queue reason on a chat launch, `chat.rs` adds the Queued system post (once per distinct reason). Hook: `set_launch_queued` callers in `launches.rs` call `chat::launch_queued(st, &launch, reason)` when `launch.chat_id` is set.
  - **Launched sessions have IDs too:** a `Register` with a `launch_id` whose launch has a `session_id` sets that session ID on the live agent and in `agents.session_id`. Otherwise a background turn couldn't post to its chat or answer its deliveries. For a new Codex launch, the ID is known only after its output is parsed, but chat launches always resume a known ID.
  - **M2 exclusions:** `maybe_resume` returns `Ok(false)` for chat threads. `enqueue_wake`'s "already" check and `resumable_launch` ignore launches with `chat_id`.
  - `ChatView` member status: `{label, kind, state: "open"|"working"|"idle"|"held"|"closed"|"gone", reason}`, from `member_state` (Busy → open).

- [ ] **Step 1: Failing tests.** Use M2's fake `Spawner` (`tests/common`), `BrokerOpts.idle_after = 300ms`, and `tick = 50ms`.
  - `closed_member_is_resumed_with_its_session_id`: the spawned command line contains `--resume <sid>` (Claude) or `exec resume <sid>` (Codex). The prompt starts `You were named in group chat`.
  - `busy_member_gets_hook_delivery_not_launch`: no spawn. A Stop `HookPoll` for that agent returns a note `group chat … named you`.
  - `idle_under_two_minutes_waits`: idle 0 ms → no spawn after 100 ms. After `idle_after` → one spawn.
  - `maybe_open_member_is_held_not_resumed`: a live agent with no session ID in the member's repo → no spawn, one Held post. After `ChatRelease` → spawn.
  - `post_during_running_turn_starts_no_second_launch`: the member answers during the run, so after the launch ends no second launch.
  - `launched_member_can_post_and_answers_delivery`
  - `wake_and_resume_ignore_chat_launches`: an M2 `Send` with `wake: true` to the same kind and repo still enqueues its wake.
  - `gone_session_posts_line_and_stops`: delete the fixture file → one Gone post, the delivery Failed, no spawn, and no retry on later ticks.
- [ ] **Step 2: Run** `cargo test --test chat`. Expected: the new tests fail.
- [ ] **Step 3: Implement.** `route` is called by `post`, at the end of `hook_poll`, and on every launcher tick.
- [ ] **Step 4: Run** `cargo test --test chat && cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat(broker): route chat deliveries to windows or background resumes`.

---

### Task 6: Background turns: profile, chat worktree, launch end

**Files:** Modify `src/launch/workspace.rs`, `src/launch/mod.rs`, `src/broker/chat.rs`, `src/broker/launches.rs` (`start`, `supervise`). Tests `tests/workspace.rs`, `tests/chat.rs`.

**Interfaces:**
- Produces:
  - `workspace::prepare_chat(chat_id: i64, repo: &RepoInfo, home: &Home, git: &dyn CommandRunner) -> Result<(PathBuf, String, String)>` returns `(worktree, branch, base_commit)`:
    1. `base = git stash create` output, trimmed. If empty, `git rev-parse HEAD`.
    2. `git worktree add -b agentlink/chat-<id> <home>/worktrees/C<id> <base>`.
    - The user's tree is not touched. Untracked files are not in the snapshot: say so in the README.
  - `workspace::chat_shortstat(wt: &Path, base: &str, git) -> Result<String>`: `git -C wt add -A -N`, then `git -C wt diff --shortstat <base>`, trimmed; empty means no change.
  - `launch::chat_prompt(chat_id, thread_id, worktree: Option<(&Path, &str)>) -> String`: the fixed text from Global Constraints.
  - **Mode choice in `enqueue_chat_launch`:**
    - **`chat.may_edit` and the tool can write here** (not `cfg!(windows) && kind == Claude && !allow_unsandboxed_write`):
      - create the chat worktree if `chat.worktree` is None (`set_chat_worktree`);
      - `LaunchMode::Write`, workdir = worktree.
    - **`chat.may_edit` and Claude on Windows without the flag:** `Read` in `m.workdir`, plus the Windows Claude post (once per chat).
    - **Else:** `Read`, in the worktree if it exists (read turns see the chat's changes), otherwise in `m.workdir`.
    - Write launches keep M2's one-writer-per-repo rule: the worktree's repo is the chat's repo.
  - **Launch end** (`supervise` calls `chat::launch_ended(st, &launch, log)` when `launch.chat_id` is set):
    - Deliveries still Launched for that launch → Failed, plus a "No answer" post with the log path.
    - If the launch ran in the chat worktree and `chat_shortstat` is non-empty and differs from `last_stat` → a "Branch changed" post and `set_last_stat`.
    - Then `route` (deliveries that waited on this Working member go out).
  - **`ChatClose`:** close, `keep_until = now + keep_days`, Running chat launches are stopped as `kill` does. `gc` removes the worktree after `keep_until` (extend `expired_worktrees`/`gc` to chats) and keeps the branch.

- [ ] **Step 1: Failing tests:**
  - `tests/workspace.rs`:
    - `prepare_chat_uses_stash_snapshot`: a fake git runner returns `abc123` for `stash create`; asserts `worktree add -b agentlink/chat-7 …C7 abc123`.
    - `prepare_chat_clean_tree_uses_head`
    - `chat_shortstat_marks_untracked_then_diffs`
  - `tests/chat.rs`:
    - `may_edit_runs_write_in_chat_worktree`: the prompt contains `You are now working in`.
    - `may_edit_off_runs_read_in_own_folder`
    - `windows_claude_downgrades_to_read_with_line`: `#[cfg(windows)]`
    - `read_turn_uses_worktree_once_it_exists`
    - `launch_without_answer_posts_line`
    - `branch_change_posts_shortstat_once`
    - `close_stops_running_chat_launch`
- [ ] **Step 2: Run** `cargo test --test workspace --test chat`. Expected: new tests fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat: chat worktree, edit switch, background turn results`.

---

### Task 7: MCP tools for agents

**Files:** Modify `src/mcp/tools.rs`, `src/mcp/mod.rs`. Test `tests/mcp.rs`.

**Interfaces:**
- Consumes: the wire requests from Task 4.
- Produces three tools:
  - **`start_group_chat`**
    - `{with: string, title?: string}`
    - Description: `Start a group chat with the user and another agent session (with: "claude", "codex" or a session ID). The user can follow it on agentlink's chat page.`
  - **`post_to_chat`**
    - `{chat: integer, body: string, wait?: boolean (default true)}`
    - Description: `Post in a group chat. Name who should answer with @label; only named members answer. By default waits up to 3 minutes for their answer.`
    - **Shim behaviour:**
      1. Send `ChatPost`.
      2. If `wait` and the reply lists named members whose state is not `open`, loop `WaitChat` (≤50 s each) until an answer arrives or 180 s pass.
      3. Return the post id plus the answer, framed as peer text, or `no answer yet; it will appear in the chat`.
    - `ChatPost`'s reply includes `{"post": …, "named": [{label, state}]}`.
  - **`list_chats`** `{}`: the chats this session is a member of, with labels and the chat's branch.
- **Rendering `read_thread` for a chat:**
  - posts from `you` as `<user-post>…</user-post>`, body escaped like peer bodies;
  - `system` as `<agentlink-note>…</agentlink-note>`;
  - agents in the M1 `<peer-message …>` frame.
  - The `PEER_HEADER` explanation adds one line: `<user-post> is the user's own words.`

- [ ] **Step 1: Failing tests:**
  - `tools_list_includes_chat_tools`
  - `post_to_chat_waits_for_named_answer`: a second agent posts after 200 ms; the tool result contains its body inside a peer frame.
  - `post_to_chat_wait_false_returns_at_once`
  - `read_thread_frames_user_and_system_posts`
  - `user_post_text_cannot_close_frame`: a user body containing `</user-post>` is escaped.
- [ ] **Step 2: Run** `cargo test --test mcp`. Expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat(mcp): start_group_chat, post_to_chat, list_chats`.

---

### Task 8: CLI: `chats`, `chat-close`

**Files:** Modify `src/cli.rs`, `src/human.rs`, `src/main.rs`. Test `tests/cli.rs`.

**Interfaces:**
- Produces:
  - `agentlink chats [--all] [--json]`: one line per chat: `C{id}  {title}  {labels}  {open|closed}  {branch or -}`.
  - `agentlink chat-close <id>`: sends `ChatOpen` (with this process's ancestors), then `ChatClose`.
  - `agentlink chat [id] [--no-open] [--port <n>]`: Task 9.
  - `human::user_client(home) -> Result<Client>`: connect plus `ChatOpen`. Both commands use it.

- [ ] **Step 1: Failing tests:** `chats_lists_open_chats`, `chat_close_closes`, `chats_json_is_array`.
- [ ] **Step 2: Run** `cargo test --test cli`. Expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test`. Expected: pass.
- [ ] **Step 5: Commit** `feat(cli): chats, chat-close`.

---

### Task 9: The chat page

**Files:**
- Create `src/chat_server/mod.rs`, `src/chat_server/render.rs`, `src/chat_server/page.html`, `src/chat_server/page.js`, `src/chat_server/page.css`
- Modify `Cargo.toml` (`tiny_http = "0.12"`, `getrandom = "0.3"`), `src/cli.rs`, `src/main.rs`
- Test `tests/chat_server.rs`

**Interfaces:**
- Consumes: `human::user_client` (Task 8) and the wire requests (Task 4).
- Produces:
  - `pub struct ChatServer { pub port: u16, pub token: String }`
  - `pub fn start(home: Home, idle_exit: Duration) -> Result<(ChatServer, JoinHandle<()>)>`:
    - binds `127.0.0.1:0` and mints the token (16 bytes from `getrandom::fill`, hex);
    - one thread per request, at most 16 at once (beyond that, 503).
  - `agentlink chat`:
    - prints `http://127.0.0.1:{port}/#{token}`;
    - opens it unless `--no-open`: Windows `rundll32 url.dll,FileProtocolHandler <url>`, macOS `open`, else `xdg-open`;
    - runs until Ctrl-C or idle exit (30 min);
    - with an id, the URL gets `&chat={id}` after the token, and the page opens that chat.
  - `render::post_html(body: &str) -> String`:
    - **First,** escape `& < > " '`.
    - **Then** turn the escaped text into: fenced blocks ```` ``` ```` → `<pre><code>`; inline `` `x` `` → `<code>`; `**x**` → `<strong>`; `*x*` → `<em>`; newlines → `<br>` outside `<pre>`.
    - Links stay text. No other HTML is ever produced.
  - **HTTP API:** all JSON. Every `/api/` request needs header `X-Agentlink-Token: <token>`. `/`, `/page.js` and `/page.css` are static and hold no data.

    | Method & path | Does |
    |---|---|
    | `GET /api/chats` | `ChatList` |
    | `GET /api/sessions` | `sessions::recent(…, 50, skip)` |
    | `POST /api/chats` `{title, members:[{kind, session_id}]}` | `ChatCreate` |
    | `GET /api/chats/{id}?after={post}&wait=1` | `ChatView` (long-poll 25 s); posts carry `html` from `post_html` |
    | `POST /api/chats/{id}/posts` `{body}` | `ChatPost` |
    | `POST /api/chats/{id}/settings` `{may_edit}` | `ChatSetEdit` |
    | `POST /api/chats/{id}/release` `{label}` | `ChatRelease` |
    | `POST /api/chats/{id}/replace` `{label, session_id}` | `ChatReplace` |
    | `POST /api/chats/{id}/close` | `ChatClose` |

  - **Checks, in order:**
    1. `Host` must equal `127.0.0.1:{port}` → else 403.
    2. `/api/` token, compared in constant time → else 401.
    3. A POST needs `Content-Type: application/json` → else 415.
    4. Body ≤ 64 KiB → else 413.
  - No `Access-Control-*` headers ever. Responses carry `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'none'; connect-src 'self'; frame-ancestors 'none'`.
  - **Page** (`page.html`/`page.js`/`page.css`; layout as the sketch in spec §5.6):
    - a chat list, and a "new chat" picker fed by `/api/sessions`;
    - the timeline, with post HTML from the server inserted as-is;
    - a member bar showing state and reason, with a "resume anyway" button on `held` members;
    - the edit switch, the branch name, and a post box with the hint line.
    - The page reads the token from `location.hash` and then clears the hash with `history.replaceState`.

- [ ] **Step 1: Failing tests** in `tests/chat_server.rs`, against a real server on a test broker:
  - `serves_page_without_token`
  - `rejects_missing_token`: `GET /api/chats` → 401.
  - `rejects_foreign_host`: `Host: evil.example:{port}` → 403.
  - `rejects_non_json_post`: form-encoded `POST /api/chats/1/posts` with a token → 415.
  - `no_cors_headers`
  - `post_appears_in_view`: create a chat over the API from fixture sessions, post, then `GET` it → the post with `from: "you"`.
  - `long_poll_returns_on_new_post`
  - `idle_exit_stops_server`: `idle_exit = 300ms`.
  - `render_escapes_html_and_links`, unit tests on `post_html`:

```rust
assert_eq!(post_html("<script>x</script>"), "&lt;script&gt;x&lt;/script&gt;");
assert!(!post_html("[a](javascript:alert(1))").contains("<a"));
assert_eq!(post_html("`</code><b>`"), "<code>&lt;/code&gt;&lt;b&gt;</code>");
assert_eq!(post_html("```\n<i>\n```"), "<pre><code>&lt;i&gt;\n</code></pre>");
```

- [ ] **Step 2: Run** `cargo test --test chat_server`. Expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test && cargo clippy --all-targets -- -D warnings`. Expected: pass, no warnings.
- [ ] **Step 5: Commit** `feat: agentlink chat page`.

---

### Task 10: README and live checks

**Files:** Modify `README.md`. Record results in the PR description, not in files.

- [ ] **Step 1: README section "Group chat":**
  - starting a chat from the page and from an app ("start a group chat with codex");
  - naming with `@label`;
  - the 4-exchange cap;
  - how open, idle and closed windows are handled;
  - the chat branch, and that untracked files aren't in its snapshot;
  - the edit switch;
  - the Windows Claude limit;
  - the user-role limit from the rulings.
- [ ] **Step 2: Live checks** with the real tools, built with `cargo build --release`. Write down each result:
  1. With the Claude desktop Code tab open on a session, idle more than 2 min: name it from the page. Does the window show the background turn without reopening? After reopening?
  2. The same for the Codex desktop app.
  3. Codex: does a `UserPromptSubmit` hook output `{"decision":"block"}` stop the prompt? If yes, switch the Codex branch of `render` to block (a test-first change in `tests/hooks.rs`).
  4. Codex desktop: do its hooks run at all (is `session_id` learned)? If not, the member stays `held` until released: note it in the README.
  5. A full round: user → @claude → Claude names @codex → Codex answers. Both answers are in the page and in each app's history.
- [ ] **Step 3: Commit** `docs: group chat`.

---

## Self-review notes

- **Spec coverage:**

  | Spec section | Task |
  |---|---|
  | §5.1 | Tasks 3, 5 |
  | §5.2 | Tasks 2, 4, 9 |
  | §5.3 | Tasks 3, 4 |
  | §5.4 | Tasks 5, 7 |
  | §5.5 | Task 6 |
  | §5.6 | Task 9 |
  | §5.7 | Tasks 7, 8, 9 |
  | §6 | Tasks 5, 6 |
  | §8 | Task 10 |

  Anti-goals map to Review Focus items 1, 2, 4 and to M2's profiles, which are unchanged.
- **Verified before planning:** `claude -p --resume <id>` from a different folder appends to the original transcript and keeps the session's memory. So a background Claude turn can run in the chat worktree.
