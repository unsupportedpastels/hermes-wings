use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::types::SessionExtras;

fn online_client(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.profile = profile.into();
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: profile.into(),
    });
    c.chat.id = "rt-1".into();
    c.chat.stored = "s-1".into();
    c.binding = 1;
    (c, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn running_proc(id: &str, title: &str) -> BackgroundProcess {
    BackgroundProcess {
        id: id.into(),
        title: title.into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    }
}

#[test]
fn missing_method_latches_unsupported_until_reconnect() {
    let (mut c, mut rx) = online_client("default");
    let vid = c.view_id;
    c.chat.status_stack.background = vec![running_proc("p1", "watch")];

    assert!(c.try_refresh_background_processes(vid));
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "process.list");
    let rpc_id = rpcs[0].0;

    c.event(Event::Result {
        id: rpc_id,
        result: Err("JSON-RPC -32601: method not found".into()),
    });
    assert!(c.error.is_empty());
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert!(!c.chat.process_refresh_needed);

    // Further attempts are suppressed while latched unsupported.
    assert!(!c.try_refresh_background_processes(vid));
    assert!(drain_rpcs(&mut rx).is_empty());

    // Reconnect clears the unsupported latch.
    c.event(Event::Disconnected("drop".into()));
    c.dial();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let _ = drain_rpcs(&mut rx);
    c.chat.id = "rt-2".into();
    c.binding += 1;
    assert!(c.try_refresh_background_processes(vid));
    assert_eq!(drain_rpcs(&mut rx).len(), 1);
}

#[test]
fn session_not_found_latches_until_rebind_and_transient_error_allows_retry() {
    let (mut c, mut rx) = online_client("default");
    let vid = c.view_id;
    c.chat.status_stack.background = vec![running_proc("p1", "watch")];

    // Transient 500 error leaves rows and does not latch.
    assert!(c.try_refresh_background_processes(vid));
    let id1 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id1,
        result: Err("500 internal server error".into()),
    });
    assert!(c.error.is_empty());
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert!(!c.process_list_settled_for(&c.tabs[0]));

    // Subsequent attempt proceeds.
    assert!(c.try_refresh_background_processes(vid));
    let id2 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id2,
        result: Err("4001 session not found".into()),
    });
    assert!(c.error.is_empty());
    assert!(!c.try_refresh_background_processes(vid));
    assert!(drain_rpcs(&mut rx).is_empty());

    // Rebinding (new binding, even same chat id) clears the gone latch.
    c.binding += 1;
    assert!(c.try_refresh_background_processes(vid));
    let id3 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id3,
        result: Ok(json!({ "processes": [] })),
    });
    assert!(c.process_list_settled_for(&c.tabs[0]));
    assert!(c.chat.status_stack.background.is_empty());
}

#[test]
fn late_answer_for_wrong_binding_stale_rpc_or_other_session_is_ignored() {
    let (mut c, mut rx) = online_client("default");
    let vid = c.view_id;
    c.binding = 5;

    assert!(c.try_refresh_background_processes(vid));
    let id1 = drain_rpcs(&mut rx)[0].0;

    // Mismatched top-level session_id is ignored.
    c.process_list_receipt(
        id1 + 10,
        5,
        &json!({
            "session_id": "rt-other",
            "processes": [{"session_id": "p-bad", "command": "nope", "status": "running"}]
        }),
    );
    assert!(c.chat.status_stack.background.is_empty());
    assert!(!c.process_list_settled_for(&c.tabs[0]));

    // Newer binding receives valid reply.
    c.process_list_receipt(
        id1 + 10,
        5,
        &json!({
            "session_id": "rt-1",
            "processes": [{"session_id": "p-ok", "command": "ok", "status": "running"}]
        }),
    );
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert_eq!(c.chat.status_stack.background[0].id, "p-ok");
    assert!(c.process_list_settled_for(&c.tabs[0]));

    // Stale lower rpc_id or old binding cannot overwrite.
    c.process_list_receipt(id1, 5, &json!({ "processes": [] }));
    c.process_list_receipt(id1 + 20, 4, &json!({ "processes": [] }));
    assert_eq!(c.chat.status_stack.background.len(), 1);
}

#[test]
fn pending_background_shows_placeholder_and_holds_until_settled_or_expired() {
    let (mut c, mut rx) = online_client("default");
    let now = Instant::now();
    c.chat.id = String::new();
    c.chat.stored = "s-1".into();

    // Roster reports 2 background processes before first process.list settles.
    c.refresh_live_work_rosters(&["default".into()], now);
    let roster_id = drain_rpcs(&mut rx)[0].0;
    c.roster_reply(
        roster_id,
        "default",
        &json!({"sessions": [{"session_id": "s-1", "background": 2}]}),
    );
    assert_eq!(
        c.pending_background_for_tab(&c.tabs[0], now),
        PendingBackground::Placeholder(2)
    );

    // Once process.list settles with a running row, pending becomes None and row is held.
    c.chat.id = "rt-1".into();
    c.binding = 2;
    c.process_list_receipt(
        10,
        2,
        &json!({"processes": [{"session_id": "p1", "command": "compact", "status": "running"}]}),
    );
    assert_eq!(
        c.pending_background_for_tab(&c.tabs[0], now),
        PendingBackground::None
    );

    // Transport loss clears live rows but holds the running row for reconnect.
    c.roster_transport_lost();
    assert!(c.chat.status_stack.background.is_empty());
    let held = c.pending_background_for_tab(&c.tabs[0], Instant::now());
    assert!(
        matches!(held, PendingBackground::Held(ref rows) if rows.len() == 1 && rows[0].id == "p1")
    );

    // While Phase::Lost, pending returns None so offline projection clears composer.
    c.phase = Phase::Lost;
    assert_eq!(
        c.pending_background_for_tab(&c.tabs[0], Instant::now()),
        PendingBackground::None
    );
    c.phase = Phase::Online;

    // Expired TTL drops the hold.
    assert_eq!(
        c.pending_background_for_tab(
            &c.tabs[0],
            Instant::now() + HELD_BACKGROUND_TTL + Duration::from_secs(1)
        ),
        PendingBackground::None
    );

    // Empty process.list settles and releases the hold permanently.
    c.binding = 3;
    c.process_list_receipt(11, 3, &json!({"processes": []}));
    assert_eq!(
        c.pending_background_for_tab(&c.tabs[0], Instant::now()),
        PendingBackground::None
    );
}

#[test]
fn roster_reply_resolves_lineage_and_skips_dirty_while_process_list_in_flight() {
    let (mut c, mut rx) = online_client("default");
    c.chat.stored = "s-new".into();
    c.chat.id = "rt-new".into();
    c.session_extras.insert(
        "s-new".into(),
        SessionExtras {
            lineage_ids: vec!["s-old".into(), "s-new".into()],
            ..Default::default()
        },
    );
    let vid = c.view_id;

    // Start process.list first (in flight).
    assert!(c.try_refresh_background_processes(vid));
    let _ = drain_rpcs(&mut rx);
    assert!(!c.chat.process_refresh_needed);

    // Roster arrives under lineage ancestor while process.list is in flight:
    // revision bumps, but process_refresh_needed stays false to avoid duplicate read.
    let rev0 = c.roster_revision_for_tab(&c.tabs[0]);
    c.refresh_live_work_rosters(&["default".into()], Instant::now());
    let roster_id = drain_rpcs(&mut rx)[0].0;
    c.roster_reply(
        roster_id,
        "default",
        &json!({"sessions": [{"session_id": "s-old", "background": 1}]}),
    );
    assert!(c.roster_revision_for_tab(&c.tabs[0]) > rev0);
    assert!(!c.chat.process_refresh_needed);
}

#[test]
fn held_background_cache_is_bounded() {
    let mut holds = BackgroundHolds::default();
    let base = Instant::now();
    for i in 0..(MAX_HELD_BACKGROUND + 20) {
        holds.hold(
            0,
            &format!("s-{i}"),
            vec![running_proc(&format!("p-{i}"), "job")],
            base + Duration::from_millis(i as u64),
        );
    }
    assert!(holds.held.len() <= MAX_HELD_BACKGROUND);
}

#[test]
fn finished_rows_auto_dismiss_after_linger_and_cancel_on_restart_or_manual_dismiss() {
    let (mut c, mut rx) = online_client("default");
    let vid = c.view_id;
    let t0 = Instant::now();
    c.binding = 2;

    c.process_list_receipt(
        10,
        2,
        &json!({
            "processes": [
                {"session_id": "p-done", "command": "ok", "status": "exited", "exit_code": 0},
                {"session_id": "p-fail", "command": "bad", "status": "exited", "exit_code": 2},
                {"session_id": "p-man", "command": "man", "status": "exited", "exit_code": 0},
                {"session_id": "p-run", "command": "live", "status": "running"}
            ]
        }),
    );
    c.sync_background_deadlines_at(t0);
    assert_eq!(
        c.next_background_dismiss_at(),
        Some(t0 + BACKGROUND_SUCCESS_LINGER)
    );

    // Manual dismiss removes row and cancels its deadline.
    c.dismiss_background_process(vid, "p-man");
    assert!(!c.process_list.finished_deadlines.contains_key("p-man"));

    // Re-syncing later does not push back existing deadlines.
    c.sync_background_deadlines_at(t0 + Duration::from_secs(2));
    assert_eq!(
        c.next_background_dismiss_at(),
        Some(t0 + BACKGROUND_SUCCESS_LINGER)
    );

    // +3s: nothing expired yet.
    assert!(!c.expire_finished_background(t0 + Duration::from_secs(3)));
    assert_eq!(c.chat.status_stack.background.len(), 3);

    // +4s: p-done auto-dismisses; p-fail and p-run remain.
    assert!(c.expire_finished_background(t0 + BACKGROUND_SUCCESS_LINGER));
    assert!(c.chat.status_stack.dismissed_background.contains("p-done"));
    assert_eq!(c.chat.status_stack.background.len(), 2);
    assert_eq!(
        c.next_background_dismiss_at(),
        Some(t0 + BACKGROUND_FAILURE_LINGER)
    );

    // Subsequent process.list still listing p-done does not resurrect it.
    c.process_list_receipt(
        11,
        2,
        &json!({
            "processes": [
                {"session_id": "p-done", "command": "ok", "status": "exited", "exit_code": 0},
                {"session_id": "p-fail", "command": "bad", "status": "exited", "exit_code": 2},
                {"session_id": "p-run", "command": "live", "status": "running"}
            ]
        }),
    );
    assert_eq!(c.chat.status_stack.background.len(), 2);

    // +12s: p-fail auto-dismisses; p-run remains and no deadline is left.
    assert!(c.expire_finished_background(t0 + BACKGROUND_FAILURE_LINGER));
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert_eq!(c.chat.status_stack.background[0].id, "p-run");
    assert_eq!(c.next_background_dismiss_at(), None);
    let _ = drain_rpcs(&mut rx);
}

#[test]
fn stop_on_gone_session_dismisses_without_error_and_holds_follow_lineage() {
    let (mut c, mut rx) = online_client("default");
    let vid = c.view_id;
    c.chat.stored = "s-old".into();
    c.chat.id = "rt-1".into();
    c.binding = 3;
    c.process_list_receipt(
        10,
        3,
        &json!({
            "processes": [
                {"session_id": "p1", "command": "one", "status": "running"},
                {"session_id": "p2", "command": "two", "status": "running"}
            ]
        }),
    );

    // process.kill returning 4001 dismisses p1, latches gone, and sets no error.
    c.stop_background_process(vid, "p1");
    let kill_id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: kill_id,
        result: Err("4001 session not found".into()),
    });
    assert!(c.error.is_empty());
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert_eq!(c.chat.status_stack.background[0].id, "p2");

    // Stopping p2 while already latched gone dismisses locally without sending process.kill.
    c.stop_background_process(vid, "p2");
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(c.chat.status_stack.background.is_empty());

    // Lineage alias lookup: hold under s-old, read under rotated s-new.
    c.background_holds.hold(
        0,
        "s-old",
        vec![running_proc("p-rot", "rot")],
        Instant::now(),
    );
    c.session_extras.insert(
        "s-new".into(),
        SessionExtras {
            lineage_ids: vec!["s-old".into(), "s-new".into()],
            ..Default::default()
        },
    );
    c.chat.stored = "s-new".into();
    c.binding = 4;
    let held = c.pending_background_for_tab(&c.tabs[0], Instant::now());
    assert!(
        matches!(held, PendingBackground::Held(ref rows) if rows.len() == 1 && rows[0].id == "p-rot")
    );
}
