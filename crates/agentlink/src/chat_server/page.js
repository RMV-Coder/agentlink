// agentlink chat page. Post HTML comes from the server already escaped;
// everything else is set with textContent.
"use strict";

const hash = new URLSearchParams(location.hash.slice(1).replace(/^([0-9a-f]{32})/, "token=$1"));
// The token leaves the address bar at once; this tab keeps it so a reload works.
if (hash.get("token")) sessionStorage.setItem("agentlink-token", hash.get("token"));
const TOKEN = sessionStorage.getItem("agentlink-token") || "";
let current = Number(hash.get("chat")) || null;
history.replaceState(null, "", location.pathname);

const $ = (id) => document.getElementById(id);
let lastPost = 0;
let poll = null;
let members = [];
let posting = false;

async function api(method, path, body) {
  const init = { method, headers: { "X-Agentlink-Token": TOKEN }, signal: body && body.signal };
  if (method === "POST") {
    init.headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body && body.data !== undefined ? body.data : body || {});
  }
  const r = await fetch(path, init);
  const v = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(v.error || r.statusText);
  return v;
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function show(which) {
  for (const id of ["empty", "picker", "chat"]) $(id).hidden = id !== which;
}

async function loadChats() {
  const list = await api("GET", "/api/chats" + ($("show-closed").checked ? "?all=1" : ""));
  const ul = $("chats");
  ul.replaceChildren();
  for (const c of list) {
    const li = el("li", (c.id === current ? "on " : "") + (c.closed ? "closed" : ""), c.title);
    li.title = "chat " + c.id;
    li.addEventListener("click", () => openChat(c.id));
    ul.append(li);
  }
  return list;
}

function memberLine(m) {
  const li = el("li");
  li.append(el("strong", "", "@" + m.label), " ");
  li.append(el("span", "state", m.state));
  if (m.state === "held") {
    const b = el("button", "small", "resume anyway");
    b.type = "button";
    b.addEventListener("click", () => act("release", { label: m.label }));
    li.append(b);
  }
  if (m.state === "gone") {
    const b = el("button", "small", "replace");
    b.type = "button";
    b.addEventListener("click", () => replaceMember(m));
    li.append(b);
  }
  if (m.reason) li.append(el("span", "reason", m.reason));
  return li;
}

function renderChat(chat) {
  $("chat-title").textContent = chat.title + (chat.closed ? " (closed)" : "");
  $("may-edit").checked = !!chat.may_edit;
  $("may-edit").disabled = chat.closed;
  $("branch").textContent = chat.branch ? "branch " + chat.branch : "";
  $("close-chat").hidden = chat.closed;
  $("composer").hidden = chat.closed;
  members = chat.members || [];
  $("members").replaceChildren(el("li", "", "you"), ...members.map(memberLine));
  $("post-body").placeholder =
    "name someone to get an answer: " + members.map((m) => "@" + m.label).join(" ");
}

function who(p) {
  if (p.from === "you") return "you";
  if (p.from === "system") return "·";
  return (p.refs && p.refs.label) || p.from;
}

function addPosts(posts) {
  const ol = $("timeline");
  const atEnd = ol.scrollHeight - ol.scrollTop - ol.clientHeight < 40;
  for (const p of posts) {
    if (p.id <= lastPost) continue;
    lastPost = p.id;
    const kind = p.from === "you" ? "you" : p.from === "system" ? "system" : "agent";
    const li = el("li", kind);
    const head = el("div");
    head.append(el("span", "who", who(p)), el("span", "when", new Date(p.created_at).toLocaleTimeString()));
    const text = el("div", "text");
    text.innerHTML = p.html; // escaped and limited by the server (render.rs)
    li.append(head, text);
    ol.append(li);
  }
  if (atEnd) ol.scrollTop = ol.scrollHeight;
}

async function follow(id, ctl) {
  while (!ctl.signal.aborted && id === current) {
    try {
      const r = await fetch(`/api/chats/${id}?after=${lastPost}&wait=1`, {
        headers: { "X-Agentlink-Token": TOKEN }, signal: ctl.signal,
      });
      const v = await r.json();
      if (!r.ok) throw new Error(v.error || r.statusText);
      renderChat(v.chat);
      addPosts(v.posts);
      $("chat-error").textContent = "";
    } catch (e) {
      if (ctl.signal.aborted) return;
      $("chat-error").textContent = "Lost the connection (" + e.message + "); retrying.";
      await new Promise((r) => setTimeout(r, 2000));
    }
  }
}

async function openChat(id) {
  if (poll) poll.abort();
  current = id;
  lastPost = 0;
  $("timeline").replaceChildren();
  show("chat");
  try {
    const v = await api("GET", `/api/chats/${id}`);
    renderChat(v.chat);
    addPosts(v.posts);
  } catch (e) {
    $("chat-error").textContent = e.message;
    return;
  }
  loadChats();
  poll = new AbortController();
  follow(id, poll);
}

async function act(what, data) {
  try {
    const v = await api("POST", `/api/chats/${current}/${what}`, { data });
    if (v && v.members) renderChat(v);
    $("chat-error").textContent = "";
  } catch (e) {
    $("chat-error").textContent = e.message;
  }
}

async function replaceMember(m) {
  const list = (await api("GET", "/api/sessions")).filter((s) => s.kind === m.kind);
  const pick = list
    .map((s, i) => `${i + 1}. ${s.title || "(untitled)"} — ${s.cwd} (${s.session_id.slice(0, 8)})`)
    .join("\n");
  const n = Number(prompt(`Replace @${m.label} with which ${m.kind} session?\n${pick}`));
  if (n >= 1 && n <= list.length) act("replace", { label: m.label, session_id: list[n - 1].session_id });
}

// Windows paths differ only in case and trailing slashes from one tool to the next.
const folderKey = (p) => {
  const t = p.replace(/[\\/]+$/, "");
  return /^[A-Za-z]:/.test(t) ? t.toLowerCase().replace(/\//g, "\\") : t;
};
const folderName = (p) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;

// Sessions grouped by folder; the list comes newest first, so groups do too.
function byFolder(list) {
  const groups = new Map();
  for (const s of list) {
    const k = folderKey(s.cwd);
    if (!groups.has(k)) groups.set(k, [s.cwd, []]);
    groups.get(k)[1].push(s);
  }
  return [...groups.values()];
}

async function openPicker() {
  if (poll) poll.abort();
  current = null;
  show("picker");
  $("picker-error").textContent = "";
  const ul = $("picker-sessions");
  ul.replaceChildren(el("li", "hint", "Loading sessions…"));
  try {
    const list = await api("GET", "/api/sessions");
    ul.replaceChildren();
    if (!list.length) ul.append(el("li", "hint", "No Claude Code or Codex sessions found."));
    for (const [cwd, sessions] of byFolder(list)) {
      const group = el("li", "folder");
      const head = el("div", "folder-head");
      head.append(el("strong", "", folderName(cwd)), " ", el("span", "meta", cwd));
      const inner = el("ul");
      for (const s of sessions) {
        const li = el("li");
        const box = el("input");
        box.type = "checkbox";
        box.value = JSON.stringify({ kind: s.kind, session_id: s.session_id });
        const label = el("label");
        label.append(box, " ", el("strong", "", s.kind), " ", s.title || "(untitled)");
        const when = new Date(s.last_active_ms).toLocaleString();
        const meta = el("div", "meta", `${s.origin} · ${when} · `);
        meta.append(el("code", "sid", s.session_id));
        li.append(label, meta);
        inner.append(li);
      }
      group.append(head, inner);
      ul.append(group);
    }
  } catch (e) {
    $("picker-error").textContent = e.message;
  }
}

async function createChat() {
  const picked = [...document.querySelectorAll("#picker-sessions input:checked")].map((b) => JSON.parse(b.value));
  const title = $("picker-title").value.trim();
  if (!title || !picked.length) {
    $("picker-error").textContent = "Give it a title and pick at least one session.";
    return;
  }
  try {
    const c = await api("POST", "/api/chats", { data: { title, members: picked } });
    $("picker-title").value = "";
    openChat(c.id);
  } catch (e) {
    $("picker-error").textContent = e.message;
  }
}

$("composer").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const body = $("post-body").value.trim();
  if (!body || posting || !current) return;
  posting = true;
  try {
    await api("POST", `/api/chats/${current}/posts`, { data: { body } });
    $("post-body").value = "";
    $("chat-error").textContent = "";
  } catch (e) {
    $("chat-error").textContent = e.message;
  } finally {
    posting = false;
  }
});
$("post-body").addEventListener("keydown", (ev) => {
  if (ev.key === "Enter" && !ev.shiftKey) {
    ev.preventDefault();
    $("composer").requestSubmit();
  }
});
$("may-edit").addEventListener("change", () => act("settings", { may_edit: $("may-edit").checked }));
$("close-chat").addEventListener("click", async () => {
  if (confirm("Close this chat? Its background turns stop; its branch stays.")) {
    await act("close", {});
    loadChats();
  }
});
$("new-chat").addEventListener("click", openPicker);
$("picker-cancel").addEventListener("click", () => show(current ? "chat" : "empty"));
$("picker-create").addEventListener("click", createChat);
$("show-closed").addEventListener("change", loadChats);

(async () => {
  if (!TOKEN) {
    document.body.textContent = "Open this page with the link `agentlink chat` printed.";
    return;
  }
  try {
    const list = await loadChats();
    if (current) openChat(current);
    else if (list.length) openChat(list[0].id);
    else show("empty");
  } catch (e) {
    $("empty").textContent = "Can't reach agentlink: " + e.message;
    show("empty");
  }
})();
