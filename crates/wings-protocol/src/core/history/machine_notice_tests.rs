use super::super::tests::{next_resume, online_client, pump_history, rest_page, spawn_history};
use super::*;

fn hydrate_rest(sid: &str, rows: Value) -> Client {
    let (mut c, mut rx) = online_client("default");
    let count = rows.as_array().map_or(0, Vec::len);
    let server = spawn_history(
        &mut c,
        vec![(200, rest_page(sid, "default", rows, None).to_string())],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": count,
            "running": false,
            "replay_epoch": "ep-mn",
            "last_sequence": 1,
            "subscription_id": "sub-mn"
        })),
    });
    pump_history(&mut c);
    server.join().unwrap();
    assert!(c.error.is_empty(), "unexpected error: {}", c.error);
    c
}

#[test]
fn official_display_kinds_and_hidden_or_model_only_rows() {
    let batch = concat!(
        "[ASYNC DELEGATION BATCH COMPLETE — deleg_1]\nPrivate preamble\n\n",
        "--- ✓ TASK 1/2: goal a  (status=completed, 3s) ---\n# Result A\n",
        "Full live transcript (complete tool/assistant trace): /srv/t1.jsonl\n\n",
        "--- ⚠ TASK 2/2: goal b\ncontinued  (status=completed) ---\nResult B"
    );
    let cron = concat!(
        "[ASYNC DELEGATION COMPLETE — probe]\nPreamble\n--- RESULT ---\n",
        "Cron job 'probe' finished.\n--- JOB OUTPUT ---\nCron body"
    );
    let malformed = "[ASYNC DELEGATION COMPLETE — bad]\nNo result separator here";
    let c = hydrate_rest(
        "s-kinds",
        json!([
            {"id": 1, "role": "user", "content": batch, "display_kind": "async_delegation_complete",
             "display_metadata": {"display_text": "Subagent Tasks Completed: audit (2 tasks)", "task_count": 2}},
            {"id": 2, "role": "user", "content": cron, "display_kind": "async_delegation_complete",
             "display_metadata": "{\"task_count\":1}"},
            {"id": 3, "role": "user", "content": "raw body", "display_kind": "async_delegation_complete",
             "display_metadata": {"task_count": 3}},
            {"id": 4, "role": "user", "content": "", "display_kind": "async_delegation_complete"},
            {"id": 5, "role": "user", "content": malformed, "display_kind": "async_delegation_complete",
             "display_metadata": {"task_count": 1}},
            {"id": 6, "role": "user", "content": "[IMPORTANT: Background process p1 completed normally (exit code 0).\nCommand: echo hi\nOutput:\nhi]",
             "display_kind": "process_complete", "display_metadata": {"display_text": "Background Process Finished: echo hi"}},
            {"id": 7, "role": "user", "content": "plain proc", "display_kind": "process_complete"},
            {"id": 8, "role": "user", "content": "switched", "display_kind": "model_switch"},
            {"id": 9, "role": "user", "content": "resumed", "display_kind": "auto_continue"},
            {"id": 10, "role": "user", "content": "persona", "display_kind": "personality_switch"},
            {"id": 11, "role": "assistant", "content": "Turn closed.", "display_kind": "failed_turn"},
            {"id": 12, "role": "user", "content": "secret", "display_kind": "hidden"},
            {"id": 13, "role": "user", "content": "merged", "display_metadata": {"model_only": true}},
            {"id": 14, "role": "user", "content": batch, "display_kind": "unknown_custom_kind"}
        ]),
    );
    let summary: Vec<(Option<u64>, &str, &str, Option<&str>)> = c
        .rows()
        .iter()
        .map(|r| {
            (
                r.durable_id,
                r.role,
                r.text.as_str(),
                r.display_kind.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                Some(1),
                "system",
                "Subagent Tasks Completed: audit (2 tasks)",
                Some("async_delegation_complete")
            ),
            (
                Some(2),
                "system",
                "1 background agent finished",
                Some("async_delegation_complete")
            ),
            (
                Some(3),
                "system",
                "3 background agents finished",
                Some("async_delegation_complete")
            ),
            (
                Some(4),
                "system",
                "background agent work finished",
                Some("async_delegation_complete")
            ),
            (
                Some(5),
                "system",
                "1 background agent finished",
                Some("async_delegation_complete")
            ),
            (
                Some(6),
                "system",
                "Background Process Finished: echo hi",
                Some("process_complete")
            ),
            (
                Some(7),
                "system",
                "background process finished",
                Some("process_complete")
            ),
            (Some(8), "system", "model changed", Some("model_switch")),
            (
                Some(9),
                "system",
                "resumed interrupted turn",
                Some("auto_continue")
            ),
            (
                Some(10),
                "system",
                "personality changed",
                Some("personality_switch")
            ),
            (Some(11), "system", "Turn closed.", Some("failed_turn")),
            (Some(14), "user", batch, None),
        ]
    );
    assert_eq!(
        c.rows()[0].notice_detail.as_deref(),
        Some("# Result A\n\nResult B")
    );
    assert_eq!(c.rows()[1].notice_detail.as_deref(), Some("Cron body"));
    assert_eq!(c.rows()[3].notice_detail, None);
    // Malformed envelope keeps raw content in notice_detail when async_result_body returns None.
    assert_eq!(async_result_body(malformed), None);
    assert_eq!(c.rows()[4].notice_detail.as_deref(), Some(malformed));
    assert_eq!(
        c.rows()[5].notice_detail.as_deref(),
        Some(
            "Background process p1 completed normally (exit code 0).\nCommand: echo hi\nOutput:\nhi"
        )
    );
    assert_eq!(c.rows()[7].notice_detail, None);
    assert_eq!(c.rows()[10].notice_detail, None);
    // Hidden row 12 before model_only row 13 does not alter row 14 (user row resets tracker).
    assert!(!c.rows()[11].after_hidden_prompt);
}

#[test]
fn display_content_preserves_raw_notice_detail_and_snapshot_skips_model_only() {
    let raw = "[ASYNC DELEGATION COMPLETE — d9]\nPreamble\n--- RESULT ---\nFull report body";
    let c = hydrate_rest(
        "s-dc",
        json!([{
            "id": 20,
            "role": "user",
            "display_kind": "async_delegation_complete",
            "display_metadata": {"display_text": "Done"},
            "display_content": "short summary",
            "content": raw
        }]),
    );
    assert_eq!(c.rows().len(), 1);
    assert_eq!(c.rows()[0].role, "system");
    assert_eq!(c.rows()[0].text, "Done");
    assert_eq!(
        c.rows()[0].notice_detail.as_deref(),
        Some("Full report body")
    );

    let snap = Chat::snapshot(&json!({
        "session_id": "s-snap",
        "messages": [
            {"role": "user", "content": "merged", "display_metadata": {"model_only": true}},
            {"role": "system", "content": "plain system prompt"},
            {"role": "system", "content": "ignored", "display_kind": "model_switch"}
        ]
    }));
    assert_eq!(snap.rows.len(), 1);
    assert_eq!(snap.rows[0].role, "system");
    assert_eq!(snap.rows[0].text, "model changed");
}

#[test]
fn legacy_fallback_matches_only_anchored_verified_user_envelopes() {
    let batch = concat!(
        "[ASYNC DELEGATION BATCH COMPLETE — deleg_ff4e30c6]\n",
        "A background fan-out finished.\n\n",
        "--- ✓ TASK 1/1: verify build  (status=completed, 4s) ---\n",
        "All checks passed.\n",
        "Full live transcript (complete tool/assistant trace): /srv/trace.jsonl"
    );
    let batch_hyphen = concat!(
        "[ASYNC DELEGATION BATCH COMPLETE - deleg_2]\n",
        "--- ✓ TASK 1/2: a  (status=completed) ---\none\n",
        "--- ✗ TASK 2/2: b  (status=failed) ---\ntwo"
    );
    let single = "[ASYNC DELEGATION COMPLETE — d_single]\nInfo\n--- ERROR ---\nTimed out.";
    let proc_single = concat!(
        "[IMPORTANT: Background process p_7 exited (exit code 2).\n",
        "Started by subagent sa-1.\n",
        "Command: cargo check\n",
        "Output:\nerror[E0001]]"
    );
    let proc_batch = concat!(
        "[IMPORTANT: 2 background processes completed. Treat these results as one batch.]\n\n",
        "[IMPORTANT: Background process p_1 completed normally (exit code 0).\nCommand: true\nOutput:\nok1]\n\n",
        "[IMPORTANT: Background process p_2 terminated by Hermes (exit code 143, SIGTERM).\nCommand: sleep 9\nOutput:\nstopped]"
    );
    let watch_match = concat!(
        "[IMPORTANT: Background process p_9 matched watch pattern \"READY\".\n",
        "Command: server\nMatched output:\nREADY]"
    );
    let quoted = format!("> {batch}");
    let c = hydrate_rest(
        "s-legacy",
        json!([
            {"id": 1, "role": "user", "content": batch},
            {"id": 2, "role": "user", "content": batch_hyphen},
            {"id": 3, "role": "user", "content": single},
            {"id": 4, "role": "user", "content": proc_single},
            {"id": 5, "role": "user", "content": proc_batch},
            // Must remain user / assistant:
            {"id": 6, "role": "user", "content": "Please call delegate_task for me"},
            {"id": 7, "role": "user", "content": "[IMPORTANT: please read this note]"},
            {"id": 8, "role": "user", "content": watch_match},
            {"id": 9, "role": "user", "content": quoted},
            {"id": 10, "role": "assistant", "content": batch},
            {"id": 11, "role": "user", "content": "[ASYNC DELEGATION BATCH COMPLETE — no_tasks]\nplain text"}
        ]),
    );
    let got: Vec<(u64, &str, &str)> = c
        .rows()
        .iter()
        .map(|r| (r.durable_id.unwrap(), r.role, r.text.as_str()))
        .collect();
    assert_eq!(
        got[..5],
        [
            (1, "system", "1 background agent finished"),
            (2, "system", "2 background agents finished"),
            (3, "system", "1 background agent finished"),
            (4, "system", "background process finished"),
            (5, "system", "background process finished"),
        ]
    );
    assert_eq!(
        c.rows()[0].notice_detail.as_deref(),
        Some(
            "All checks passed.\nFull live transcript (complete tool/assistant trace): /srv/trace.jsonl"
        )
    );
    assert_eq!(c.rows()[1].notice_detail.as_deref(), Some("one\n\ntwo"));
    assert_eq!(c.rows()[2].notice_detail.as_deref(), Some("Timed out."));
    assert!(
        c.rows()[4]
            .notice_detail
            .as_deref()
            .unwrap()
            .contains("ok1")
    );
    assert!(
        c.rows()[4]
            .notice_detail
            .as_deref()
            .unwrap()
            .contains("stopped")
    );
    assert!(
        !c.rows()[4]
            .notice_detail
            .as_deref()
            .unwrap()
            .contains("2 background processes completed")
    );
    assert_eq!(c.rows()[5].role, "user");
    assert_eq!(c.rows()[6].role, "user");
    assert_eq!(c.rows()[7].role, "user");
    assert_eq!(c.rows()[8].role, "user");
    assert_eq!(c.rows()[9].role, "assistant");
    assert_eq!(c.rows()[10].role, "user");
}

#[test]
fn live_assistant_media_waits_until_settled_and_dedupes_on_complete() {
    let mut chat = Chat::default();
    chat.begin("capture".into(), "sub-1".into());
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t1"}}));
    chat.receive(&json!({"type": "message.delta", "payload": {"turn_id": "t1", "offset": 0, "text": "Shot:\nMEDIA:/abs/path/"}}));
    // Partial line must stay untouched while streaming.
    assert!(chat.rows[1].streaming);
    assert!(chat.rows[1].media.is_empty());
    assert_eq!(chat.rows[1].text, "Shot:\nMEDIA:/abs/path/");

    chat.receive(
        &json!({"type": "message.delta", "payload": {"turn_id": "t1", "text": "e2e-win-cua.png"}}),
    );
    assert!(chat.rows[1].media.is_empty());

    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"admission_id": "a1", "text": "Shot:\nMEDIA:/abs/path/e2e-win-cua.png"}
    }));
    assert!(!chat.rows[1].streaming);
    assert_eq!(chat.rows[1].text, "Shot:");
    assert_eq!(chat.rows[1].media.len(), 1);
    assert_eq!(chat.rows[1].media[0].src, "/abs/path/e2e-win-cua.png");
    assert_eq!(chat.rows[1].media[0].kind, "image");

    // Durable assistant row loaded from REST followed by message.complete with raw MEDIA: does not duplicate.
    chat.rows[1].durable = Some(42);
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"admission_id": "a2", "text": "Shot:\nMEDIA:/abs/path/e2e-win-cua.png"}
    }));
    assert_eq!(
        chat.rows.iter().filter(|r| r.role == "assistant").count(),
        1
    );

    // Direct Chat::snapshot also strips MEDIA: and keeps fenced blocks intact.
    let snap = Chat::snapshot(&json!({
        "session_id": "s-m",
        "messages": [
            {"role": "assistant", "content": "See:\nMEDIA:/abs/path/e2e-win-cua.png\n```\nMEDIA:/abs/path/code.png\n```"}
        ]
    }));
    assert_eq!(
        snap.rows[0].text,
        "See:\n```\nMEDIA:/abs/path/code.png\n```"
    );
    assert_eq!(snap.rows[0].media.len(), 1);
    assert_eq!(snap.rows[0].media[0].src, "/abs/path/e2e-win-cua.png");
}

#[test]
fn live_async_notice_matches_history_tail_and_pending_without_duplication() {
    let raw =
        "[ASYNC DELEGATION COMPLETE — d42]\nPreamble\n--- RESULT ---\nWorker finished cleanly.";
    let (mut c, mut rx) = online_client("default");
    let sid = "s-live-notice";
    let tail = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "start"},
        {"id": 2, "session_id": sid, "role": "assistant", "content": "dispatched"},
        {
            "id": 3,
            "session_id": sid,
            "role": "user",
            "content": raw,
            "display_kind": "async_delegation_complete",
            "display_metadata": {"display_text": "Subagent Task Completed: probe", "task_count": 1}
        }
    ]);
    let server = spawn_history(
        &mut c,
        vec![(200, rest_page(sid, "default", tail, None).to_string())],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": 3,
            "running": true,
            "replay_epoch": "ep-ln",
            "last_sequence": 1,
            "subscription_id": "sub-ln"
        })),
    });
    // Live message.start followed by pending carrying only the raw legacy envelope collapses into one row.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.start",
            "seq": 2,
            "session_id": sid,
            "subscription_id": "sub-ln",
            "admission_id": "adm-42",
            "payload": {
                "turn_id": "t-42",
                "display_kind": "async_delegation_complete",
                "display_text": "Subagent Task Completed: probe",
                "text": raw
            }
        }),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.updated",
            "seq": 3,
            "session_id": sid,
            "subscription_id": "sub-ln",
            "payload": {
                "running": true,
                "pending": [{"status": "started", "admission_id": "adm-42", "text": raw}]
            }
        }),
    });
    assert_eq!(c.rows().len(), 1);
    assert_eq!(c.rows()[0].role, "system");
    assert_eq!(c.rows()[0].text, "Subagent Task Completed: probe");
    assert_eq!(
        c.rows()[0].display_kind.as_deref(),
        Some("async_delegation_complete")
    );
    assert_eq!(
        c.rows()[0].notice_detail.as_deref(),
        Some("Worker finished cleanly.")
    );

    // History tail deduplicates the live notice against durable row 3.
    pump_history(&mut c);
    server.join().unwrap();
    let roles: Vec<(&str, &str)> = c.rows().iter().map(|r| (r.role, r.text.as_str())).collect();
    assert_eq!(
        roles,
        vec![
            ("user", "start"),
            ("assistant", "dispatched"),
            ("system", "Subagent Task Completed: probe"),
        ]
    );
    assert_eq!(c.rows()[2].durable_id, Some(3));
    assert_eq!(
        c.rows()[2].notice_detail.as_deref(),
        Some("Worker finished cleanly.")
    );

    // Ordinary user text that happens to equal a notice label never matches a system notice.
    let mut persisted = Row::test("system", "model changed");
    persisted.display_kind = Some("model_switch".into());
    let live_user = Row::test("user", "model changed");
    assert!(!media::user_row_matches_live(&persisted, &live_user));

    // Pending legacy envelope arriving before message.start is upgraded in place without duplication.
    let mut chat = Chat::default();
    chat.info(&json!({
        "running": true,
        "pending": [{"status": "started", "admission_id": "adm-9", "text": raw}]
    }));
    assert_eq!(chat.rows.len(), 1);
    assert_eq!(chat.rows[0].role, "system");
    assert_eq!(chat.rows[0].text, "1 background agent finished");
    chat.receive(&json!({
        "type": "message.start",
        "admission_id": "adm-9",
        "payload": {
            "turn_id": "t-9",
            "display_kind": "async_delegation_complete",
            "display_text": "Subagent Task Completed: upgraded",
            "text": raw
        }
    }));
    assert_eq!(chat.rows.len(), 1);
    assert_eq!(chat.rows[0].text, "Subagent Task Completed: upgraded");
    assert_eq!(
        chat.rows[0].notice_detail.as_deref(),
        Some("Worker finished cleanly.")
    );
}

#[test]
fn content_refused_and_failed_turn_retry_normalize_to_system_notices() {
    let c = hydrate_rest(
        "s-refusal-retry",
        json!([
            {
                "id": 1,
                "role": "user",
                "content": "original refused prompt",
                "display_kind": "content_refused",
                "display_metadata": {"content_refused": {"notice": "Blocked by policy."}}
            },
            {
                "id": 2,
                "role": "user",
                "content": "second prompt",
                "display_kind": "content_refused",
                "display_metadata": "{\"content_refused\":{\"notice\":\"Stringified notice.\"}}"
            },
            {
                "id": 3,
                "role": "user",
                "content": "",
                "display_kind": "content_refused",
                "display_metadata": {"content_refused": {"notice": "  "}}
            },
            {
                "id": 4,
                "role": "system",
                "content": "   ",
                "display_kind": "content_refused"
            },
            {
                "id": 5,
                "role": "assistant",
                "content": "   ",
                "display_kind": "failed_turn"
            },
            {
                "id": 6,
                "role": "assistant",
                "content": "",
                "display_kind": "failed_turn",
                "display_metadata": {"display_text": "Provider timed out."}
            },
            {
                "id": 7,
                "role": "assistant",
                "content": "",
                "display_kind": "failed_turn_retry",
                "display_metadata": {"failed_turn_retry": {"prompt": "retry this"}}
            },
            {
                "id": 8,
                "role": "system",
                "content": "Send it again to retry.",
                "display_kind": "failed_turn_retry"
            }
        ]),
    );
    let got: Vec<_> = c
        .rows()
        .iter()
        .map(|r| {
            (
                r.durable_id.unwrap(),
                r.role,
                r.text.as_str(),
                r.display_kind.as_deref(),
                r.notice_detail.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                1,
                "system",
                "Blocked by policy.",
                Some("content_refused"),
                Some("original refused prompt")
            ),
            (
                2,
                "system",
                "Stringified notice.",
                Some("content_refused"),
                Some("second prompt")
            ),
            (
                3,
                "system",
                CONTENT_REFUSED_NOTICE,
                Some("content_refused"),
                None
            ),
            (
                4,
                "system",
                CONTENT_REFUSED_NOTICE,
                Some("content_refused"),
                None
            ),
            (5, "system", FAILED_TURN_NOTICE, Some("failed_turn"), None),
            (
                6,
                "system",
                "Provider timed out.",
                Some("failed_turn"),
                None
            ),
            (
                7,
                "system",
                FAILED_TURN_NOTICE,
                Some("failed_turn_retry"),
                Some("retry this")
            ),
            (
                8,
                "system",
                "Send it again to retry.",
                Some("failed_turn_retry"),
                None
            ),
        ]
    );

    let snap = Chat::snapshot(&json!({
        "session_id": "s-snap-rr",
        "messages": [
            {"role": "user", "content": "keep me", "display_kind": "content_refused"},
            {"role": "assistant", "content": "", "display_kind": "failed_turn_retry"}
        ]
    }));
    assert_eq!(snap.rows.len(), 2);
    assert_eq!(snap.rows[0].role, "system");
    assert_eq!(snap.rows[0].text, CONTENT_REFUSED_NOTICE);
    assert_eq!(snap.rows[0].notice_detail.as_deref(), Some("keep me"));
    assert_eq!(snap.rows[1].role, "system");
    assert_eq!(snap.rows[1].text, FAILED_TURN_NOTICE);
    assert_eq!(
        snap.rows[1].display_kind.as_deref(),
        Some("failed_turn_retry")
    );
}

#[test]
fn two_results_with_the_same_words_keep_two_cards_across_a_reconnect() {
    let sid = "s-twice";
    let raw = "[ASYNC DELEGATION COMPLETE — probe]\nPreamble\n--- RESULT ---\nAll good.";
    let label = "Subagent Task Completed: probe";
    let kind = "async_delegation_complete";
    let card = |id: u64, turn: &str| {
        json!({"id": id, "role": "user", "content": raw, "display_kind": kind,
               "message_uid": turn, "display_metadata": {"display_text": label}})
    };
    let resumed = |count: usize, running: bool, pending: Value| {
        json!({
            "session_id": sid, "stored_session_id": sid, "messages": [], "messages_omitted": true,
            "message_count": count, "running": running, "replay_epoch": "ep",
            "last_sequence": 6, "subscription_id": "sub", "pending": pending
        })
    };
    let named = json!([{
        "status": "started", "admission_id": "a2", "display_kind": kind,
        "display_text": label, "text": raw
    }]);
    // The second result's turn runs while history holds only the first card, then both.
    for (stored, pending) in [
        (vec![card(1, "t1")], json!([])),
        (vec![card(1, "t1")], named.clone()),
        (vec![card(1, "t1"), card(3, "t2")], json!([])),
        (vec![card(1, "t1"), card(3, "t2")], named),
    ] {
        let count = stored.len();
        let (mut c, mut rx) = online_client("default");
        let page = |rows: Value| (200, rest_page(sid, "default", rows, None).to_string());
        let server = spawn_history(&mut c, vec![page(json!([])), page(json!(stored))]);
        c.open_session_in_place(sid);
        let (id, _) = next_resume(&mut rx);
        let mut first = resumed(0, false, json!([]));
        first["last_sequence"] = json!(1);
        c.event(Event::Result {
            id,
            result: Ok(first),
        });
        pump_history(&mut c);
        let start = |turn: &str| json!({"turn_id": turn, "display_kind": kind, "display_text": label, "text": raw});
        let events = [
            ("message.start", "a1", start("t1")),
            ("message.complete", "a1", json!({"text": ""})),
            ("message.start", "a2", start("t2")),
            ("reasoning.delta", "a2", json!({"text": "hm"})),
            // Replayed: it opens no second card.
            ("message.start", "a2", start("t2")),
        ];
        for (seq, (kind, admission, payload)) in (2..).zip(events) {
            c.event(Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": kind, "seq": seq, "session_id": sid, "subscription_id": "sub",
                    "admission_id": admission, "payload": payload
                }),
            });
        }
        let cards = |c: &Client| {
            let rows = c.rows().iter().filter(|r| r.role == "system");
            rows.map(|r| r.turn_uid.clone()).collect::<Vec<_>>()
        };
        assert_eq!(cards(&c), ["t1", "t2"]);
        c.refresh_chat();
        let (id, _) = next_resume(&mut rx);
        let result = Ok(resumed(count, true, pending));
        c.event(Event::Result { id, result });
        pump_history(&mut c);
        server.join().unwrap();
        assert_eq!(cards(&c), ["t1", "t2"], "{count} stored");
        let last = c.rows().iter().rposition(|r| r.role == "system");
        assert_eq!(c.chat.active_user, last, "{count} stored");
    }
}
