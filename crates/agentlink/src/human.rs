//! The human-facing commands: log, tail, ps, pause/resume, repos.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::client::Client;
use crate::model::{AgentInfo, LaunchInfo, Message, RepoInfo, TaskInfo};
use crate::paths::Home;
use crate::wire::Request;

fn client(home: &Home) -> Result<Client> {
    Client::connect_or_spawn(home)
}

fn print_json(v: &Value) -> Result<ExitCode> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(ExitCode::SUCCESS)
}

fn clock(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| "--:--:--".into())
}

/// One line per message: `HH:MM:SS  from → to  [type] subject — preview`.
pub fn line(m: &Message) -> String {
    let to = m.to.as_deref().unwrap_or("(waiting for a session)");
    let mut text = m.subject.clone().unwrap_or_default();
    let preview: String = m
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(100)
        .collect();
    if !preview.is_empty() && !text.contains(&preview) {
        if !text.is_empty() {
            text.push_str(" — ");
        }
        text.push_str(&preview);
    }
    format!(
        "{}  {} → {}  [{}] {}",
        clock(m.created_at),
        m.from,
        to,
        m.msg_type,
        text
    )
}

pub fn log(home: &Home, thread_id: Option<i64>, limit: u32, json: bool) -> Result<ExitCode> {
    let v = client(home)?.call(&Request::Log { thread_id, limit })?;
    if json {
        return print_json(&v);
    }
    let msgs: Vec<Message> = serde_json::from_value(v)?;
    if msgs.is_empty() {
        println!("No messages yet.");
    }
    for m in &msgs {
        println!("{}", line(m));
    }
    Ok(ExitCode::SUCCESS)
}

pub fn tail(home: &Home, once: bool, json: bool) -> Result<ExitCode> {
    let mut c = client(home)?;
    let mut after = 0i64;
    if !once {
        // Start from the latest message: show only what arrives from now on.
        let recent: Vec<Message> = serde_json::from_value(c.call(&Request::Log {
            thread_id: None,
            limit: 1,
        })?)?;
        after = recent.last().map_or(0, |m| m.id);
        eprintln!("agentlink: watching for messages (Ctrl-C to stop)");
    }
    loop {
        let v = c.call(&Request::Tail {
            after_id: after,
            limit: 200,
        })?;
        let msgs: Vec<Message> = serde_json::from_value(v.clone())?;
        if once {
            return if json {
                print_json(&v)
            } else {
                msgs.iter().for_each(|m| println!("{}", line(m)));
                Ok(ExitCode::SUCCESS)
            };
        }
        for m in &msgs {
            if json {
                println!("{}", serde_json::to_string(m)?);
            } else {
                println!("{}", line(m));
            }
            after = m.id;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn ps(home: &Home, json: bool) -> Result<ExitCode> {
    let v = client(home)?.call(&Request::Ps)?;
    if json {
        return print_json(&v);
    }
    let agents: Vec<AgentInfo> = serde_json::from_value(v["agents"].clone())?;
    let tasks: Vec<TaskInfo> = serde_json::from_value(v["open_tasks"].clone())?;
    if v["paused"] == true {
        println!("PAUSED (agentlink resume to continue)\n");
    }
    println!("Agents online: {}", agents.len());
    for a in &agents {
        println!("  {:<32} {:<8} {}", a.id, a.origin.as_str(), a.repo);
    }
    println!("\nOpen tasks: {}", tasks.len());
    for t in &tasks {
        println!(
            "  T{:<5} {:<12} {} → {}  {}",
            t.id,
            t.status.as_str(),
            t.requester,
            t.assignee.as_deref().unwrap_or(&t.to),
            t.title
        );
    }
    let launches: Vec<LaunchInfo> =
        serde_json::from_value(v["launches"].clone()).unwrap_or_default();
    println!(
        "
Launches: {}",
        launches.len()
    );
    for l in &launches {
        let what = l
            .task_id
            .map_or_else(|| "wake".to_string(), |t| format!("T{t}"));
        println!(
            "  L{:<5} {:<8} {:<6} {:<6} {:<6} {}",
            l.id,
            l.status.as_str(),
            l.kind.as_str(),
            l.mode.as_str(),
            what,
            l.reason.as_deref().unwrap_or("")
        );
    }
    let kept: Vec<LaunchInfo> = serde_json::from_value(v["kept"].clone()).unwrap_or_default();
    if !kept.is_empty() {
        println!(
            "
Kept for follow-ups: {}",
            kept.len()
        );
        for l in &kept {
            println!(
                "  L{:<5} {:<6} {}",
                l.id,
                l.kind.as_str(),
                l.worktree
                    .as_deref()
                    .map_or_else(|| "(session only)".to_string(), |p| p.display().to_string())
            );
            if let Some(sid) = &l.session_id {
                let folder = l.worktree.as_deref().or(l.workdir.as_deref());
                println!(
                    "         open: {}",
                    crate::launch::open_command(l.kind, sid, folder)
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn kill(home: &Home, task: &str) -> Result<ExitCode> {
    let id: i64 = task
        .trim_start_matches(['T', 't'])
        .parse()
        .map_err(|_| anyhow::anyhow!("{task:?} is not a task (use T12 or 12)"))?;
    let v = client(home)?.call(&Request::Kill { task_id: id })?;
    let ids: Vec<i64> = serde_json::from_value(v)?;
    if ids.is_empty() {
        println!("T{id} has no queued or running launch.");
    } else {
        let list: Vec<String> = ids.iter().map(|l| format!("L{l}")).collect();
        println!("Stopping {} for T{id}.", list.join(", "));
    }
    Ok(ExitCode::SUCCESS)
}

pub fn gc(home: &Home) -> Result<ExitCode> {
    let v = client(home)?.call(&Request::Gc)?;
    println!(
        "Removed {} worktree(s); pruned {} thread(s).",
        v["worktrees_removed"], v["threads_pruned"]
    );
    Ok(ExitCode::SUCCESS)
}

pub fn set_paused(home: &Home, paused: bool) -> Result<ExitCode> {
    client(home)?.call(&Request::SetPaused { paused })?;
    println!(
        "{}",
        if paused {
            "agentlink paused: hooks deliver nothing and no launch starts until `agentlink resume`."
        } else {
            "agentlink resumed."
        }
    );
    Ok(ExitCode::SUCCESS)
}

pub fn repos_list(home: &Home, json: bool) -> Result<ExitCode> {
    let v = client(home)?.call(&Request::ReposList)?;
    if json {
        return print_json(&v);
    }
    let repos: Vec<RepoInfo> = serde_json::from_value(v)?;
    for r in &repos {
        println!("{:<24} {}", r.name, r.path.display());
    }
    Ok(ExitCode::SUCCESS)
}

pub fn repos_add(home: &Home, path: &std::path::Path, json: bool) -> Result<ExitCode> {
    // Resolve here: the broker's working directory is not the caller's.
    let path = std::path::absolute(path)?;
    let v = client(home)?.call(&Request::ReposAdd { path })?;
    if json {
        return print_json(&v);
    }
    let r: RepoInfo = serde_json::from_value(v)?;
    println!("Known repo {} → {}", r.name, r.path.display());
    Ok(ExitCode::SUCCESS)
}

/// `agentlink repos set <name> network=on|off`.
pub fn repos_set(home: &Home, name: &str, setting: &str, json: bool) -> Result<ExitCode> {
    let network = match setting {
        "network=on" => true,
        "network=off" => false,
        other => anyhow::bail!("unknown setting {other:?}: use network=on or network=off"),
    };
    let v = client(home)?.call(&Request::ReposSet {
        name: name.to_string(),
        network,
    })?;
    if json {
        return print_json(&v);
    }
    let r: RepoInfo = serde_json::from_value(v)?;
    println!(
        "{}: network {} for headless agents",
        r.name,
        if r.network { "on" } else { "off" }
    );
    Ok(ExitCode::SUCCESS)
}

/// `agentlink config`: where the config is, what's in effect, and whether it's valid.
pub fn config(home: &Home) -> Result<ExitCode> {
    let path = crate::config::config_path(home);
    println!("# {}", path.display());
    match crate::config::Config::load(home) {
        Ok(c) => {
            if !path.exists() {
                println!("# (no file: these are the defaults; `agentlink install` writes them)");
            }
            print!("{}", toml::to_string_pretty(&c)?);
            println!("# valid");
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            println!("# INVALID: {e:#}");
            Ok(ExitCode::FAILURE)
        }
    }
}

pub fn repos_rm(home: &Home, name: &str) -> Result<ExitCode> {
    client(home)?.call(&Request::ReposRm {
        name: name.to_string(),
    })?;
    println!("Forgot repo {name}.");
    Ok(ExitCode::SUCCESS)
}

/// A broker connection that speaks for the user (group chats). Refused when
/// run from inside an agent's session.
pub fn user_client(home: &Home) -> Result<Client> {
    let mut c = client(home)?;
    c.call(&Request::ChatOpen {
        ancestor_pids: crate::procs::ancestors(std::process::id(), 16),
    })?;
    Ok(c)
}

fn chat_line(c: &Value) -> String {
    let labels: Vec<String> = c["members"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .map(|m| format!("@{}", m["label"].as_str().unwrap_or_default()))
                .collect()
        })
        .unwrap_or_default();
    format!(
        "C{}  {}  {}  {}  {}",
        c["id"],
        c["title"].as_str().unwrap_or_default(),
        labels.join(", "),
        if c["closed"] == true {
            "closed"
        } else {
            "open"
        },
        c["branch"].as_str().unwrap_or("-"),
    )
}

pub fn chats(home: &Home, all: bool, json: bool) -> Result<ExitCode> {
    let v = user_client(home)?.call(&Request::ChatList {
        include_closed: all,
    })?;
    if json {
        return print_json(&v);
    }
    let list = v.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("No group chats.");
    }
    for c in &list {
        println!("{}", chat_line(c));
    }
    Ok(ExitCode::SUCCESS)
}

fn chat_id(chat: &str) -> Result<i64> {
    chat.trim_start_matches(['C', 'c'])
        .parse()
        .map_err(|_| anyhow::anyhow!("{chat:?} is not a chat (use C3 or 3)"))
}

/// `agentlink chat`: serve the page until Ctrl-C or 30 minutes with no tab.
pub fn chat_page(
    home: &Home,
    chat: Option<&str>,
    no_open: bool,
    port: Option<u16>,
) -> Result<ExitCode> {
    let chat = chat.map(chat_id).transpose()?;
    // Fail now, with the broker's reason, if this can't speak for the user.
    let mut c = user_client(home)?;
    if let Some(id) = chat {
        c.call(&Request::ChatView {
            chat_id: id,
            after_id: i64::MAX,
            wait_ms: 0,
        })?;
    }
    drop(c);
    let (server, handle) = crate::chat_server::start_on(
        home.clone(),
        port.unwrap_or(0),
        Duration::from_secs(30 * 60),
    )?;
    let url = server.url(chat);
    println!("agentlink chat: {url}");
    println!("(Ctrl-C to stop; it also stops after 30 minutes with no page open.)");
    if !no_open && let Err(e) = crate::chat_server::open_browser(&url) {
        eprintln!("{e:#}; open the link above yourself.");
    }
    let _ = handle.join();
    Ok(ExitCode::SUCCESS)
}

pub fn chat_close(home: &Home, chat: &str) -> Result<ExitCode> {
    let id = chat_id(chat)?;
    user_client(home)?.call(&Request::ChatClose { chat_id: id })?;
    println!("Closed C{id}. Its branch stays; its worktree is removed after keep_days.");
    Ok(ExitCode::SUCCESS)
}
