use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::api::{Command, Connection, Event};

fn online_client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.profile = "agent-a".into();
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "agent-a".into(),
    });
    c.chat.id = "rt-1".into();
    c.chat.stored = "s-1".into();
    c.binding = 1;
    (c, rx)
}

fn sent(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            assert_eq!(method, "session.worktrees");
            out.push((id, params));
        }
    }
    out
}

fn answer(c: &mut Client, id: u64, result: Result<Value, &str>) {
    let result = result.map_err(Into::into);
    c.event(Event::Result { id, result });
}

fn row(id: Option<&str>, branch: Option<&str>) -> Value {
    json!({ "path": "/work/a", "repo": "/work", "subagent_id": id, "branch": branch })
}

#[test]
fn a_shown_chat_asks_for_itself_every_ten_seconds() {
    let (mut c, mut rx) = online_client();
    let (view, start) = (c.view_id, Instant::now());
    assert!(c.refresh_session_worktrees(view, start));
    let first = sent(&mut rx);
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].1,
        json!({ "session_id": "rt-1", "profile": "agent-a" })
    );

    // A second window, or a slow answer, does not ask again.
    let later = start + SESSION_WORKTREES_POLL;
    assert!(!c.refresh_session_worktrees(view, later));
    let rows = json!({ "worktrees": [
        row(None, Some("chat-branch")),
        row(Some("sub-1"), Some("main")),
        row(Some("sub-2"), None),
        row(Some("sub-1"), Some("fix-login")),
        row(Some("sub-1"), None),
    ] });
    answer(&mut c, first[0].0, Ok(rows));
    let branches = c.chat.subagent_controls.branches.by_id();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches["sub-1"], "fix-login");
    assert_eq!(c.take_idle_replies(), 0);

    assert!(!c.refresh_session_worktrees(view, later - Duration::from_millis(1)));
    assert!(c.refresh_session_worktrees(view, later));
    assert_eq!(sent(&mut rx).len(), 1);
    assert!(c.error.is_empty());
}

#[test]
fn a_gateway_without_the_method_is_asked_once_per_connection() {
    let (mut c, mut rx) = online_client();
    let (view, mut now) = (c.view_id, Instant::now());
    assert!(c.refresh_session_worktrees(view, now));
    let id = sent(&mut rx)[0].0;
    answer(&mut c, id, Err("JSON-RPC -32601: method not found"));
    assert!(c.error.is_empty());
    now += Duration::from_secs(600);
    assert!(!c.refresh_session_worktrees(view, now));
    c.binding += 1;
    assert!(c.refresh_session_worktrees(view, now));
}

#[test]
fn three_failures_stop_the_reads_and_keep_the_known_branches() {
    let (mut c, mut rx) = online_client();
    let (view, mut now) = (c.view_id, Instant::now());
    let rows = json!({ "worktrees": [row(Some("sub-1"), Some("main"))] });
    for result in [Ok(rows), Err("busy"), Err("busy"), Err("busy")] {
        assert!(c.refresh_session_worktrees(view, now));
        let id = sent(&mut rx)[0].0;
        answer(&mut c, id, result);
        now += SESSION_WORKTREES_POLL;
    }
    assert_eq!(c.take_idle_replies(), 3);
    assert!(!c.refresh_session_worktrees(view, now));
    assert_eq!(c.chat.subagent_controls.branches.by_id()["sub-1"], "main");
    assert!(c.error.is_empty());
}

#[test]
fn an_answer_for_another_chat_or_agent_is_dropped() {
    let rows = json!([row(Some("sub-1"), Some("main"))]);
    for (extra, rebind) in [
        (json!({ "session_id": "rt-other" }), false),
        (json!({ "profile": "agent-b" }), false),
        (json!({}), true),
    ] {
        let (mut c, mut rx) = online_client();
        let view = c.view_id;
        assert!(c.refresh_session_worktrees(view, Instant::now()));
        let id = sent(&mut rx)[0].0;
        let mut reply = extra;
        reply["worktrees"] = rows.clone();
        if rebind {
            c.binding += 1;
        }
        answer(&mut c, id, Ok(reply));
        assert!(c.chat.subagent_controls.branches.by_id().is_empty());
    }
}
