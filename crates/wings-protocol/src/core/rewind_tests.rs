use super::*;
use crate::api::{Command, Connection, Event};
use tokio::sync::mpsc;

fn online_client(messages: Value) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv(); // Connect
    client.event(Event::Connecting("wss://example.test/api/ws".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    client.install_snapshot(
        &json!({
            "session_id": "sess-1",
            "stored_session_id": "sess-1",
            "subscription_id": "sub-1",
            "execution_generation": 2,
            "messages": messages,
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (client, rx)
}

#[test]
fn edit_message_sends_canonical_rewind_mutate_then_submit_and_interrupts_when_busy() {
    let (mut client, mut rx) = online_client(json!([
        {"role": "user", "text": "First prompt", "row_id": 10},
        {"role": "assistant", "text": "First reply", "row_id": 11},
        {"role": "user", "text": "Second prompt", "row_id": 12},
        {"role": "assistant", "text": "Second reply", "row_id": 13},
    ]));
    let view_id = client.view_id;
    assert!(client.has_later_user_turns(view_id, 0));
    assert!(!client.has_later_user_turns(view_id, 2));

    // Edit latest user turn while idle -> session.mutate(rewind), then plain prompt.submit.
    client.edit_message(view_id, 2, "Second edited".into(), false);
    let mutate_id = match rx.try_recv().expect("expected session.mutate rewind") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["session_id"], "sess-1");
            assert_eq!(params["operation"], "rewind");
            assert_eq!(params["expected_revision"], 0);
            assert_eq!(params["expected_generation"], 2);
            assert_eq!(params["payload"], json!({"target_message_id": 12}));
            assert!(params["request_id"].is_string());
            id
        }
        _ => panic!("expected Rpc"),
    };
    assert_eq!(client.chat.rows.len(), 3);
    assert_eq!(client.chat.rows[2].text, "Second edited");

    client.event(Event::Result {
        id: mutate_id,
        result: Ok(json!({"session_id": "sess-1", "operation": "rewind", "revision": 1})),
    });
    assert_eq!(client.chat.revision, 1);
    match rx.try_recv().expect("expected plain prompt.submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["session_id"], "sess-1");
            assert_eq!(params["text"], "Second edited");
            assert!(params["submission_id"].is_string());
            for legacy in [
                "confirm_truncate",
                "truncate_before_row_id",
                "truncate_before_user_ordinal",
                "confirm_empty_truncate",
                "confirm_deep_truncate",
                "rebind_survivor_row_ids",
            ] {
                assert!(params.get(legacy).is_none(), "unexpected {legacy}");
            }
        }
        _ => panic!("expected Rpc"),
    }

    // Now chat is busy; edit an older turn -> interrupt, then rewind mutate, then plain submit.
    assert!(client.chat.busy);
    client.edit_message(view_id, 0, "First edited".into(), true);
    let (interrupt_id, method, params) = match rx.try_recv().expect("expected interrupt") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected Rpc"),
    };
    assert_eq!(method, "session.interrupt");
    assert_eq!(params["session_id"], "sess-1");

    // Complete the interrupt RPC -> triggers canonical session.mutate(rewind).
    client.event(Event::Result {
        id: interrupt_id,
        result: Ok(json!({"execution_generation": 3, "revision": 2})),
    });
    let mutate_id = match rx
        .try_recv()
        .expect("expected rewind mutate after interrupt")
    {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["operation"], "rewind");
            assert_eq!(params["expected_revision"], 2);
            assert_eq!(params["expected_generation"], 3);
            assert_eq!(params["payload"], json!({"target_message_id": 10}));
            id
        }
        _ => panic!("expected Rpc"),
    };
    client.event(Event::Result {
        id: mutate_id,
        result: Ok(json!({"session_id": "sess-1", "operation": "rewind", "revision": 3})),
    });
    match rx
        .try_recv()
        .expect("expected plain prompt.submit after rewind")
    {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["text"], "First edited");
            assert!(params.get("confirm_truncate").is_none());
            assert!(params.get("truncate_before_row_id").is_none());
            assert!(params.get("confirm_deep_truncate").is_none());
        }
        _ => panic!("expected Rpc"),
    }
    assert_eq!(client.chat.rows.len(), 1);
    assert_eq!(client.chat.rows[0].text, "First edited");
}

#[test]
fn regenerate_and_branch_send_expected_rpcs() {
    let (mut client, mut rx) = online_client(json!([
        {"role": "user", "text": "Hello", "row_id": 20, "created_at": 1700000000},
        {"role": "assistant", "text": "World", "row_id": 21, "created_at": 1700000001, "completed_at": 1700000005}
    ]));
    let view_id = client.view_id;
    assert_eq!(client.chat.rows[1].duration_ms, Some(4000));

    // Branch from assistant message at index 1 -> canonical session.mutate operation="branch".
    client.branch_from_message(view_id, 1);
    match rx.try_recv().expect("expected session.mutate branch") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["operation"], "branch");
            assert!(params["payload"].get("count").is_none());
            assert_eq!(params["payload"]["through_message_id"], 21);
        }
        _ => panic!("expected Rpc"),
    }

    // Regenerate assistant turn at index 1 -> session.mutate(rewind) then plain prompt.submit.
    client.regenerate_turn(view_id, 1, false);
    let rewind_id = match rx.try_recv().expect("expected regenerate session.mutate") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["operation"], "rewind");
            assert_eq!(params["payload"], json!({"target_message_id": 20}));
            id
        }
        _ => panic!("expected Rpc"),
    };
    client.event(Event::Result {
        id: rewind_id,
        result: Ok(json!({"session_id": "sess-1", "operation": "rewind", "revision": 1})),
    });
    match rx.try_recv().expect("expected regenerate prompt.submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["text"], "Hello");
            assert!(params.get("confirm_truncate").is_none());
            assert!(params.get("truncate_before_row_id").is_none());
            assert!(params.get("confirm_empty_truncate").is_none());
        }
        _ => panic!("expected Rpc"),
    }

    // Display prefs reads display.{timestamps,tool_progress} via a single config.get(full).
    let cfg =
        |ts: Value, tp: Value| json!({"config":{"display":{"timestamps":ts,"tool_progress":tp}}});
    let mut chk = |payload: Value, want_ts: bool, want_tp: bool| {
        client.refresh_display_prefs();
        let Command::Rpc { id, method, params } = rx.try_recv().expect("expected full config.get")
        else {
            panic!("expected Rpc");
        };
        assert_eq!((&*method, &params["key"]), ("config.get", &json!("full")));
        assert!(rx.try_recv().is_err());
        let result = Ok(payload);
        client.event(Event::Result { id, result });
        let got = (client.display_timestamps, client.show_tool_activity);
        assert_eq!(got, (want_ts, want_tp));
    };
    chk(cfg(json!(true), json!("off")), true, false);
    chk(cfg(json!("true"), json!("on")), true, true);
    chk(
        json!({"value":{"display":{"timestamps":1,"tool_progress":" OFF "}}}),
        true,
        false,
    );
    chk(
        json!({"display":{"timestamps":false,"tool_progress":true}}),
        false,
        true,
    );
    chk(cfg(json!(false), json!(false)), false, false);
    chk(cfg(json!(true), json!("false")), true, true);
    chk(
        json!({"config":{"display":{"tool_progress":"all"}}}),
        false,
        true,
    );
    chk(cfg(json!(true), json!(false)), true, false);

    // Foreign profile, empty payload, and errors (4001) leave prefs and error banner intact.
    client.error.clear();
    for res in [
        Ok(
            json!({"profile":"other","config":{"display":{"timestamps":false,"tool_progress":true}}}),
        ),
        Ok(json!({})),
        Err("4001 invalid_params".into()),
    ] {
        client.refresh_display_prefs();
        let Command::Rpc { id, .. } = rx.try_recv().expect("expected full config.get") else {
            panic!("expected Rpc");
        };
        client.event(Event::Result { id, result: res });
    }
    assert!(client.error.is_empty());
    assert!(client.display_timestamps);
    assert!(!client.show_tool_activity);
}

#[test]
fn branch_receipt_opens_branched_session_id_and_guards_unsaved_rows() {
    let (mut client, mut rx) = online_client(json!([
        {"role": "user", "text": "Hello", "row_id": 20},
        {"role": "assistant", "text": "World"},
        {"role": "user", "text": "Tail"}
    ]));
    let view_id = client.view_id;
    // Mid-transcript row without durable id is refused rather than copying the whole chat.
    client.branch_from_message(view_id, 1);
    assert!(rx.try_recv().is_err());
    assert!(!client.error.is_empty());

    // Idle trailing row without durable id branches the whole transcript (`{}`).
    client.branch_from_message(view_id, 2);
    let branch_id = match rx.try_recv().expect("branch rpc") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["operation"], "branch");
            assert_eq!(params["payload"], json!({}));
            id
        }
        _ => panic!("expected Rpc"),
    };
    // Canonical receipt carries parent in `session_id` and child in `branched_session_id`.
    client.event(Event::Result {
        id: branch_id,
        result: Ok(json!({
            "session_id": "sess-1",
            "operation": "branch",
            "revision": 3,
            "execution_generation": 2,
            "branched_session_id": "child-99",
            "copied_messages": 3,
        })),
    });
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 1);
    assert_eq!(client.tabs[0].chat.revision, 3);
    assert_eq!(client.tabs[0].chat.stored, "sess-1");
    assert_eq!(client.tabs[1].chat.stored, "child-99");
    assert!(client.tabs[1].owns_session("child-99"));
    let mut resumed_child = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.resume"
            && params["session_id"] == "child-99"
        {
            resumed_child = true;
        }
    }
    assert!(resumed_child, "expected session.resume for child-99");

    // Re-delivering branch receipt for an already-open child does not spawn a third tab.
    client.branch_receipt(&json!({"operation": "branch", "branched_session_id": "child-99"}));
    assert_eq!(client.tabs.len(), 2);
    // Whitespace child id fails without opening a tab.
    client.branch_receipt(&json!({"operation": "branch", "branched_session_id": "   "}));
    assert_eq!(client.tabs.len(), 2);
    assert!(!client.error.is_empty());
}

fn pending_rewind(stage: RewindStage, binding: u64, text: &str) -> PendingRewind {
    PendingRewind {
        stage,
        binding,
        session: "sess-1".into(),
        request_id: "req".into(),
        target_message_id: 12,
        prefix_len: 2,
        text: text.into(),
        submission: "sub-a".into(),
        files: None,
        edited: true,
    }
}

#[test]
fn rewind_guards_overflow_overlap_stale_failure_and_foreign_receipt() {
    let (mut client, mut rx) = online_client(json!([
        {"role": "user", "text": "First", "row_id": 10},
        {"role": "assistant", "text": "Reply", "row_id": 11},
        {"role": "user", "text": "Second", "row_id": 12},
    ]));
    let view = client.view_id;
    assert!(!client.has_later_user_turns(view, usize::MAX));

    // Overlapping rewind while mutate is in flight is ignored.
    client.edit_message(view, 2, "Edited".into(), false);
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.mutate"));
    client.edit_message(view, 0, "Earlier".into(), false);
    assert!(rx.try_recv().is_err());
    assert_eq!(client.chat.rows.len(), 3);

    // Wrong-operation mutate receipt and foreign interrupt receipt are ignored.
    let binding = client.binding;
    let mk = |stage| pending_rewind(stage, binding, "Edited");
    client.rewind_receipt(
        mk(RewindStage::Interrupt),
        &json!({"ref": {"session_id": "other"}}),
    );
    client.rewind_receipt(
        mk(RewindStage::Mutate),
        &json!({"session_id": "sess-1", "operation": "branch"}),
    );
    assert!(rx.try_recv().is_err());

    // Stale rewind_failed after session switch does not touch draft/error or resume.
    client.chat.id = "sess-2".into();
    client.draft = "keep".into();
    client.error.clear();
    client.rewind_failed(mk(RewindStage::Mutate), "stale");
    assert_eq!(client.draft, "keep");
    assert!(client.error.is_empty());
    assert!(rx.try_recv().is_err());

    // Out-of-bounds active_user on matching session does not panic.
    client.chat.id = "sess-1".into();
    client.chat.submission = "sub-a".into();
    client.chat.active_user = Some(99);
    client.chat.busy = true;
    client.draft.clear();
    client.rewind_failed(mk(RewindStage::Mutate), "conflict");
    assert!(!client.chat.busy);
    assert_eq!(client.draft, "Edited");
}

#[test]
fn abort_rewind_guards_empty_tabs_and_oob_cursors() {
    let mk = || pending_rewind(RewindStage::Mutate, 0, "edited");
    for (keep, sel, route) in Client::oob_tab_cases() {
        let (mut c, mut rx) = online_client(json!([]));
        c.tabs.truncate(keep);
        (c.selected, c.routing) = (sel, route);
        c.abort_rewind(mk(), "boom", true);
        let clean = c
            .tabs
            .first()
            .is_none_or(|t| t.draft.is_empty() && t.error.is_empty());
        assert!(rx.try_recv().is_err() && clean);
        if keep == 0 {
            assert!(!c.has_later_user_turns(0, 0));
        }
    }
    // Valid routing cursor with OOB selected still aborts the routed tab cleanly.
    let (mut c, mut rx) = online_client(json!([]));
    (c.selected, c.routing) = (99, Some(0));
    c.abort_rewind(mk(), "boom", false);
    assert!(rx.try_recv().is_err());
    assert_eq!(c.tabs[0].draft, "edited");
    assert!(c.tabs[0].error.contains("boom"));
}

// Background-slot branch, empty-row regenerate, and closed-channel/binding
// rewind tests live in `core::commands_events_tests` to keep this file <= 800 LOC.

#[test]
fn background_result_turn_boundaries_block_cross_turn_regenerate_and_mark_later_turns() {
    let (mut c, mut rx) = online_client(json!([
        {"role": "user", "text": "Old prompt", "row_id": 10},
        {"role": "assistant", "text": "Old reply", "row_id": 11},
        {
            "role": "user",
            "text": "Process done",
            "row_id": 12,
            "display_kind": "process_complete",
            "display_metadata": {"label": "Process done"}
        },
        {"role": "assistant", "text": "Notice reply", "row_id": 13},
        {"role": "user", "text": "Next prompt", "row_id": 14},
        {"role": "assistant", "text": "Next reply", "row_id": 15}
    ]));
    let view = c.view_id;
    assert_eq!(c.chat.rows[2].role, "system");
    assert!(Chat::is_turn_start(&c.chat.rows[2]));

    // Regenerating the background result's own reply must NOT rewind past it to "Old prompt".
    c.regenerate_turn(view, 3, false);
    assert!(
        rx.try_recv().is_err(),
        "regenerate_turn must not cross a background delivery to an earlier user prompt"
    );

    // Regenerating the reply to the subsequent user prompt still targets "Next prompt" (row 14).
    c.regenerate_turn(view, 5, false);
    match rx.try_recv().expect("regenerate next user turn") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["payload"], json!({"target_message_id": 14}));
        }
        _ => panic!("expected Rpc"),
    }

    // Only a background delivery after row 0/1 still counts as a later turn for deep-cut checks.
    let (mut c2, mut rx2) = online_client(json!([
        {"role": "user", "text": "Old prompt", "row_id": 20},
        {"role": "assistant", "text": "Old reply", "row_id": 21},
        {
            "role": "user",
            "text": "Task done",
            "row_id": 22,
            "display_kind": "async_delegation_complete"
        }
    ]));
    let v2 = c2.view_id;
    assert!(
        c2.has_later_user_turns(v2, 0),
        "a later background delivery must count as a later turn"
    );
    // An error with tools_may_have_run inside the background delivery's turn must not block
    // regenerating the earlier user prompt's own reply.
    let err_idx = c2.chat.push("error", "failed".into());
    c2.chat.rows[err_idx].error_card = Some(ErrorCardData {
        error: "failed".into(),
        surface: Some(error_surface::ErrorSurface {
            tools_may_have_run: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(
        !c2.chat.retry_is_unsafe(0),
        "later background-turn tools_may_have_run must not block earlier user turn"
    );
    c2.regenerate_turn(v2, 1, false);
    match rx2.try_recv().expect("regenerate earlier user turn") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "session.mutate");
            assert_eq!(params["payload"], json!({"target_message_id": 20}));
        }
        _ => panic!("expected Rpc"),
    }
}
