//! Multi-window and cross-tab `session.context_breakdown` deduplication tests.
use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn online_client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        profile: "default".into(),
        url: "http://127.0.0.1:0".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    (c, rx)
}

fn attach_tab(c: &mut Client, id: &str, new: bool) -> (usize, u64) {
    if new {
        c.new_tab();
    }
    c.install_snapshot(
        &json!({
            "session_id": format!("rt-{id}"),
            "stored_session_id": id,
            "subscription_id": format!("sub-{id}"),
            "info": {"provider": "a", "model": "same"}
        }),
        false,
    );
    (c.selected, c.view_id)
}

fn drain_breakdowns(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.context_breakdown"
        {
            out.push((id, params["session_id"].as_str().unwrap_or("").to_owned()));
        }
    }
    out
}

fn reply_ok(c: &mut Client, id: u64, sid: &str, used: u64) {
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "profile": "default",
            "session_id": sid,
            "model": "same",
            "context_used": used,
            "context_max": 1000,
            "categories": [{"id": "sys", "label": "System", "color": "#111", "tokens": used}]
        })),
    });
}

#[test]
fn alternating_windows_and_empty_tab_do_not_re_request_breakdown() {
    let (mut c, mut rx) = online_client();
    let (t0, v0) = attach_tab(&mut c, "one", false);
    let (t1, v1) = attach_tab(&mut c, "two", true);
    c.new_tab();
    let empty = c.selected;
    let _ = drain_breakdowns(&mut rx);

    let base = Instant::now();
    let mut total_one = 0usize;
    let mut total_two = 0usize;
    let mut inflight_one = 0usize;
    let mut inflight_two = 0usize;

    for round in 0..10u64 {
        let now = base + Duration::from_secs(round);
        for &ix in &[t0, t1, empty] {
            c.select(ix);
            c.tick_at(true, now);
        }
        let sent = drain_breakdowns(&mut rx);
        for &(id, ref sid) in &sent {
            if sid == "rt-one" {
                total_one += 1;
                inflight_one += 1;
            } else if sid == "rt-two" {
                total_two += 1;
                inflight_two += 1;
            }
            assert!(inflight_one <= 1, "round {round}: >1 in flight for rt-one");
            assert!(inflight_two <= 1, "round {round}: >1 in flight for rt-two");
            reply_ok(&mut c, id, sid, if sid == "rt-one" { 111 } else { 222 });
            if sid == "rt-one" {
                inflight_one -= 1;
            } else if sid == "rt-two" {
                inflight_two -= 1;
            }
        }
    }

    assert_eq!(total_one, 1, "rt-one sent {total_one} breakdowns");
    assert_eq!(total_two, 1, "rt-two sent {total_two} breakdowns");
    // Both settled breakdowns and monotonic session timers remain visible regardless of cursor.
    c.select(empty);
    assert_eq!(c.status_metrics_for(v0).context_used, Some(111));
    assert_eq!(c.status_metrics_for(v1).context_used, Some(222));
    assert!(c.status_metrics_for(v0).session_timer.is_some());
    assert!(c.status_metrics_for(v1).session_timer.is_some());
}

#[test]
fn single_window_tab_switch_and_mixed_enabled_keep_inflight_and_settled() {
    let (mut c, mut rx) = online_client();
    let (t0, v0) = attach_tab(&mut c, "one", false);
    let (t1, _) = attach_tab(&mut c, "two", true);
    let _ = drain_breakdowns(&mut rx);

    let now = Instant::now();
    c.select(t0);
    c.tick_at(true, now);
    let first = drain_breakdowns(&mut rx);
    assert_eq!(first.len(), 1);
    let (req_id, sid) = first[0].clone();

    // While req_id is still in flight, toggling enabled false/true and visiting t1/empty
    // must neither orphan req_id nor launch a second in-flight request.
    c.tick_at(false, now);
    c.tick_at(true, now);
    c.select(t1);
    c.tick_at(false, now);
    c.select(t0);
    c.tick_at(true, now);
    assert!(drain_breakdowns(&mut rx).is_empty());

    reply_ok(&mut c, req_id, &sid, 333);
    assert_eq!(c.status_metrics_for(v0).context_used, Some(333));

    // After settling, alternating enabled=true / enabled=false (two windows, different
    // status-bar visibility) and tab switches must send zero breakdowns.
    for _ in 0..5 {
        c.tick_at(false, now);
        c.tick_at(true, now);
        c.select(t1);
        c.tick_at(false, now);
        c.select(t0);
        c.tick_at(true, now);
    }
    assert!(drain_breakdowns(&mut rx).is_empty());
    assert_eq!(c.status_metrics_for(v0).context_used, Some(333));
}

#[test]
fn real_changes_and_reconnect_still_refetch_once_and_retry_stays_bounded() {
    let (mut c, mut rx) = online_client();
    let (t0, _) = attach_tab(&mut c, "one", false);
    let (t1, _) = attach_tab(&mut c, "two", true);
    let _ = drain_breakdowns(&mut rx);

    let now = Instant::now();
    c.select(t0);
    c.tick_at(true, now);
    let (id, _) = drain_breakdowns(&mut rx).pop().unwrap();
    reply_ok(&mut c, id, "rt-one", 100);

    // Turning off, changing chat state, and turning back on fetches once.
    c.tick_at(false, now);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.updated",
            "session_id": "rt-one",
            "subscription_id": "sub-one",
            "profile": "default",
            "payload": {"operation": "compress"},
            "seq": 1
        }),
    });
    c.tick_at(false, now);
    assert!(drain_breakdowns(&mut rx).is_empty());
    c.tick_at(true, now);
    let (id2, _) = drain_breakdowns(&mut rx).pop().unwrap();
    // Returning an error enters [1, 4, 12]s backoff; visiting t1 must not reset attempt=0.
    c.event(Event::Result {
        id: id2,
        result: Err("temporary".into()),
    });
    c.select(t1);
    c.tick_at(false, now);
    c.select(t0);
    c.tick_at(true, now + Duration::from_millis(500));
    assert!(drain_breakdowns(&mut rx).is_empty());
    assert_eq!(c.chat.metrics.idle.attempt, 1);

    // Exhaust retries while interleaving t1.
    for wait in [1u64, 4, 12] {
        let due = c.chat.metrics.idle.retry.unwrap();
        assert!(due <= Instant::now() + Duration::from_secs(wait));
        c.select(t1);
        c.tick_at(false, due);
        c.select(t0);
        c.tick_at(true, due);
        let (rid, _) = drain_breakdowns(&mut rx).pop().unwrap();
        c.event(Event::Result {
            id: rid,
            result: Err("temporary".into()),
        });
    }
    assert!(c.chat.metrics.idle.settled);
    c.select(t1);
    c.tick_at(false, Instant::now() + Duration::from_secs(60));
    c.select(t0);
    c.tick_at(true, Instant::now() + Duration::from_secs(60));
    assert!(drain_breakdowns(&mut rx).is_empty());

    // Disconnect + reconnect resets metrics and fetches once per idle bound tab.
    while rx.try_recv().is_ok() {}
    c.event(Event::Disconnected("Gateway stopped responding".into()));
    c.reconnect();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            let base = params["session_id"].as_str().unwrap_or("one");
            c.event(Event::Result {
                id,
                result: Ok(json!({
                    "session_id": format!("rt-{base}"),
                    "stored_session_id": base,
                    "subscription_id": format!("sub-{base}-r"),
                    "running": false,
                    "info": {"provider": "a", "model": "same"}
                })),
            });
        }
    }
    assert_eq!(c.phase, Phase::Online);
    c.select(t0);
    let _ = drain_breakdowns(&mut rx);
    c.tick_at(true, Instant::now());
    let after = drain_breakdowns(&mut rx);
    assert_eq!(after.len(), 1);
}

#[test]
fn session_timer_anchor_across_switch_new_chat_resume_compress_and_reconnect() {
    let (mut c, mut rx) = online_client();
    let t0 = Instant::now();
    // Empty draft tab has no session timer even after ticking.
    let empty_view = c.tabs[0].view_id;
    c.tick_at(false, t0);
    assert_eq!(c.tabs[0].chat.metrics.focused_since, None);
    assert_eq!(c.status_metrics_for(empty_view).session_timer, None);

    // Binding and ticking stamps focused_since even when context-usage display is disabled.
    let (i0, v0) = attach_tab(&mut c, "one", false);
    c.tick_at(false, t0);
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t0));
    assert!(drain_breakdowns(&mut rx).is_empty());

    // Switching to another tab and back preserves focused_since (warm cache contract).
    let (i1, _) = attach_tab(&mut c, "two", true);
    let t1 = t0 + Duration::from_secs(15);
    c.tick_at(false, t1);
    assert_eq!(c.tabs[i1].chat.metrics.focused_since, Some(t1));
    c.select(i0);
    c.tick_at(false, t0 + Duration::from_secs(30));
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t0));

    // Compress, rewind, model/provider change, and reset preserve focused_since.
    for (seq, payload) in [
        (2, json!({"operation": "compress"})),
        (3, json!({"operation": "rewind"})),
        (4, json!({"operation": "reset"})),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "session.updated",
                "session_id": "rt-one",
                "subscription_id": "sub-one",
                "profile": "default",
                "payload": payload,
                "seq": seq
            }),
        });
        assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t0), "seq {seq}");
    }
    c.tabs[i0]
        .chat
        .info(&json!({"provider": "b", "model": "other"}));
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t0));

    // Same-runtime online replay-gap snapshot preserves focused_since.
    c.install_snapshot(
        &json!({
            "session_id": "rt-one",
            "stored_session_id": "one",
            "subscription_id": "sub-one",
            "revision": 10,
            "info": {"provider": "b", "model": "other"}
        }),
        false,
    );
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t0));

    // Cold resume (new runtime ID) resets focused_since until the next tick.
    c.install_snapshot(
        &json!({
            "session_id": "rt-one-new",
            "stored_session_id": "one",
            "subscription_id": "sub-one-2",
            "revision": 11,
            "info": {"provider": "b", "model": "other"}
        }),
        false,
    );
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, None);
    let t2 = t0 + Duration::from_secs(45);
    c.tick_at(false, t2);
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t2));

    // In-place navigation to another chat replaces the tab and clears focused_since.
    while rx.try_recv().is_ok() {}
    c.open_session_in_place("three");
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, None);
    assert_ne!(c.tabs[i0].view_id, v0);
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.resume"
        {
            c.event(Event::Result {
                id,
                result: Ok(json!({
                    "session_id": "rt-three",
                    "stored_session_id": "three",
                    "subscription_id": "sub-three",
                    "info": {"provider": "a", "model": "same"}
                })),
            });
        }
    }
    let t3 = t0 + Duration::from_secs(60);
    c.tick_at(false, t3);
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, Some(t3));

    // Disconnect clears focused_since and session_timer in protocol (status_hold keeps UI steady).
    let v3 = c.tabs[i0].view_id;
    c.event(Event::Disconnected("drop".into()));
    assert_eq!(c.tabs[i0].chat.metrics.focused_since, None);
    assert_eq!(c.status_metrics_for(v3).session_timer, None);
}
