//! The `agentlink chat` page server, against a test broker.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use agentlink::chat_server::{ChatServer, render::post_html, start};
use common::*;
use serde_json::{Value, json};

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One HTTP/1.1 request on its own connection; `host` overrides the Host header.
fn http(
    s: &ChatServer,
    method: &str,
    path: &str,
    host: Option<&str>,
    headers: &[(&str, &str)],
    body: &str,
) -> Resp {
    let mut c = TcpStream::connect(("127.0.0.1", s.port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    let host = host.map_or_else(|| format!("127.0.0.1:{}", s.port), String::from);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    c.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).unwrap();
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Resp {
        status,
        headers,
        body: body.to_string(),
    }
}

fn api(s: &ChatServer, method: &str, path: &str, body: Option<Value>) -> Resp {
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    http(
        s,
        method,
        path,
        None,
        &[
            ("X-Agentlink-Token", &s.token),
            ("Content-Type", "application/json"),
        ],
        &b,
    )
}

fn server(e: &Env) -> ChatServer {
    start(e.home.clone(), Duration::from_secs(60)).unwrap().0
}

/// A chat made over the API from the fixture sessions; returns its id.
fn api_chat(e: &Env, roots: &agentlink::sessions::SessionRoots, s: &ChatServer) -> i64 {
    write_session(
        roots,
        agentlink::model::AgentKind::Claude,
        CLAUDE_SID,
        &e.repo,
    );
    write_session(
        roots,
        agentlink::model::AgentKind::Codex,
        CODEX_SID,
        &e.repo,
    );
    let r = api(
        s,
        "POST",
        "/api/chats",
        Some(json!({ "title": "plan", "members": [
            { "kind": "claude", "session_id": CLAUDE_SID },
            { "kind": "codex", "session_id": CODEX_SID }
        ] })),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["id"].as_i64().unwrap()
}

#[test]
fn render_escapes_html_and_links() {
    assert_eq!(
        post_html("<script>x</script>"),
        "&lt;script&gt;x&lt;/script&gt;"
    );
    assert!(!post_html("[a](javascript:alert(1))").contains("<a"));
    assert_eq!(
        post_html("`</code><b>`"),
        "<code>&lt;/code&gt;&lt;b&gt;</code>"
    );
    assert_eq!(
        post_html("```\n<i>\n```"),
        "<pre><code>&lt;i&gt;\n</code></pre>"
    );
    assert_eq!(
        post_html("a **b** *c*\nd"),
        "a <strong>b</strong> <em>c</em><br>d"
    );
    assert_eq!(post_html("\"q\" 'r' &"), "&quot;q&quot; &#39;r&#39; &amp;");
    assert_eq!(
        post_html("```rust\nfn x() {}\n```\nafter"),
        "<pre><code>fn x() {}\n</code></pre>after"
    );
    assert_eq!(post_html("2 * 3 = 6"), "2 * 3 = 6");
}

#[test]
fn serves_page_without_token() {
    let (e, _r, _d) = chat_env();
    let s = server(&e);
    let r = http(&s, "GET", "/", None, &[], "");
    assert_eq!(r.status, 200);
    assert!(
        r.body.contains("<script src=\"/page.js\"></script>"),
        "{}",
        r.body
    );
    assert!(!r.body.contains(&s.token));
    assert_eq!(http(&s, "GET", "/page.js", None, &[], "").status, 200);
    assert_eq!(http(&s, "GET", "/page.css", None, &[], "").status, 200);
}

#[test]
fn rejects_missing_token() {
    let (e, _r, _d) = chat_env();
    let s = server(&e);
    assert_eq!(http(&s, "GET", "/api/chats", None, &[], "").status, 401);
    // One character off (never the token itself, whatever it ends with).
    let last = if s.token.ends_with('0') { '1' } else { '0' };
    let wrong = format!("{}{last}", &s.token[..s.token.len() - 1]);
    assert_ne!(wrong, s.token);
    let r = http(
        &s,
        "GET",
        "/api/chats",
        None,
        &[("X-Agentlink-Token", &wrong)],
        "",
    );
    assert_eq!(r.status, 401);
    assert_eq!(api(&s, "GET", "/api/chats", None).status, 200);
}

#[test]
fn rejects_foreign_host() {
    let (e, _r, _d) = chat_env();
    let s = server(&e);
    let host = format!("evil.example:{}", s.port);
    let r = http(
        &s,
        "GET",
        "/api/chats",
        Some(&host),
        &[("X-Agentlink-Token", &s.token)],
        "",
    );
    assert_eq!(r.status, 403);
    assert_eq!(http(&s, "GET", "/", Some(&host), &[], "").status, 403);
    let local = format!("localhost:{}", s.port);
    assert_eq!(http(&s, "GET", "/", Some(&local), &[], "").status, 403);
}

#[test]
fn rejects_non_json_post() {
    let (e, _r, _d) = chat_env();
    let s = server(&e);
    let r = http(
        &s,
        "POST",
        "/api/chats/1/posts",
        None,
        &[
            ("X-Agentlink-Token", &s.token),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        "body=hi",
    );
    assert_eq!(r.status, 415);
    let big = json!({ "body": "x".repeat(70 * 1024) });
    assert_eq!(api(&s, "POST", "/api/chats/1/posts", Some(big)).status, 413);
}

#[test]
fn no_cors_headers() {
    let (e, _r, _d) = chat_env();
    let s = server(&e);
    for r in [
        http(
            &s,
            "GET",
            "/",
            None,
            &[("Origin", "http://evil.example")],
            "",
        ),
        api(&s, "GET", "/api/chats", None),
        http(
            &s,
            "OPTIONS",
            "/api/chats",
            None,
            &[("Origin", "http://evil.example")],
            "",
        ),
    ] {
        assert!(
            !r.headers
                .iter()
                .any(|(k, _)| k.to_ascii_lowercase().starts_with("access-control-")),
            "{:?}",
            r.headers
        );
        assert_eq!(r.header("Cache-Control"), Some("no-store"));
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
        assert!(
            r.header("Content-Security-Policy")
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
    }
}

#[test]
fn post_appears_in_view() {
    let (e, roots, _d) = chat_env();
    let s = server(&e);
    let id = api_chat(&e, &roots, &s);
    let r = api(
        &s,
        "POST",
        &format!("/api/chats/{id}/posts"),
        Some(json!({ "body": "hello **all**" })),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let v = api(&s, "GET", &format!("/api/chats/{id}"), None).json();
    let posts = v["posts"].as_array().unwrap();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["from"], "you");
    assert_eq!(posts[0]["html"], "hello <strong>all</strong>");
    assert_eq!(v["chat"]["members"].as_array().unwrap().len(), 2);
    let sessions = api(&s, "GET", "/api/sessions", None).json();
    assert_eq!(sessions.as_array().unwrap().len(), 2, "{sessions}");
}

#[test]
fn long_poll_returns_on_new_post() {
    let (e, roots, _d) = chat_env();
    let s = server(&e);
    let id = api_chat(&e, &roots, &s);
    let first = api(
        &s,
        "POST",
        &format!("/api/chats/{id}/posts"),
        Some(json!({ "body": "one" })),
    )
    .json();
    let after = first["post"]["id"].as_i64().unwrap();
    let s2 = ChatServer {
        port: s.port,
        token: s.token.clone(),
    };
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        api(
            &s2,
            "POST",
            &format!("/api/chats/{id}/posts"),
            Some(json!({ "body": "two" })),
        );
    });
    let started = Instant::now();
    let v = api(
        &s,
        "GET",
        &format!("/api/chats/{id}?after={after}&wait=1"),
        None,
    )
    .json();
    t.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "it waited for the post"
    );
    assert_eq!(v["posts"][0]["body"], "two");
}

#[test]
fn idle_exit_stops_server() {
    let (e, _r, _d) = chat_env();
    let (_s, handle) = start(e.home.clone(), Duration::from_millis(300)).unwrap();
    let started = Instant::now();
    while !handle.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(5), "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}
