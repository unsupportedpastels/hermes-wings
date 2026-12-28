//! Single-row reads against the shapes the gateway really sends: stored flags as `0`/`1`,
//! no live state, and a compaction parent where the list names a lineage.

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::sessions::SessionPatchOutcome;
use wings_protocol::core::{Client, Phase};

fn client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.mail.pushes = true;
    (c, rx)
}

fn rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn reply_lists(c: &mut Client, rx: &mut UnboundedReceiver<Command>, live: Value, stored: Value) {
    for (id, method, params) in rpcs(rx) {
        if method == "session.list" {
            let rows = if params["scope"] == "live" {
                live.clone()
            } else {
                stored.clone()
            };
            let result = Ok(json!({"sessions": rows, "next_cursor": null}));
            c.event(Event::Result { id, result });
        }
    }
}

/// `GET /api/sessions/{id}` as the gateway builds it from the stored row.
fn stored_row(id: &str, title: &str) -> Value {
    json!({
        "id": id, "source": "desktop", "title": title, "model": "m", "message_count": 4,
        "started_at": 100.0, "last_active": 200.0, "ended_at": null, "end_reason": null,
        "archived": 0, "pinned": 1, "hidden": 0, "parent_session_id": null, "chat_id": id,
        "unread": false, "is_active": true, "profile": "default"
    })
}

fn changed(seq: u64, ids: &[&str]) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": "sessions.changed", "payload": {
            "profiles": ["default"], "broadcast_id": format!("ep:{seq}"),
            "changes": [{"profile": "default", "seq": seq, "session_ids": ids,
                         "full_refresh": false, "tree_changed": false}]
        }}),
    }
}

#[test]
fn stored_row_does_not_clear_a_working_chat_elsewhere() {
    let (mut c, mut rx) = client();
    c.list(false);
    let live = json!([{"session_id": "s1", "id": "s1", "title": "A", "running": true,
                       "message_count": 3, "started_at": 100.0, "source": "desktop"}]);
    reply_lists(&mut c, &mut rx, live, json!([]));
    assert!(c.sessions[0].busy);
    c.apply_session_row_patch("default", &stored_row("s1", "A renamed"));
    assert_eq!(c.sessions[0].title, "A renamed");
    assert!(c.sessions[0].busy, "a stored row carries no live state");
    assert!(c.has_remote_busy_session());

    // The live list is what ends it; a full page says nothing about chats it leaves out.
    let other = json!({"sessions": [{"session_id": "x", "running": true}]});
    assert!(!c.apply_live_states("default", &other, 1));
    assert!(c.sessions[0].busy);
    assert!(c.apply_live_states("default", &other, 200));
    assert!(!c.sessions[0].busy);
    let again = json!({"sessions": [{"session_id": "s1", "id": "s1", "running": true}]});
    assert!(!c.apply_live_states("other", &again, 200));
    assert!(c.apply_live_states("default", &again, 200));
    assert!(c.sessions[0].busy);
}

#[test]
fn compacted_chat_is_patched_in_place_under_its_listed_id() {
    let (mut c, mut rx) = client();
    c.list(false);
    let live = json!([{"session_id": "root", "id": "root", "title": "Long", "running": false,
                       "message_count": 9, "started_at": 100.0, "source": "desktop"}]);
    reply_lists(&mut c, &mut rx, live, json!([]));

    // The change names the newest segment; its row points back at the chat that owns it.
    let mut tip = stored_row("tip", "Long, renamed");
    tip["parent_session_id"] = json!("mid");
    tip["chat_id"] = json!("root");
    let out = c.apply_session_row_patch("default", &tip);
    assert!(
        matches!(out, SessionPatchOutcome::Updated { .. }),
        "got {out:?}"
    );
    let rows: Vec<_> = c.sessions.iter().map(|s| (&*s.id, &*s.title)).collect();
    assert_eq!(rows, [("root", "Long, renamed")], "no duplicate, no reload");
    assert_eq!(c.session_extras["root"].parent_session_id, None);

    // Once learned, a turn streaming in that chat is recognized by the segment's id too.
    c.tabs[0].chat.id = "root".into();
    c.tabs[0].chat.stored = "root".into();
    c.tabs[0].chat.busy = true;
    assert!(c.has_session("tip") && c.is_active_busy_session("tip"));
    assert!(rpcs(&mut rx).is_empty());
}

#[test]
fn listed_lineage_survives_a_stored_row_and_a_real_branch_keeps_its_parent() {
    let (mut c, mut rx) = client();
    c.list(false);
    let stored = json!([
        {"session_id": "tip", "id": "tip", "title": "T", "message_count": 3, "source": "desktop",
         "_lineage_root_id": "root", "_lineage_ids": ["root", "tip"]},
        {"session_id": "kid", "id": "kid", "title": "K", "message_count": 3, "source": "desktop"}
    ]);
    reply_lists(&mut c, &mut rx, json!([]), stored);
    let mut tip = stored_row("tip", "T");
    tip["parent_session_id"] = json!("root");
    c.apply_session_row_patch("default", &tip);
    let e = &c.session_extras["tip"];
    assert_eq!((e.durable_id.as_str(), e.lineage_ids.len()), ("root", 2));
    assert_eq!(e.parent_session_id, None, "a compaction is not a branch");
    let mut kid = stored_row("kid", "K");
    kid["parent_session_id"] = json!("tip");
    kid["_branched_from"] = json!("tip");
    c.apply_session_row_patch("default", &kid);
    let parent = c.session_extras["kid"].parent_session_id.as_deref();
    assert_eq!(parent, Some("tip"));
}

#[test]
fn a_late_row_never_undoes_a_newer_list_or_a_local_edit() {
    let (mut c, mut rx) = client();
    c.apply_session_row_patch("default", &stored_row("s1", "Old"));
    let mark = c.row_read_mark();
    c.list(false);
    let live = json!([{"session_id": "s1", "id": "s1", "title": "Newer", "running": false,
                       "message_count": 5, "source": "desktop"}]);
    reply_lists(&mut c, &mut rx, live, json!([]));
    let out = c.apply_session_row_read("default", &stored_row("s1", "Old"), mark);
    assert_eq!(out, SessionPatchOutcome::Superseded);
    assert_eq!(c.sessions[0].title, "Newer");

    let mark = c.row_read_mark();
    c.sessions.clear();
    c.note_local_edit("s1");
    let out = c.apply_session_row_read("default", &stored_row("s1", "Newer"), mark);
    assert_eq!(out, SessionPatchOutcome::Superseded);
    assert!(c.sessions.is_empty(), "a deleted chat must not come back");
    let mark = c.row_read_mark();
    let out = c.apply_session_row_read("default", &stored_row("s1", "Later"), mark);
    assert!(matches!(out, SessionPatchOutcome::Updated { .. }));
}

#[test]
fn rename_elsewhere_reaches_the_open_tab_but_not_past_a_newer_title() {
    let (mut c, _rx) = client();
    c.tabs[0].chat.id = "s1".into();
    c.tabs[0].chat.stored = "s1".into();
    c.tabs[0].chat.title = "First".into();
    c.apply_session_row_patch("default", &stored_row("s1", "Renamed elsewhere"));
    assert_eq!(c.tabs[0].chat.title, "Renamed elsewhere");
    let mark = c.row_read_mark();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.title", "session_id": "",
                       "payload": {"session_id": "s1", "title": "Auto title"}}),
    });
    assert_eq!(c.tabs[0].chat.title, "Auto title");
    c.apply_session_row_read("default", &stored_row("s1", "Renamed elsewhere"), mark);
    assert_eq!(c.tabs[0].chat.title, "Auto title");
    assert_eq!(c.sessions[0].title, "Auto title");
}

#[test]
fn row_reads_do_not_add_chats_the_list_leaves_out() {
    let (mut c, mut rx) = client();
    let mut api = stored_row("api", "API run");
    api["source"] = json!("api_server");
    c.apply_session_row_patch("default", &api);
    assert!(c.sessions.is_empty());
    c.search = "needle".into();
    c.list(false);
    reply_lists(&mut c, &mut rx, json!([]), json!([]));
    c.apply_session_row_patch("default", &stored_row("s1", "hay"));
    assert!(c.sessions.is_empty(), "search results keep to the search");
    c.apply_session_row_patch("default", &stored_row("s2", "a needle"));
    assert_eq!(c.sessions.len(), 1);
}

#[test]
fn sequence_gap_also_repairs_project_folders() {
    let (mut c, _rx) = client();
    c.event(changed(1, &["s1"]));
    assert!(!c.take_sessions_delta().unwrap().tree_changed);
    c.event(changed(4, &["s1"]));
    let d = c.take_sessions_delta().unwrap();
    assert!(d.full_refresh && d.tree_changed);
}

#[test]
fn changes_in_other_profiles_are_noted_and_drained_once() {
    let (mut c, _rx) = client();
    c.event(changed(1, &["s1"]));
    assert!(!c.has_other_profiles_changed());
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "sessions.changed", "payload": {
            "profiles": ["work"], "broadcast_id": "ep:9",
            "changes": [{"profile": "work", "seq": 1, "session_ids": ["w1"]}]
        }}),
    });
    let _ = c.take_sessions_delta();
    assert!(c.has_other_profiles_changed() && c.take_other_profiles_changed());
    assert!(!c.take_other_profiles_changed());
    assert!(c.take_sessions_delta().is_none(), "not this profile's list");
}

#[test]
fn child_of_a_tool_board_or_one_shot_run_is_no_new_chat() {
    let (mut c, _rx) = client();
    let mut child = stored_row("child", "Worker");
    child["parent_session_id"] = json!("s1");
    for source in ["tool", "kanban", "oneshot", "acp", " Tool ", "subagent"] {
        child["source"] = json!(source);
        let out = c.apply_session_row_patch("default", &child);
        let quiet = SessionPatchOutcome::Ignored {
            is_internal_child: true,
        };
        assert_eq!(out, quiet, "{source}");
    }
    // A compacted segment of such a run says as little.
    child["end_reason"] = json!("compression");
    child["source"] = json!("tool");
    let out = c.apply_session_row_patch("default", &child);
    assert!(matches!(out, SessionPatchOutcome::Ignored { .. }));
    // A conversation that continues in a new chat still needs the list.
    child["end_reason"] = Value::Null;
    child["source"] = json!("desktop");
    let out = c.apply_session_row_patch("default", &child);
    assert_eq!(out, SessionPatchOutcome::FallbackFullRefresh);
    assert!(c.sessions.is_empty());
}

#[test]
fn subagent_delta_honors_show_subagents_without_full_refresh() {
    let (mut c, _rx) = client();
    // Explicit `show_subagents: true` upserts in place even with `parent_session_id`.
    let mut visible = stored_row("sub-1", "Visible worker");
    visible["source"] = json!("subagent");
    visible["parent_session_id"] = json!("parent-1");
    visible["show_subagents"] = json!(true);
    let out = c.apply_session_row_patch("default", &visible);
    assert_eq!(
        out,
        SessionPatchOutcome::Updated {
            archived_changed: false,
            is_cron: false,
        }
    );
    assert_eq!(c.sessions.len(), 1);
    assert_eq!(c.sessions[0].id, "sub-1");

    // Explicit `show_subagents: false` wins over an already-listed subagent row.
    let mut off = stored_row("sub-off", "Hidden worker");
    off["source"] = json!("subagent");
    off["parent_session_id"] = json!("parent-1");
    off["show_subagents"] = json!(false);
    assert_eq!(
        c.apply_session_row_patch("default", &off),
        SessionPatchOutcome::Ignored {
            is_internal_child: true,
        }
    );
    assert_eq!(c.sessions.len(), 1);

    // Older backend omitting `show_subagents` inherits visibility when a subagent is already listed.
    let mut legacy = stored_row("sub-legacy", "Legacy worker");
    legacy["source"] = json!("subagent");
    legacy["parent_session_id"] = json!("parent-1");
    assert_eq!(
        c.apply_session_row_patch("default", &legacy),
        SessionPatchOutcome::Updated {
            archived_changed: false,
            is_cron: false,
        }
    );
    assert_eq!(c.sessions.len(), 2);

    // `is_internal_child: true` is always ignored even when `show_subagents: true`.
    let mut internal = stored_row("sub-int", "Internal");
    internal["source"] = json!("subagent");
    internal["is_internal_child"] = json!(true);
    internal["show_subagents"] = json!(true);
    assert_eq!(
        c.apply_session_row_patch("default", &internal),
        SessionPatchOutcome::Ignored {
            is_internal_child: true,
        }
    );
    assert_eq!(c.sessions.len(), 2);
}
