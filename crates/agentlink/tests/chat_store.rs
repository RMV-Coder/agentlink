use agentlink::model::*;
use agentlink::store::Store;
use std::path::{Path, PathBuf};

fn setup() -> (tempfile::TempDir, Store, RepoInfo) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("app");
    std::fs::create_dir_all(&p).unwrap();
    let s = Store::open_in_memory().unwrap();
    let repo = s.ensure_repo(&p).unwrap();
    (t, s, repo)
}

fn wd(t: &Path, name: &str) -> PathBuf {
    t.join(name)
}

#[test]
fn labels_are_kind_then_folder_when_kinds_repeat() {
    let (t, s, repo) = setup();
    let c = s.create_chat("talk", repo.id).unwrap();
    let a = s
        .add_member(c.id, AgentKind::Claude, "s1", repo.id, &wd(t.path(), "web"))
        .unwrap();
    let b = s
        .add_member(c.id, AgentKind::Codex, "s2", repo.id, &wd(t.path(), "web"))
        .unwrap();
    let d = s
        .add_member(c.id, AgentKind::Claude, "s3", repo.id, &wd(t.path(), "Api"))
        .unwrap();
    let e = s
        .add_member(c.id, AgentKind::Claude, "s4", repo.id, &wd(t.path(), "api"))
        .unwrap();
    assert_eq!(
        [a.label, b.label, d.label, e.label],
        ["claude", "codex", "claude-api", "claude-api-2"]
    );
    let labels: Vec<String> = s
        .members(c.id)
        .unwrap()
        .into_iter()
        .map(|m| m.label)
        .collect();
    assert_eq!(labels.len(), 4);
}

#[test]
fn chat_posts_never_reach_an_inbox() {
    let (_t, s, repo) = setup();
    let other = s
        .create_agent(AgentKind::Other, repo.id, Origin::Live, 1)
        .unwrap();
    let c = s.create_chat("talk", repo.id).unwrap();
    let p = s.insert_post(c.id, "you", "hello @claude").unwrap();
    assert_eq!(p.msg_type, MsgType::Chat);
    assert_eq!(p.thread_id, c.thread_id);
    assert_eq!(s.bind_unassigned(&other, repo.id).unwrap(), 0);
    assert!(s.inbox(&other.id, true, 50).unwrap().is_empty());
    assert!(s.unpushed(&other.id).unwrap().is_empty());
    let posts = s.posts_after(c.id, 0, 50).unwrap();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].from, "you");
    assert_eq!(s.chat_by_thread(c.thread_id).unwrap().unwrap().id, c.id);
}

#[test]
fn answer_deliveries_closes_only_open_ones() {
    let (t, s, repo) = setup();
    let c = s.create_chat("talk", repo.id).unwrap();
    let m = s
        .add_member(c.id, AgentKind::Codex, "s2", repo.id, &wd(t.path(), "x"))
        .unwrap();
    let p = s.insert_post(c.id, "you", "@codex hi").unwrap();
    let d1 = s
        .insert_delivery(c.id, p.id, m.id, false, DeliveryStatus::Pending)
        .unwrap();
    let d2 = s
        .insert_delivery(c.id, p.id, m.id, true, DeliveryStatus::Launched)
        .unwrap();
    let d3 = s
        .insert_delivery(c.id, p.id, m.id, true, DeliveryStatus::Capped)
        .unwrap();
    assert_eq!(s.answer_deliveries(c.id, m.id).unwrap(), 2);
    let all = s
        .deliveries_with_status(&[
            DeliveryStatus::Answered,
            DeliveryStatus::Capped,
            DeliveryStatus::Pending,
        ])
        .unwrap();
    let status = |id| all.iter().find(|d| d.id == id).unwrap().status;
    assert_eq!(status(d1.id), DeliveryStatus::Answered);
    assert_eq!(status(d2.id), DeliveryStatus::Answered);
    assert_eq!(status(d3.id), DeliveryStatus::Capped);
}

#[test]
fn capped_noted_is_true_once_until_reset() {
    let (_t, s, repo) = setup();
    let c = s.create_chat("talk", repo.id).unwrap().id;
    assert_eq!(s.bump_ai_deliveries(c).unwrap(), 1);
    assert_eq!(s.bump_ai_deliveries(c).unwrap(), 2);
    assert!(s.set_capped_noted(c).unwrap());
    assert!(!s.set_capped_noted(c).unwrap());
    s.reset_ai_deliveries(c).unwrap();
    assert_eq!(s.chat(c).unwrap().ai_deliveries, 0);
    assert!(s.set_capped_noted(c).unwrap());
}

#[test]
fn same_session_cannot_join_a_chat_twice() {
    let (t, s, repo) = setup();
    let c = s.create_chat("talk", repo.id).unwrap();
    s.add_member(c.id, AgentKind::Claude, "sid", repo.id, &wd(t.path(), "a"))
        .unwrap();
    assert!(
        s.add_member(c.id, AgentKind::Claude, "sid", repo.id, &wd(t.path(), "b"))
            .is_err()
    );
}

#[test]
fn member_for_session_skips_closed_chats() {
    let (t, s, repo) = setup();
    let c1 = s.create_chat("one", repo.id).unwrap();
    let c2 = s.create_chat("two", repo.id).unwrap();
    s.add_member(c1.id, AgentKind::Claude, "sid", repo.id, &wd(t.path(), "a"))
        .unwrap();
    s.add_member(c2.id, AgentKind::Claude, "sid", repo.id, &wd(t.path(), "a"))
        .unwrap();
    s.close_chat(c2.id, None).unwrap();
    let ms = s.member_for_session("sid").unwrap();
    assert_eq!(ms.len(), 1);
    assert_eq!(ms[0].chat_id, c1.id);
    assert_eq!(s.list_chats(false).unwrap().len(), 1);
    assert_eq!(s.list_chats(true).unwrap().len(), 2);
}
