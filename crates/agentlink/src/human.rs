//! The human-facing commands: log, tail, ps, pause/resume, repos.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::client::Client;
use crate::model::{AgentInfo, Message, RepoInfo, TaskInfo};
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
    Ok(ExitCode::SUCCESS)
}

pub fn set_paused(home: &Home, paused: bool) -> Result<ExitCode> {
    client(home)?.call(&Request::SetPaused { paused })?;
    println!(
        "{}",
        if paused {
            "agentlink paused: hooks deliver nothing until `agentlink resume`."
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
