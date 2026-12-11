//! Claude Code and Codex sessions on disk (M3 §5.2): which ones exist, where
//! they worked, and a title to show for them. Only the start of each file is
//! read.
//!
//! - Claude: `<claude>/projects/<project>/<uuid>.jsonl`. Lines carry `cwd`;
//!   a `custom-title` line names the session; else the first user prompt.
//! - Codex: `<codex>/sessions/YYYY/MM/DD/rollout-…-<uuid>.jsonl`. Line 1 is
//!   `session_meta` (`id`, `cwd`, `originator`, `parent_thread_id` for a
//!   sub-agent thread, which is skipped); the title is the thread's name in
//!   `<codex>/session_index.jsonl` (the name the Codex app shows; a rename
//!   appends a line, so the last one wins), else the first `event_msg` of
//!   type `user_message`.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::Value;

use crate::model::AgentKind;

/// How much of each file is read: hook output can come before the first prompt.
const HEAD_BYTES: u64 = 256 * 1024;
const TITLE_CHARS: usize = 80;

#[derive(Debug, Clone)]
pub struct SessionRoots {
    pub claude: PathBuf,
    pub codex: PathBuf,
}

impl SessionRoots {
    /// `$CLAUDE_CONFIG_DIR` or `~/.claude`; `$CODEX_HOME` or `~/.codex`.
    pub fn from_env() -> SessionRoots {
        let home = directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_default();
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        SessionRoots {
            claude: var("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            codex: var("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionMeta {
    pub kind: AgentKind,
    pub session_id: String,
    pub cwd: PathBuf,
    pub title: String,
    pub last_active_ms: i64,
    /// `claude`, or Codex's originator (`Codex Desktop`, `codex_exec`, …).
    pub origin: String,
}

fn is_session_id(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn title_of(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(TITLE_CHARS).collect()
}

/// The parsed JSON lines at the start of a file (a cut-off last line is dropped).
fn head_lines(p: &Path) -> Vec<Value> {
    let Ok(f) = std::fs::File::open(p) else {
        return Vec::new();
    };
    BufReader::new(f.take(HEAD_BYTES))
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect()
}

fn claude_meta(p: &Path, id: &str) -> Option<SessionMeta> {
    let mut cwd = None;
    let mut custom = None;
    let mut first_prompt = None;
    for v in head_lines(p) {
        if cwd.is_none()
            && let Some(c) = v["cwd"].as_str()
        {
            cwd = Some(PathBuf::from(c));
        }
        match v["type"].as_str() {
            Some("custom-title") => {
                if let Some(t) = v["customTitle"].as_str() {
                    custom = Some(t.to_string());
                }
            }
            Some("user") if first_prompt.is_none() => {
                if let Some(t) = v["message"]["content"].as_str() {
                    first_prompt = Some(t.to_string());
                }
            }
            _ => {}
        }
    }
    Some(SessionMeta {
        kind: AgentKind::Claude,
        session_id: id.to_string(),
        cwd: cwd?,
        title: title_of(&custom.or(first_prompt).unwrap_or_default()),
        last_active_ms: mtime_ms(p),
        origin: "claude".into(),
    })
}

/// Codex thread names by session ID, from `<codex>/session_index.jsonl`.
fn codex_thread_names(roots: &SessionRoots) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let Ok(f) = std::fs::File::open(roots.codex.join("session_index.jsonl")) else {
        return names;
    };
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let (Some(id), Some(name)) = (v["id"].as_str(), v["thread_name"].as_str())
            && !name.trim().is_empty()
        {
            names.insert(id.to_string(), name.to_string());
        }
    }
    names
}

fn codex_meta(p: &Path, names: &HashMap<String, String>) -> Option<SessionMeta> {
    let lines = head_lines(p);
    let meta = lines.first()?;
    if meta["type"].as_str() != Some("session_meta") {
        return None;
    }
    let pl = &meta["payload"];
    if pl["parent_thread_id"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    let id = pl["id"].as_str().filter(|s| is_session_id(s))?;
    let title = lines
        .iter()
        .find(|v| {
            v["type"].as_str() == Some("event_msg")
                && v["payload"]["type"].as_str() == Some("user_message")
        })
        .and_then(|v| v["payload"]["message"].as_str())
        .unwrap_or_default();
    Some(SessionMeta {
        kind: AgentKind::Codex,
        session_id: id.to_string(),
        cwd: PathBuf::from(pl["cwd"].as_str()?),
        title: title_of(names.get(id).map_or(title, String::as_str)),
        last_active_ms: mtime_ms(p),
        origin: pl["originator"].as_str().unwrap_or("codex").to_string(),
    })
}

/// Claude session files: `(path, id)`.
fn claude_files(roots: &SessionRoots) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(projects) = std::fs::read_dir(roots.claude.join("projects")) else {
        return out;
    };
    for dir in projects.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && is_session_id(stem)
            {
                let id = stem.to_string();
                out.push((p, id));
            }
        }
    }
    out
}

fn walk_jsonl(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 4 {
                walk_jsonl(&p, out, depth + 1);
            }
        } else if p.extension().is_some_and(|e| e == "jsonl") {
            out.push(p);
        }
    }
}

fn codex_files(roots: &SessionRoots) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_jsonl(&roots.codex.join("sessions"), &mut out, 0);
    out
}

/// The most recently active sessions of both tools, newest first, leaving out `skip`.
pub fn recent(roots: &SessionRoots, limit: usize, skip: &HashSet<String>) -> Vec<SessionMeta> {
    let mut files: Vec<(i64, AgentKind, PathBuf, Option<String>)> = claude_files(roots)
        .into_iter()
        .filter(|(_, id)| !skip.contains(id))
        .map(|(p, id)| (mtime_ms(&p), AgentKind::Claude, p, Some(id)))
        .chain(
            codex_files(roots)
                .into_iter()
                .map(|p| (mtime_ms(&p), AgentKind::Codex, p, None)),
        )
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let names = codex_thread_names(roots);
    let mut out = Vec::new();
    for (_, kind, p, id) in files {
        if out.len() >= limit {
            break;
        }
        let meta = match (kind, id) {
            (AgentKind::Claude, Some(id)) => claude_meta(&p, &id),
            _ => codex_meta(&p, &names),
        };
        if let Some(m) = meta
            && !skip.contains(&m.session_id)
        {
            out.push(m);
        }
    }
    out
}

/// One session by its ID, if its file exists and can be read.
pub fn find(roots: &SessionRoots, kind: AgentKind, session_id: &str) -> Option<SessionMeta> {
    if !is_session_id(session_id) {
        return None;
    }
    match kind {
        AgentKind::Claude => {
            let name = format!("{session_id}.jsonl");
            std::fs::read_dir(roots.claude.join("projects"))
                .ok()?
                .flatten()
                .map(|d| d.path().join(&name))
                .find(|p| p.is_file())
                .and_then(|p| claude_meta(&p, session_id))
        }
        AgentKind::Codex => {
            let suffix = format!("-{session_id}.jsonl");
            let names = codex_thread_names(roots);
            codex_files(roots)
                .into_iter()
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(&suffix))
                })
                .find_map(|p| codex_meta(&p, &names))
        }
        AgentKind::Other => None,
    }
}
