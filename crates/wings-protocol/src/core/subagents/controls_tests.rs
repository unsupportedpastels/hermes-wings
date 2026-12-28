use super::controls::{
    SUBAGENT_TAIL_MAX_BYTES, SubagentControlKind, SubagentControlStatus, SubagentControlsState,
    SubagentStreamKind, SubagentTail, trailing_utf8_tail,
};
use super::{MAX_SUBAGENTS, bump_subagent_rev};
use crate::api::{Command, Connection, Event};
use crate::core::Client;
use crate::core::chat::Chat;
use serde_json::{Value, json};
use std::time::Instant;
use tokio::sync::mpsc::UnboundedReceiver;

fn online_attached(profile: &str, session_id: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "secret-tok".into(),
        profile: profile.into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat.id = session_id.into();
    c.chat.stored = session_id.into();
    c.binding = 7;
    (c, rx)
}

fn next_rpc(rx: &mut UnboundedReceiver<Command>) -> (u64, String, Value) {
    match rx.try_recv().expect("expected RPC") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("unexpected command"),
    }
}

#[test]
fn subagent_list_skips_stale_snapshot_when_live_event_mutates_in_flight() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;
    let rev0 = c.chat.subagent_rev;

    c.refresh_subagents(view);
    let (rpc1, method, params) = next_rpc(&mut rx);
    assert_eq!(method, "subagent.list");
    assert_eq!(
        params,
        json!({"session_id": "sess-1", "profile": "default"})
    );
    assert_eq!(c.chat.subagent_rev, rev0);

    // Concurrent live event advances subagent_rev while rpc1 is still in flight.
    c.chat.receive(&json!({
        "type": "subagent.start",
        "payload": {"subagent_id": "live-1", "goal": "Fresh", "status": "running"}
    }));
    assert_eq!(c.chat.subagent_rev, rev0 + 1);
    c.chat.subagent_list_failures = 2;

    // Stale empty snapshot clears failure count but does NOT erase live-1.
    c.event(Event::Result {
        id: rpc1,
        result: Ok(json!({"subagents": []})),
    });
    assert_eq!(c.chat.subagent_list_failures, 0);
    assert_eq!(c.chat.subagents.len(), 1);
    assert_eq!(c.chat.subagents[0].id, "live-1");

    // No-op progress event for unknown subagent does not bump subagent_rev.
    let rev_after_start = c.chat.subagent_rev;
    c.chat.receive(&json!({
        "type": "subagent.progress",
        "payload": {"subagent_id": "ghost", "text": "ignored"}
    }));
    assert_eq!(c.chat.subagent_rev, rev_after_start);

    // Fresh snapshot with matching rev reconciles and advances rev.
    c.refresh_subagents(view);
    let (rpc2, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: rpc2,
        result: Ok(json!({
            "subagents": [
                {"subagent_id": "live-1", "goal": "Fresh", "status": "running"},
                {"subagent_id": "snap-2", "goal": "FromSnap", "status": "queued"}
            ]
        })),
    });
    assert_eq!(c.chat.subagents.len(), 2);
    assert!(c.chat.subagents.iter().any(|s| s.id == "snap-2"));
    assert_eq!(c.chat.subagent_rev, rev_after_start + 1);

    // Malformed reply without `subagents` array does not wipe the list.
    c.refresh_subagents(view);
    let (rpc3, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: rpc3,
        result: Ok(json!({})),
    });
    assert_eq!(c.chat.subagents.len(), 2);

    // Completing then pruning on message.start bumps subagent_rev and blocks stale reply.
    c.chat.receive(&json!({
        "type": "subagent.complete",
        "payload": {"subagent_id": "live-1", "status": "completed"}
    }));
    c.chat.receive(&json!({
        "type": "subagent.complete",
        "payload": {"subagent_id": "snap-2", "status": "completed"}
    }));
    let rev_done = c.chat.subagent_rev;
    c.refresh_subagents(view);
    let (rpc4, _, _) = next_rpc(&mut rx);
    c.chat
        .receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
    assert!(c.chat.subagents.is_empty());
    assert!(c.chat.subagent_rev > rev_done);
    c.event(Event::Result {
        id: rpc4,
        result: Ok(json!({
            "subagents": [{"subagent_id": "resurrect", "status": "running"}]
        })),
    });
    assert!(c.chat.subagents.is_empty());

    // Wrapping overflow safety.
    let mut max_rev = u64::MAX;
    assert_eq!(bump_subagent_rev(&mut max_rev), 0);
}

#[test]
fn subagent_steer_interrupt_tail_payloads_replies_and_dedup() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;

    // Blank subagent_id or blank steer text are rejected without sending.
    assert!(!c.steer_subagent(view, "", "hi"));
    assert!(!c.steer_subagent(view, "sa-1", "   \n\t "));
    assert!(!c.interrupt_subagent(view, "  "));
    assert!(!c.refresh_subagent_tail(view, ""));
    assert!(!c.steer_subagent(42_000, "sa-1", "hi"));
    assert!(rx.try_recv().is_err());

    // Steer trims whitespace, emits exact closed payload, marks Pending, blocks concurrent write.
    assert!(c.steer_subagent(view, " sa-1 ", "  focus on tests  "));
    assert!(!c.steer_subagent(view, "sa-1", "dup"));
    assert!(!c.interrupt_subagent(view, "sa-1"));
    // Tail is a read, so it is allowed alongside an in-flight steer and does not double-send.
    assert!(c.refresh_subagent_tail(view, "sa-1"));
    assert!(!c.refresh_subagent_tail(view, "sa-1"));

    let fb = c.chat.subagent_controls.feedback("sa-1").unwrap();
    assert_eq!(fb.kind, SubagentControlKind::Steer);
    assert_eq!(fb.status, SubagentControlStatus::Pending);
    assert!(fb.pending && !fb.failed);
    // In-flight steer protects the tab; a read-only tail alone does not.
    assert!(c.protected(&c.tabs[0]));

    let (steer_id, m1, p1) = next_rpc(&mut rx);
    assert_eq!(m1, "subagent.steer");
    assert_eq!(
        p1,
        json!({"session_id": "sess-1", "subagent_id": "sa-1", "text": "focus on tests", "profile": "default"})
    );
    let (tail_id, m2, p2) = next_rpc(&mut rx);
    assert_eq!(m2, "subagent.tail");
    assert_eq!(
        p2,
        json!({"session_id": "sess-1", "subagent_id": "sa-1", "profile": "default"})
    );

    // Mismatched subagent_id or foreign profile reply is ignored.
    c.event(Event::Result {
        id: steer_id,
        result: Ok(json!({"status": "queued", "subagent_id": "sa-1"})),
    });
    let fb = c.chat.subagent_controls.feedback("sa-1").unwrap();
    assert_eq!(fb.status, SubagentControlStatus::Queued);
    assert!(!fb.pending && !fb.failed);
    // Only tail remains in flight now, so tab is NOT protected.
    assert!(!c.protected(&c.tabs[0]));

    // Tail success stores content and marks truncated when gateway says true.
    c.event(Event::Result {
        id: tail_id,
        result: Ok(json!({
            "subagent_id": "sa-1",
            "available": true,
            "text": "line 1\nline 2",
            "truncated": true
        })),
    });
    assert_eq!(
        c.chat.subagent_controls.tail("sa-1"),
        Some(&SubagentTail {
            available: true,
            text: "line 1\nline 2".into(),
            truncated: true,
        })
    );

    // Steer rejected status -> failed feedback.
    assert!(c.steer_subagent(view, "sa-1", "again"));
    let (steer_rej, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: steer_rej,
        result: Ok(json!({"status": "rejected", "subagent_id": "sa-1"})),
    });
    let fb = c.chat.subagent_controls.feedback("sa-1").unwrap();
    assert_eq!(fb.status, SubagentControlStatus::Rejected);
    assert!(!fb.pending && fb.failed);

    // Interrupt found=true -> StopRequested; found=false -> Rejected.
    assert!(c.interrupt_subagent(view, "sa-1"));
    let (int_ok, mi, pi) = next_rpc(&mut rx);
    assert_eq!(mi, "subagent.interrupt");
    assert_eq!(
        pi,
        json!({"session_id": "sess-1", "subagent_id": "sa-1", "profile": "default"})
    );
    c.event(Event::Result {
        id: int_ok,
        result: Ok(json!({"found": true, "subagent_id": "sa-1"})),
    });
    let fb = c.chat.subagent_controls.feedback("sa-1").unwrap();
    assert_eq!(fb.kind, SubagentControlKind::Interrupt);
    assert_eq!(fb.status, SubagentControlStatus::StopRequested);
    assert!(!fb.pending && !fb.failed);

    assert!(c.interrupt_subagent(view, "sa-1"));
    let (int_miss, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: int_miss,
        result: Ok(json!({"found": false, "subagent_id": "sa-1"})),
    });
    assert!(c.chat.subagent_controls.feedback("sa-1").unwrap().failed);

    // RPC error on steer redacts token; RPC error on tail marks unavailable.
    assert!(c.steer_subagent(view, "sa-1", "oops"));
    let (steer_err, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: steer_err,
        result: Err("denied with secret-tok".into()),
    });
    let fb = c.chat.subagent_controls.feedback("sa-1").unwrap();
    assert!(fb.failed && fb.status == SubagentControlStatus::Rejected);
    let detail = fb.detail.as_deref().unwrap_or("");
    assert!(!detail.contains("secret-tok"), "leaked token: {detail}");

    // RPC error on tail preserves a previously available tail and records the redacted error.
    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let (tail_err, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: tail_err,
        result: Err("boom with secret-tok".into()),
    });
    assert_eq!(
        c.chat.subagent_controls.tail("sa-1"),
        Some(&SubagentTail {
            available: true,
            text: "line 1\nline 2".into(),
            truncated: true,
        })
    );
    let err_msg = c.chat.subagent_controls.tail_error("sa-1").unwrap();
    assert!(!err_msg.contains("secret-tok"), "leaked token: {err_msg}");
    assert!(err_msg.contains("boom"));

    // Successful tail reply (including backend available=false) clears the recorded RPC error.
    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let (tail_unavail, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: tail_unavail,
        result: Ok(json!({
            "subagent_id": "sa-1",
            "available": false,
            "text": "",
            "truncated": false
        })),
    });
    assert_eq!(
        c.chat.subagent_controls.tail("sa-1"),
        Some(&SubagentTail::default())
    );
    assert_eq!(c.chat.subagent_controls.tail_error("sa-1"), None);

    // Without a prior available tail, an RPC error records SubagentTail::default() plus error.
    assert!(c.refresh_subagent_tail(view, "sa-fresh"));
    let (fresh_err, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: fresh_err,
        result: Err("timeout".into()),
    });
    assert_eq!(
        c.chat.subagent_controls.tail("sa-fresh"),
        Some(&SubagentTail::default())
    );
    assert_eq!(
        c.chat.subagent_controls.tail_error("sa-fresh"),
        Some("timeout")
    );
}

#[test]
fn subagent_tail_utf8_truncation_preserves_scalar_boundaries() {
    assert_eq!(trailing_utf8_tail("abc", 3), ("abc", false));
    assert_eq!(trailing_utf8_tail("abcdef", 3), ("def", true));
    assert_eq!(trailing_utf8_tail("éé", 3), ("é", true));
    assert_eq!(trailing_utf8_tail("😀", 3), ("", true));
    assert_eq!(trailing_utf8_tail("a😀", 4), ("😀", true));
    assert_eq!(trailing_utf8_tail("a😀", 0), ("", true));

    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;
    assert!(c.refresh_subagent_tail(view, "sa-utf8"));
    let (tid, _, _) = next_rpc(&mut rx);
    // 1 byte prefix + 4097 four-byte emoji = 16_389 bytes; trailing 16_384 bytes is exact 4096 emoji.
    let big = format!("x{}", "😀".repeat(4097));
    assert!(big.len() > SUBAGENT_TAIL_MAX_BYTES);
    c.event(Event::Result {
        id: tid,
        result: Ok(json!({
            "subagent_id": "sa-utf8",
            "available": true,
            "text": big,
            "truncated": false
        })),
    });
    let tail = c.chat.subagent_controls.tail("sa-utf8").unwrap();
    assert!(tail.available && tail.truncated);
    assert_eq!(tail.text.len(), SUBAGENT_TAIL_MAX_BYTES);
    assert!(tail.text.starts_with('😀'));

    // Shift by 2 ASCII bytes so cut falls strictly inside a multi-byte char.
    assert!(c.refresh_subagent_tail(view, "sa-utf8"));
    let (tid2, _, _) = next_rpc(&mut rx);
    let shifted = format!("{}zz", "😀".repeat(4097));
    c.event(Event::Result {
        id: tid2,
        result: Ok(json!({
            "subagent_id": "sa-utf8",
            "available": true,
            "text": shifted,
            "truncated": false
        })),
    });
    let tail2 = c.chat.subagent_controls.tail("sa-utf8").unwrap();
    assert!(tail2.truncated && tail2.text.len() <= SUBAGENT_TAIL_MAX_BYTES);
    assert!(tail2.text.starts_with('😀') && tail2.text.ends_with("zz"));
}

#[test]
fn subagent_controls_enforce_strict_binding_slot_and_profile_isolation() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    let default_view = c.view_id;

    // Cross-profile tab on the same slot is never dispatched.
    c.tabs[0].profile = "lab".into();
    assert!(!c.steer_subagent(default_view, "sa-1", "nope"));
    assert!(rx.try_recv().is_err());
    c.tabs[0].profile = "default".into();

    // Open a secondary lab tab; bring it online, then keep default selected.
    assert!(c.new_agent_tab("lab"));
    let lab_view = c.view_id;
    let (lab_slot, mut lab_rx) = match rx.try_recv().unwrap() {
        Command::Fork { slot, commands } => (slot, commands),
        _ => panic!("expected fork"),
    };
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connected),
    });
    while lab_rx.try_recv().is_ok() {}
    let lab_ix = c.index_of(lab_view).unwrap();
    c.tabs[lab_ix].chat.id = "lab-sess".into();
    c.tabs[lab_ix].binding = 3;
    c.select(0); // active gateway is now online `default`.

    // While `default` stays selected, lab controls route ONLY to lab_rx.
    assert!(c.steer_subagent(lab_view, "sa-lab", "hello lab"));
    assert!(rx.try_recv().is_err(), "must not fall back to active slot");
    let (lab_rpc, method, params) = next_rpc(&mut lab_rx);
    assert_eq!(method, "subagent.steer");
    assert_eq!(params["profile"], "lab");
    assert_eq!(params["session_id"], "lab-sess");

    // Stale binding rejects late reply without modifying the tab.
    c.tabs[lab_ix].binding = 4;
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Result {
            id: lab_rpc,
            result: Ok(json!({"status": "queued", "subagent_id": "sa-lab"})),
        }),
    });
    assert!(
        c.tabs[lab_ix]
            .chat
            .subagent_controls
            .feedback("sa-lab")
            .unwrap()
            .pending
    );

    // Disconnecting lab clears pending feedback and tails only for lab's slot.
    assert!(c.refresh_subagent_tail(default_view, "sa-def"));
    let (def_tail, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: def_tail,
        result: Ok(
            json!({"subagent_id": "sa-def", "available": true, "text": "ok", "truncated": false}),
        ),
    });
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Disconnected("drop".into())),
    });
    assert!(c.tabs[lab_ix].chat.subagent_controls.feedback.is_empty());
    assert!(
        c.tabs[0]
            .chat
            .subagent_controls
            .tail("sa-def")
            .is_some_and(|t| t.text == "ok")
    );
    // While lab is now offline and default is online, lab controls must never fall back to default.
    assert!(!c.steer_subagent(lab_view, "sa-lab", "must not leak"));
    assert!(!c.interrupt_subagent(lab_view, "sa-lab"));
    assert!(!c.refresh_subagent_tail(lab_view, "sa-lab"));
    assert!(rx.try_recv().is_err());
    assert!(lab_rx.try_recv().is_err());
}

#[test]
fn subagent_control_rejects_foreign_profile_and_session_replies() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;

    assert!(c.steer_subagent(view, "sa-1", "go"));
    let (id1, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: id1,
        result: Ok(json!({"profile": "other", "status": "queued", "subagent_id": "sa-1"})),
    });
    assert!(c.chat.subagent_controls.feedback("sa-1").unwrap().pending);

    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let (id2, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({"session_id": "other-sess", "subagent_id": "sa-1", "available": true, "text": "bad"})),
    });
    assert!(c.chat.subagent_controls.tail("sa-1").is_none());

    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let (id3, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: id3,
        result: Ok(json!({"subagent_id": "wrong-child", "available": true, "text": "bad"})),
    });
    assert!(c.chat.subagent_controls.tail("sa-1").is_none());

    // Foreign session_id on subagent.list reply is ignored.
    c.refresh_subagents(view);
    let (id4, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: id4,
        result: Ok(json!({"session_id": "other-sess", "subagents": [{"subagent_id": "bad", "status": "running"}]})),
    });
    assert!(c.chat.subagents.is_empty());
}

#[test]
fn chat_wait_accessors_track_turn_started_compacting_and_drafting_tool() {
    let mut chat = Chat::default();
    assert!(chat.turn_started().is_none());
    assert!(!chat.compacting());
    assert!(chat.drafting_tool().is_none());

    // begin sets turn_started.
    let before = Instant::now();
    chat.begin("hello".into(), "sub-1".into());
    let started = chat.turn_started().expect("turn_started set");
    assert!(started >= before);

    // status.update toggles compacting.
    chat.receive(&json!({"type": "status.update", "payload": {"kind": "compacting"}}));
    assert!(chat.compacting());
    chat.receive(&json!({"type": "status.update", "payload": {"kind": "compacted"}}));
    assert!(!chat.compacting());

    // tool.generating stores name + timestamp; same tool keeps original timestamp.
    chat.receive(&json!({"type": "tool.generating", "payload": {"name": "write_file"}}));
    let (name1, t1) = chat.drafting_tool().expect("drafting write_file");
    assert_eq!(name1, "write_file");
    chat.receive(&json!({"type": "tool.generating", "payload": {"name": "write_file"}}));
    let (name2, t2) = chat.drafting_tool().expect("still write_file");
    assert_eq!((name2, t2), ("write_file", t1));

    // Different tool replaces name and updates timestamp.
    chat.receive(&json!({"type": "tool.generating", "payload": {"name": "patch"}}));
    let (name3, t3) = chat.drafting_tool().expect("drafting patch");
    assert_eq!(name3, "patch");
    assert!(t3 >= t1);

    // Empty name clears drafting_tool.
    chat.receive(&json!({"type": "tool.generating", "payload": {"name": "  "}}));
    assert!(chat.drafting_tool().is_none());

    // Cleared on tool.start, message.delta, and message.complete (plus turn_started on complete).
    for event in [
        json!({"type": "tool.start", "payload": {"tool_id": "t1", "name": "patch"}}),
        json!({"type": "message.delta", "payload": {"text": "hi"}}),
        json!({"type": "message.complete", "payload": {"admission_id": "a1", "text": "hi"}}),
    ] {
        chat.receive(&json!({"type": "tool.generating", "payload": {"name": "read_file"}}));
        assert!(chat.drafting_tool().is_some());
        chat.receive(&event);
        assert!(chat.drafting_tool().is_none(), "not cleared by {event}");
    }
    assert!(chat.turn_started().is_none());
}

#[test]
fn open_session_in_place_preserves_tab_with_pending_subagent_mutation() {
    for is_steer in [true, false] {
        let (mut c, mut rx) = online_attached("default", "sess-1");
        c.chat.subscription = "sub-1".into();
        let view = c.view_id;
        if is_steer {
            assert!(c.steer_subagent(view, "sa-1", "hold"));
        } else {
            assert!(c.interrupt_subagent(view, "sa-1"));
        }
        let _ = next_rpc(&mut rx);

        c.open_session_in_place("sess-2");
        assert_eq!(c.tabs.len(), 2, "must not replace tab (steer={is_steer})");
        assert_eq!(c.tabs[0].chat.id, "sess-1");
        assert!(
            c.tabs[0]
                .chat
                .subagent_controls
                .feedback("sa-1")
                .is_some_and(|f| f.pending)
        );
        assert_eq!(c.tabs[1].chat.stored, "sess-2");
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, .. } = cmd {
                assert_ne!(method, "session.detach");
            }
        }
    }

    // Read-only tail does not block in-place replacement.
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;
    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let _ = next_rpc(&mut rx);
    c.open_session_in_place("sess-2");
    assert_eq!(c.tabs.len(), 1);
    assert_eq!(c.tabs[0].chat.stored, "sess-2");
}

fn seed_pending_subagent_and_drafting(c: &mut Client, rx: &mut UnboundedReceiver<Command>) {
    let view = c.view_id;
    assert!(c.steer_subagent(view, "sa-done", "finished"));
    let (done_id, _, _) = next_rpc(rx);
    c.event(Event::Result {
        id: done_id,
        result: Ok(json!({"status": "queued", "subagent_id": "sa-done"})),
    });
    assert!(c.refresh_subagent_tail(view, "sa-tail"));
    let (tail_id, _, _) = next_rpc(rx);
    c.event(Event::Result {
        id: tail_id,
        result: Ok(
            json!({"subagent_id": "sa-tail", "available": true, "text": "out", "truncated": false}),
        ),
    });
    assert!(c.steer_subagent(view, "sa-pend", "waiting"));
    let _ = next_rpc(rx);
    c.chat
        .receive(&json!({"type": "tool.generating", "payload": {"name": "patch"}}));
    assert!(
        c.chat
            .subagent_controls
            .feedback("sa-pend")
            .unwrap()
            .pending
    );
    assert!(c.chat.subagent_controls.tail("sa-tail").is_some());
    assert!(c.chat.drafting_tool().is_some());
}

#[test]
fn refresh_restore_and_shelve_clear_pending_subagent_controls_and_drafting_tool() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    seed_pending_subagent_and_drafting(&mut c, &mut rx);
    c.refresh_chat();
    assert!(c.chat.subagent_controls.feedback("sa-pend").is_none());
    assert_eq!(
        c.chat.subagent_controls.feedback("sa-done").unwrap().status,
        SubagentControlStatus::Queued
    );
    assert!(c.chat.subagent_controls.tail("sa-tail").is_none());
    assert!(c.chat.drafting_tool().is_none());

    // Non-empty epoch ensures restore_chat runs its own replay path instead of refresh_chat.
    let (mut c, mut rx) = online_attached("default", "sess-1");
    c.chat.epoch = "ep-1".into();
    seed_pending_subagent_and_drafting(&mut c, &mut rx);
    c.restore_chat();
    let (_, method, _) = next_rpc(&mut rx);
    assert_eq!(method, "session.events.since");
    assert!(c.chat.subagent_controls.feedback("sa-pend").is_none());
    assert_eq!(
        c.chat.subagent_controls.feedback("sa-done").unwrap().status,
        SubagentControlStatus::Queued
    );
    assert!(c.chat.subagent_controls.tail("sa-tail").is_none());
    assert!(c.chat.drafting_tool().is_none());

    let (mut c, mut rx) = online_attached("default", "sess-1");
    seed_pending_subagent_and_drafting(&mut c, &mut rx);
    let shelf = c.shelve();
    let saved = &shelf.tabs()[0].chat;
    assert!(saved.subagent_controls.feedback("sa-pend").is_none());
    assert_eq!(
        saved.subagent_controls.feedback("sa-done").unwrap().status,
        SubagentControlStatus::Queued
    );
    assert!(saved.subagent_controls.tail("sa-tail").is_none());
    assert!(saved.drafting_tool().is_none());
}

#[test]
fn chat_drafting_tool_clears_on_message_interim_and_reasoning_available() {
    let mut chat = Chat::default();
    for event in [
        json!({"type": "message.interim", "payload": {"text": "working"}}),
        json!({"type": "reasoning.available", "payload": {}}),
    ] {
        chat.receive(&json!({"type": "tool.generating", "payload": {"name": "patch"}}));
        assert!(chat.drafting_tool().is_some());
        chat.receive(&event);
        assert!(chat.drafting_tool().is_none(), "not cleared by {event}");
    }
}

#[test]
fn subagent_controls_reject_retry_disconnected_and_read_only_mail() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let view = c.view_id;

    // Retrying rejects all control RPCs (read and write).
    c.retry = true;
    assert!(!c.steer_subagent(view, "sa-1", "hi"));
    assert!(!c.interrupt_subagent(view, "sa-1"));
    assert!(!c.refresh_subagent_tail(view, "sa-1"));
    assert!(rx.try_recv().is_err());
    assert!(c.chat.subagent_controls.feedback.is_empty());
    c.retry = false;

    // Read-only mail rejects steer/interrupt while allowing read-only tail.
    c.mail.version = 1;
    c.mail.items.push(crate::core::mail::Run {
        session_id: "sess-1".into(),
        job_name: String::new(),
        preview: String::new(),
        delivered_at: 0.0,
        running: true,
        unread: false,
    });
    assert!(c.open_mail(1, "sess-1") && c.mail.read_only(&c));
    assert!(!c.opening_tab(view));
    while rx.try_recv().is_ok() {}
    assert!(!c.steer_subagent(view, "sa-1", "hi"));
    assert!(!c.interrupt_subagent(view, "sa-1"));
    assert!(rx.try_recv().is_err());
    assert!(c.chat.subagent_controls.feedback.is_empty());
    assert!(c.refresh_subagent_tail(view, "sa-1"));
    let (_, method, _) = next_rpc(&mut rx);
    assert_eq!(method, "subagent.tail");

    // Disconnected rejects all control RPCs.
    c.event(Event::Disconnected("drop".into()));
    assert!(!c.steer_subagent(view, "sa-2", "hi"));
    assert!(!c.interrupt_subagent(view, "sa-2"));
    assert!(!c.refresh_subagent_tail(view, "sa-2"));
    assert!(rx.try_recv().is_err());
}

fn push_snap(c: &mut Client, rx: &mut UnboundedReceiver<Command>, subagents: Value) {
    c.refresh_subagents(c.view_id);
    let (id, _, _) = next_rpc(rx);
    let result = Ok(json!({"subagents": subagents}));
    c.event(Event::Result { id, result });
}

#[test]
fn subagent_list_captures_detail_side_table_and_record_detail_event_preserves_kinds() {
    use SubagentStreamKind as K;

    let (mut c, mut rx) = online_attached("default", "sess-1");
    let snap = json!([{"subagent_id": "sa-1", "goal": "Inspect repo", "status": "running", "model": "gemini-9-sample-m-dev", "tool_count": 216, "last_tool": "read_file", "started_at": 100}]);
    push_snap(&mut c, &mut rx, snap);
    let ctl = &mut c.chat.subagent_controls;
    let d = &ctl.details["sa-1"];
    assert!(d.tool_count == Some(216) && d.updated_at_ms == 100_000 && d.stream.len() == 1);
    assert!(d.stream[0].kind == K::Tool && d.stream[0].text == "Read File");

    // Live events populate typed stream entries, tokens, and files; consecutive dups dedup.
    let evs = json!([
        {"subagent_id": "sa-1", "tool_name": "search_files", "tool_preview": "redact.rs", "error": true},
        {"subagent_id": "sa-1", "text": "thinking..."},
        {"subagent_id": "sa-1", "text": "[set 4] search_files", "input_tokens": 1200, "output_tokens": 300, "files_read": ["a.rs"], "files_written": ["b.rs"]},
        {"subagent_id": "sa-1", "text": "[set 4] search_files"}
    ]);
    ctl.record_detail_event(&evs[0], "subagent.tool");
    ctl.record_detail_event(&evs[1], "subagent.thinking");
    ctl.record_detail_event(&evs[2], "subagent.progress");
    ctl.record_detail_event(&evs[3], "subagent.progress");
    let d = &ctl.details["sa-1"];
    assert_eq!((d.input_tokens, d.output_tokens), (Some(1200), Some(300)));
    assert!(d.files_read == ["a.rs"] && d.files_written == ["b.rs"] && d.stream.len() == 4);
    assert!(d.stream[1].kind == K::Tool && d.stream[1].is_error);
    assert!(d.stream[2].kind == K::Thinking && d.stream[3].kind == K::Progress);

    // clear() removes details and tail_errors alongside feedback and tails.
    ctl.tail_errors.insert("sa-1".into(), "err".into());
    ctl.clear();
    assert!(ctl.details.is_empty() && ctl.tail_errors.is_empty());
}

#[test]
fn subagent_snapshot_retains_max_details_and_caps_inputs() {
    let (mut c, mut rx) = online_attached("default", "sess-1");
    let row = |id: &str, n: usize| json!({"subagent_id": id, "status": "running", "tool_count": n});
    let mut children: Vec<_> = (0..MAX_SUBAGENTS)
        .map(|i| row(&format!("sa-{i}"), i + 1))
        .collect();
    children.extend([row("sa-0", 99_999), row("sa-over", 7)]);
    push_snap(&mut c, &mut rx, Value::Array(children));
    assert_eq!(c.chat.subagents.len(), MAX_SUBAGENTS);
    assert_eq!(c.chat.subagent_controls.details.len(), MAX_SUBAGENTS);
    let tc = |id, s: &SubagentControlsState| s.detail(id).and_then(|d| d.tool_count);
    let s = &c.chat.subagent_controls;
    assert_eq!((tc("sa-0", s), tc("sa-256", s)), (Some(1), Some(257)));
    assert_eq!((tc("sa-999", s), tc("sa-over", s)), (Some(1_000), None));

    // Direct call also caps the subagents index slice to MAX_SUBAGENTS.
    let mut rows = c.chat.subagents.clone();
    rows.push(rows[0].clone());
    rows[MAX_SUBAGENTS].id = "sa-over".into();
    let mut ctl = SubagentControlsState::default();
    let one = [row("sa-over", 9)];
    ctl.record_list_snapshot(&one, &rows, &std::collections::HashSet::new());
    assert_eq!(ctl.detail("sa-over"), None);

    // Terminal row retains its prior detail without overwriting; vanished live rows are pruned.
    let done = json!({"type": "subagent.complete", "payload": {"subagent_id": "sa-0", "status": "completed"}});
    c.chat.receive(&done);
    let snap2 = json!([{"subagent_id": "sa-0", "tool_count": 888}, row("sa-1", 55)]);
    push_snap(&mut c, &mut rx, snap2);
    let s = &c.chat.subagent_controls;
    assert_eq!(s.details.len(), 2);
    assert_eq!((tc("sa-0", s), tc("sa-1", s)), (Some(1), Some(55)));
}

#[test]
fn subagent_detail_cap_is_independent_of_tail_and_error_caps() {
    let mut ctl = SubagentControlsState::default();
    for i in 0..=MAX_SUBAGENTS {
        let p = json!({"subagent_id": format!("ev-{i}"), "tool_count": i});
        ctl.record_detail_event(&p, "subagent.progress");
        assert!(i != 256 || ctl.details.len() == 257);
    }
    assert_eq!(ctl.details.len(), MAX_SUBAGENTS);
    for i in 0..300 {
        ctl.insert_tail(format!("t-{i}"), SubagentTail::default());
        ctl.record_tail_error(format!("e-{i}"), "err".into());
    }
    assert_eq!((ctl.tails.len(), ctl.tail_errors.len()), (256, 256));
    assert_eq!(ctl.details.len(), MAX_SUBAGENTS);
}
