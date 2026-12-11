use agentlink::model::AgentKind;
use agentlink::sessions::{self, SessionRoots};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::time::{Duration, SystemTime};

const C1: &str = "7e3c1a52-0b4d-4c1e-9a77-2f1d5e8a9c01";
const C2: &str = "11111111-2222-4333-8444-555555555555";
const X1: &str = "01a25aa7-aff6-7493-8e37-66dd496e2afa";

fn write(path: &Path, lines: &[String], age_secs: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
    let f = File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
        .unwrap();
}

fn claude_lines(id: &str, cwd: &str, prompt: &str, title: Option<&str>) -> Vec<String> {
    let mut v = vec![
        serde_json::json!({"type":"queue-operation","sessionId":id,"content":prompt}).to_string(),
        serde_json::json!({"type":"attachment","cwd":cwd,"sessionId":id,
            "attachment":{"stdout":"x".repeat(100_000)}})
        .to_string(),
        serde_json::json!({"type":"user","cwd":cwd,"sessionId":id,
            "message":{"role":"user","content":[{"type":"text","text":"ignored list form"}]}})
        .to_string(),
        serde_json::json!({"type":"user","cwd":cwd,"sessionId":id,
            "message":{"role":"user","content":prompt}})
        .to_string(),
    ];
    if let Some(t) = title {
        v.push(
            serde_json::json!({"type":"custom-title","customTitle":t,"sessionId":id}).to_string(),
        );
    }
    v
}

fn codex_lines(
    id: &str,
    cwd: &str,
    origin: &str,
    prompt: &str,
    parent: Option<&str>,
) -> Vec<String> {
    vec![
        serde_json::json!({"type":"session_meta","payload":{"id":id,"session_id":id,
            "cwd":cwd,"originator":origin,"parent_thread_id":parent}})
        .to_string(),
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":"<injected context>"}]}})
        .to_string(),
        serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":prompt}})
            .to_string(),
    ]
}

fn tree() -> (tempfile::TempDir, SessionRoots) {
    let t = tempfile::tempdir().unwrap();
    let roots = SessionRoots {
        claude: t.path().join("claude"),
        codex: t.path().join("codex"),
    };
    write(
        &roots
            .claude
            .join("projects/C--web")
            .join(format!("{C1}.jsonl")),
        &claude_lines(C1, "C:\\web", "Refactor the session module please", None),
        300,
    );
    write(
        &roots
            .claude
            .join("projects/C--api")
            .join(format!("{C2}.jsonl")),
        &claude_lines(C2, "C:\\api", "first", Some("Named by user")),
        100,
    );
    write(
        &roots
            .codex
            .join("sessions/2026/12/09")
            .join(format!("rollout-2026-12-09T19-54-28-{X1}.jsonl")),
        &codex_lines(X1, "C:\\web", "Codex Desktop", "Review the auth flow", None),
        200,
    );
    (t, roots)
}

#[test]
fn lists_both_kinds_newest_first() {
    let (_t, roots) = tree();
    let r = sessions::recent(&roots, 10, &HashSet::new());
    let ids: Vec<&str> = r.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, [C2, X1, C1]);
    assert_eq!(r[1].kind, AgentKind::Codex);
    assert_eq!(r[1].origin, "Codex Desktop");
    assert_eq!(r[2].cwd, Path::new("C:\\web"));
    assert!(r[0].last_active_ms > r[1].last_active_ms);
    assert_eq!(sessions::recent(&roots, 2, &HashSet::new()).len(), 2);
}

#[test]
fn claude_title_is_custom_title_else_first_user_text_trimmed_to_80() {
    let (_t, roots) = tree();
    let r = sessions::recent(&roots, 10, &HashSet::new());
    assert_eq!(r[0].title, "Named by user");
    assert_eq!(r[2].title, "Refactor the session module please");
    let long = "word ".repeat(40);
    let id = "22222222-2222-4333-8444-555555555555";
    write(
        &roots
            .claude
            .join("projects/C--x")
            .join(format!("{id}.jsonl")),
        &claude_lines(id, "C:\\x", &long, None),
        0,
    );
    let s = sessions::find(&roots, AgentKind::Claude, id).unwrap();
    assert_eq!(s.title.chars().count(), 80);
}

#[test]
fn codex_reads_meta_line_and_first_user_message() {
    let (_t, roots) = tree();
    let s = sessions::find(&roots, AgentKind::Codex, X1).unwrap();
    assert_eq!(s.title, "Review the auth flow");
    assert_eq!(s.cwd, Path::new("C:\\web"));
}

#[test]
fn codex_title_is_the_thread_name_from_the_session_index() {
    let (_t, roots) = tree();
    let index = [
        serde_json::json!({"id":X1,"thread_name":"Old name","updated_at":"2026-12-10T03:00:00Z"}),
        serde_json::json!({"id":"other","thread_name":"Not this one"}),
        serde_json::json!({"id":X1,"thread_name":"Find hooks workflow","updated_at":"2026-12-10T03:29:59Z"}),
    ]
    .map(|v| v.to_string());
    std::fs::write(
        roots.codex.join("session_index.jsonl"),
        index.join("\n") + "\n",
    )
    .unwrap();
    let s = sessions::find(&roots, AgentKind::Codex, X1).unwrap();
    assert_eq!(s.title, "Find hooks workflow");
    let r = sessions::recent(&roots, 10, &HashSet::new());
    let x = r.iter().find(|s| s.session_id == X1).unwrap();
    assert_eq!(x.title, "Find hooks workflow");
}

#[test]
fn find_by_id_for_each_kind() {
    let (_t, roots) = tree();
    assert_eq!(
        sessions::find(&roots, AgentKind::Claude, C1)
            .unwrap()
            .session_id,
        C1
    );
    assert!(sessions::find(&roots, AgentKind::Codex, C1).is_none());
    assert!(sessions::find(&roots, AgentKind::Claude, "../../etc").is_none());
}

#[test]
fn skips_subagent_unparsable_and_child_thread_files() {
    let (_t, roots) = tree();
    write(
        &roots.claude.join("projects/C--web/agent-1234.jsonl"),
        &claude_lines("agent-1234", "C:\\web", "sub", None),
        0,
    );
    write(
        &roots
            .claude
            .join("projects/C--web")
            .join("33333333-2222-4333-8444-555555555555.jsonl"),
        &["not json".to_string()],
        0,
    );
    let child = "01a25aa0-4ed5-7bd2-8721-20a2ec400e22";
    write(
        &roots
            .codex
            .join("sessions/2026/12/09")
            .join(format!("rollout-x-{child}.jsonl")),
        &codex_lines(child, "C:\\web", "Codex Desktop", "sub", Some(X1)),
        0,
    );
    let r = sessions::recent(&roots, 10, &HashSet::new());
    assert_eq!(r.len(), 3);
}

#[test]
fn skip_set_hides_launched_sessions() {
    let (_t, roots) = tree();
    let skip: HashSet<String> = [X1.to_string()].into();
    let r = sessions::recent(&roots, 10, &skip);
    assert!(r.iter().all(|s| s.session_id != X1));
    assert_eq!(r.len(), 2);
}
