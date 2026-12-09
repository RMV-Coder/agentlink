//! `agentlink chat`: a small local web page for group chats (spec §5.6).
//!
//! The server binds `127.0.0.1` on a random port and talks to the broker as
//! the user (`ChatOpen`). Every `/api/` request carries a 128-bit token, and
//! every request's `Host` must be this server's own address.

pub mod render;

use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request as HttpRequest, Response, Server};

use crate::client::error_code;
use crate::paths::Home;
use crate::wire::{ErrorCode, MemberSpec, Request};

const PAGE_HTML: &str = include_str!("page.html");
const PAGE_JS: &str = include_str!("page.js");
const PAGE_CSS: &str = include_str!("page.css");
const BODY_MAX: usize = 64 * 1024;
const MAX_ACTIVE: usize = 16;
const LONG_POLL_MS: u64 = 25_000;
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'none'; connect-src 'self'; frame-ancestors 'none'";

/// A running page server.
#[derive(Debug, Clone)]
pub struct ChatServer {
    pub port: u16,
    pub token: String,
}

impl ChatServer {
    /// The page's address; the token rides in the fragment, which browsers
    /// never send to a server.
    pub fn url(&self, chat: Option<i64>) -> String {
        let chat = chat.map(|c| format!("&chat={c}")).unwrap_or_default();
        format!("http://127.0.0.1:{}/#{}{chat}", self.port, self.token)
    }
}

struct Ctx {
    home: Home,
    token: String,
    host: String,
    active: AtomicUsize,
    last: Mutex<Instant>,
}

fn new_token() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness for the page token: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Start on a random port; the server stops after `idle_exit` with no request
/// in flight (a page keeps a long-poll open while it is shown).
pub fn start(home: Home, idle_exit: Duration) -> Result<(ChatServer, JoinHandle<()>)> {
    start_on(home, 0, idle_exit)
}

pub fn start_on(
    home: Home,
    port: u16,
    idle_exit: Duration,
) -> Result<(ChatServer, JoinHandle<()>)> {
    let server = Server::http(("127.0.0.1", port))
        .map_err(|e| anyhow!("could not listen on 127.0.0.1:{port}: {e}"))?;
    let port = server
        .server_addr()
        .to_ip()
        .context("the page server has no IP address")?
        .port();
    let token = new_token()?;
    let ctx = Arc::new(Ctx {
        home,
        token: token.clone(),
        host: format!("127.0.0.1:{port}"),
        active: AtomicUsize::new(0),
        last: Mutex::new(Instant::now()),
    });
    let handle = std::thread::spawn(move || {
        let poll = Duration::from_millis(100).min(idle_exit.max(Duration::from_millis(10)));
        loop {
            match server.recv_timeout(poll) {
                Ok(Some(req)) => {
                    if ctx.active.fetch_add(1, Ordering::SeqCst) >= MAX_ACTIVE {
                        ctx.active.fetch_sub(1, Ordering::SeqCst);
                        let _ = req.respond(reply(503, json!({ "error": "too many requests" })));
                        continue;
                    }
                    let c = Arc::clone(&ctx);
                    std::thread::spawn(move || {
                        handle(&c, req);
                        *c.last
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
                        c.active.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Ok(None) => {
                    let last = *ctx
                        .last
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if ctx.active.load(Ordering::SeqCst) == 0 && last.elapsed() >= idle_exit {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });
    Ok((ChatServer { port, token }, handle))
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("a valid header")
}

fn with_headers<R: Read>(r: Response<R>, content_type: &str) -> Response<R> {
    r.with_header(header("Content-Type", content_type))
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("Content-Security-Policy", CSP))
        .with_header(header("Referrer-Policy", "no-referrer"))
}

fn reply(status: u16, v: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    with_headers(
        Response::from_string(v.to_string()).with_status_code(status),
        "application/json",
    )
}

fn text(status: u16, body: &str, content_type: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    with_headers(
        Response::from_string(body.to_string()).with_status_code(status),
        content_type,
    )
}

fn header_value<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn handle(ctx: &Ctx, mut req: HttpRequest) {
    let resp = route(ctx, &mut req);
    let _ = req.respond(resp);
}

fn route(ctx: &Ctx, req: &mut HttpRequest) -> Response<std::io::Cursor<Vec<u8>>> {
    // 1. Only this server's own address: blocks DNS rebinding.
    if header_value(req, "Host") != Some(ctx.host.as_str()) {
        return reply(403, json!({ "error": "wrong Host" }));
    }
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    if !path.starts_with("/api/") {
        return match (req.method(), path) {
            (Method::Get, "/") => text(200, PAGE_HTML, "text/html; charset=utf-8"),
            (Method::Get, "/page.js") => text(200, PAGE_JS, "text/javascript; charset=utf-8"),
            (Method::Get, "/page.css") => text(200, PAGE_CSS, "text/css; charset=utf-8"),
            (Method::Get, _) => reply(404, json!({ "error": "not found" })),
            _ => reply(405, json!({ "error": "method not allowed" })),
        };
    }
    // 2. The token.
    let token_ok = header_value(req, "X-Agentlink-Token")
        .is_some_and(|t| same(t.as_bytes(), ctx.token.as_bytes()));
    if !token_ok {
        return reply(401, json!({ "error": "missing or wrong token" }));
    }
    let method = req.method().clone();
    let body = match method {
        Method::Get => Value::Null,
        Method::Post => {
            // 3. JSON only, 4. at most 64 KiB.
            let json_type = header_value(req, "Content-Type").is_some_and(|t| {
                t.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
            });
            if !json_type {
                return reply(415, json!({ "error": "send JSON" }));
            }
            if req.body_length().is_some_and(|n| n > BODY_MAX) {
                return reply(413, json!({ "error": "body too large" }));
            }
            let mut raw = Vec::new();
            if req
                .as_reader()
                .take(BODY_MAX as u64 + 1)
                .read_to_end(&mut raw)
                .is_err()
            {
                return reply(400, json!({ "error": "could not read the body" }));
            }
            if raw.len() > BODY_MAX {
                return reply(413, json!({ "error": "body too large" }));
            }
            if raw.is_empty() {
                Value::Null
            } else {
                match serde_json::from_slice(&raw) {
                    Ok(v) => v,
                    Err(e) => return reply(400, json!({ "error": format!("bad JSON: {e}") })),
                }
            }
        }
        _ => return reply(405, json!({ "error": "method not allowed" })),
    };
    let segs: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
    let broker_req = match to_request(&method, &segs, query, &body) {
        Ok(r) => r,
        Err((status, msg)) => return reply(status, json!({ "error": msg })),
    };
    let result = crate::human::user_client(&ctx.home).and_then(|mut c| c.call(&broker_req));
    match result {
        Ok(mut v) => {
            if matches!(broker_req, Request::ChatView { .. })
                && let Some(posts) = v["posts"].as_array_mut()
            {
                for p in posts {
                    let html = render::post_html(p["body"].as_str().unwrap_or_default());
                    p["html"] = Value::String(html);
                }
            }
            reply(200, v)
        }
        Err(e) => {
            let status = match error_code(&e) {
                Some(ErrorCode::Forbidden) => 403,
                Some(ErrorCode::NotFound | ErrorCode::UnknownTarget | ErrorCode::UnknownRepo) => {
                    404
                }
                Some(ErrorCode::Invalid | ErrorCode::BodyTooLarge | ErrorCode::NotRegistered) => {
                    400
                }
                Some(ErrorCode::Internal) => 500,
                None => 502,
            };
            reply(status, json!({ "error": format!("{e:#}") }))
        }
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

fn field<T: serde::de::DeserializeOwned>(body: &Value, key: &str) -> Result<T, (u16, String)> {
    serde_json::from_value(body[key].clone()).map_err(|e| (400, format!("{key}: {e}")))
}

/// The broker request for an API call.
fn to_request(
    method: &Method,
    segs: &[&str],
    query: &str,
    body: &Value,
) -> Result<Request, (u16, String)> {
    let id = |s: &str| {
        s.parse::<i64>()
            .map_err(|_| (404, format!("no chat {s:?}")))
    };
    Ok(match (method, segs) {
        (Method::Get, ["chats"]) => Request::ChatList {
            include_closed: query_param(query, "all") == Some("1"),
        },
        (Method::Get, ["sessions"]) => Request::ChatSessions,
        (Method::Post, ["chats"]) => Request::ChatCreate {
            title: field(body, "title")?,
            members: field::<Vec<MemberSpec>>(body, "members")?,
        },
        (Method::Get, ["chats", c]) => Request::ChatView {
            chat_id: id(c)?,
            after_id: query_param(query, "after")
                .and_then(|a| a.parse().ok())
                .unwrap_or(0),
            wait_ms: if query_param(query, "wait") == Some("1") {
                LONG_POLL_MS
            } else {
                0
            },
        },
        (Method::Post, ["chats", c, "posts"]) => Request::ChatPost {
            chat_id: id(c)?,
            body: field(body, "body")?,
        },
        (Method::Post, ["chats", c, "settings"]) => Request::ChatSetEdit {
            chat_id: id(c)?,
            may_edit: field(body, "may_edit")?,
        },
        (Method::Post, ["chats", c, "release"]) => Request::ChatRelease {
            chat_id: id(c)?,
            label: field(body, "label")?,
        },
        (Method::Post, ["chats", c, "replace"]) => Request::ChatReplace {
            chat_id: id(c)?,
            label: field(body, "label")?,
            session_id: field(body, "session_id")?,
        },
        (Method::Post, ["chats", c, "close"]) => Request::ChatClose { chat_id: id(c)? },
        _ => return Err((404, "no such API".into())),
    })
}

/// Open `url` in the default browser.
pub fn open_browser(url: &str) -> Result<()> {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.spawn().context("could not open a browser")?;
    Ok(())
}
