use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::queue::{BusyInputMode, QueuedPrompt};
use crate::core::{Attachment, Chat, Client, Phase, ReplyTo, ReplyToAuthor};
use serde_json::{Value, json};
use tokio::sync::mpsc;

type Rx = mpsc::UnboundedReceiver<Command>;

fn sample_reply() -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "the earlier answer".into(),
        message_id: Some("msg-1".into()),
        row_id: Some(7),
    }
}

fn minimal_reply() -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "row only".into(),
        message_id: None,
        row_id: Some(12),
    }
}

fn drain_rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(Command::Rpc { id, method, params }) = rx.try_recv() {
        out.push((id, method, params));
    }
    out
}

fn attached_client(running: bool) -> (Client, Rx) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        token: "secret-tok".into(),
        ..Default::default()
    });
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1",
        "subscription_id": "sub",
        "revision": 2,
        "execution_generation": 3,
        "running": running,
        "messages": [],
    }));
    (c, rx)
}

#[test]
fn serde_omits_reply_to_when_none_and_round_trips_when_some() {
    let q_none = QueuedPrompt {
        id: "q1".into(),
        text: "hello".into(),
        attachments: Vec::new(),
        expanded: false,
        reply_to: None,
    };
    let q_none_val = serde_json::to_value(&q_none).unwrap();
    assert!(q_none_val.get("reply_to").is_none());
    let q_none_rt: QueuedPrompt = serde_json::from_value(q_none_val).unwrap();
    assert!(q_none_rt.reply_to.is_none() && q_none_rt.text == "hello");

    let q_some = q_none.with_reply_to(Some(sample_reply()));
    let q_some_val = serde_json::to_value(&q_some).unwrap();
    assert_eq!(q_some_val["reply_to"]["author"], "assistant");
    assert_eq!(q_some_val["reply_to"]["message_id"], "msg-1");
    assert_eq!(q_some_val["reply_to"]["row_id"], 7);
    let q_some_rt: QueuedPrompt = serde_json::from_value(q_some_val).unwrap();
    assert_eq!(q_some_rt.reply_to, Some(sample_reply()));

    let p_none = PromptSubmitParams::new("s1", "sub-1", "hi");
    let p_none_val = serde_json::to_value(&p_none).unwrap();
    assert!(p_none_val.get("reply_to").is_none());
    assert!(p_none_val.get("attachments").is_none());
    assert!(p_none_val.get("api_text").is_none());
    let p_some = p_none.with_reply_to(Some(minimal_reply()));
    let p_some_val = serde_json::to_value(&p_some).unwrap();
    assert_eq!(
        p_some_val["reply_to"],
        json!({"author": "user", "excerpt": "row only", "row_id": 12})
    );
    assert_eq!(
        serde_json::from_value::<PromptSubmitParams>(p_some_val).unwrap(),
        p_some
    );

    let s_none = SessionSubmitParams::new("s1", "hi");
    assert!(
        serde_json::to_value(&s_none)
            .unwrap()
            .get("reply_to")
            .is_none()
    );
    let s_some = s_none
        .with_submission_id(Some("sub-2".into()))
        .with_reply_to(Some(sample_reply()));
    let s_some_val = serde_json::to_value(&s_some).unwrap();
    assert_eq!(
        serde_json::from_value::<SessionSubmitParams>(s_some_val).unwrap(),
        s_some
    );

    let r_none = ReplaceQueuedParams::new("s1", "adm-1", "sub-3", "edited");
    assert!(
        serde_json::to_value(&r_none)
            .unwrap()
            .get("reply_to")
            .is_none()
    );
    let r_some = r_none.with_reply_to(Some(sample_reply()));
    let r_some_val = serde_json::to_value(&r_some).unwrap();
    assert_eq!(
        serde_json::from_value::<ReplaceQueuedParams>(r_some_val).unwrap(),
        r_some
    );

    let stripped = strip_reply_to(&json!({"text": "x", "reply_to": {"author": "user"}})).unwrap();
    assert_eq!(stripped, json!({"text": "x"}));
    assert!(strip_reply_to(&json!({"text": "x"})).is_none());
    assert!(strip_reply_to(&json!("not-an-object")).is_none());
}

#[test]
fn refusal_classifier_matches_only_legacy_4000_and_4001_reply_to_errors() {
    for method in [
        PROMPT_SUBMIT_METHOD,
        SESSION_SUBMIT_METHOD,
        PROMPT_REPLACE_QUEUED_METHOD,
    ] {
        let msg_4000 =
            format!("invalid params for {method}: reply_to: Extra inputs are not permitted");
        assert!(
            is_reply_to_refusal(method, Some(4000), &msg_4000, None),
            "{method}"
        );
        assert!(
            is_reply_to_refusal(method, None, &msg_4000, None),
            "{method}"
        );
        assert!(is_reply_to_refusal(
            method,
            None,
            &format!("4000 {msg_4000}"),
            None
        ));
        assert!(is_reply_to_refusal(
            method,
            None,
            &format!("4000: {msg_4000}"),
            None
        ));
        assert!(is_reply_to_refusal(
            method,
            None,
            &format!("{msg_4000}{}", crate::api::ADMITTED_NOTHING),
            None
        ));

        assert!(is_reply_to_refusal(
            method,
            Some(4001),
            "bad",
            Some("invalid_params")
        ));
        assert!(is_reply_to_refusal(
            method,
            Some(4001),
            "invalid_params",
            None
        ));
        assert!(is_reply_to_refusal(method, None, "invalid_params", None));
        assert!(is_reply_to_refusal(
            method,
            None,
            "4001 invalid_params",
            None
        ));
        assert!(is_reply_to_refusal(
            method,
            None,
            "4001: invalid_params",
            None
        ));
        assert!(is_reply_to_refusal(
            method,
            None,
            "4001:invalid_params",
            None
        ));

        // Non-reply_to fields, wrong reasons, wrong codes, and ambiguous outcomes are rejected.
        let other_field = format!("invalid params for {method}: text: Field required");
        assert!(!is_reply_to_refusal(method, Some(4000), &other_field, None));
        assert!(!is_reply_to_refusal(method, None, &other_field, None));
        assert!(!is_reply_to_refusal(
            method,
            Some(4000),
            "invalid_params",
            Some("invalid_params")
        ));
        assert!(!is_reply_to_refusal(
            method,
            Some(4001),
            "invalid_params",
            Some("room_busy")
        ));
        assert!(!is_reply_to_refusal(
            method,
            Some(4001),
            "session not found",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            Some(4090),
            "invalid_params",
            Some("invalid_params")
        ));
        assert!(!is_reply_to_refusal(
            method,
            Some(5000),
            "invalid_params",
            None
        ));
        assert!(!is_reply_to_refusal(method, Some(-32601), &msg_4000, None));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "5000 invalid_params",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "4000 invalid_params",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "4001 permission_denied",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "40000 invalid params",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "permission_denied",
            None
        ));
        assert!(!is_reply_to_refusal(
            method,
            None,
            "Timed out; outcome unknown",
            None
        ));
        assert!(!is_reply_to_refusal(method, None, "Request not sent", None));
    }

    assert!(!is_reply_to_refusal(
        PROMPT_REPLACE_QUEUED_METHOD,
        Some(4000),
        "invalid params for prompt.submit: reply_to: Extra inputs",
        None
    ));
    assert!(!is_reply_to_refusal(
        "session.create",
        Some(4001),
        "invalid_params",
        Some("invalid_params")
    ));
}

#[test]
fn steer_is_blocked_while_reply_to_is_set_and_busy_submit_queues() {
    for mode in [
        BusyInputMode::Steer,
        BusyInputMode::Interrupt,
        BusyInputMode::Queue,
    ] {
        let (mut c, mut rx) = attached_client(true);
        c.busy_input_mode = Some(mode);
        c.draft = "follow up".into();
        assert!(c.can_steer_tab(&c));
        assert!(!c.can_steer_tab_with_reply(&c, true));

        c.set_pending_reply(Some(sample_reply()));
        assert!(!c.can_steer_tab(&c));
        // Desktop `use-composer-submit.ts:905-908`: calling `steerDraft` while a quote reply
        // is attached queues the draft with its reply target instead of dropping or steering it.
        assert!(c.steer_draft(BusyInputMode::Steer));
        assert!(drain_rpcs(&mut rx).is_empty());
        assert!(c.draft.is_empty() && c.pending_reply().is_none());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));
        c.queue.entries.clear();

        c.draft = "follow up".into();
        c.set_pending_reply(Some(sample_reply()));
        assert!(c.steer_draft(BusyInputMode::Interrupt));
        assert!(drain_rpcs(&mut rx).is_empty());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));
        c.queue.entries.clear();

        c.draft = "follow up".into();
        c.set_pending_reply(Some(sample_reply()));
        c.submit_busy_draft();
        assert!(
            drain_rpcs(&mut rx).is_empty(),
            "mode={mode:?} must queue, not steer"
        );
        assert!(c.draft.is_empty() && c.pending_reply().is_none());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));
        assert!(!c.queue.entries[0].is_steerable());
    }

    let (mut c, mut rx) = attached_client(true);
    c.draft = "quoted".into();
    assert!(c.queue_current_draft_with_reply(Some(sample_reply())));
    let qid = c.queue.entries[0].id.clone();
    assert!(!c.steer_queued_now(&qid));
    assert!(drain_rpcs(&mut rx).is_empty());

    // deliver_next_queued interrupts rather than steering so reply_to drains via prompt.submit.
    assert!(c.deliver_next_queued());
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "session.interrupt");
    assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));

    // Clearing the reply restores steerability.
    c.queue.entries[0].reply_to = None;
    assert!(c.queue.entries[0].is_steerable());
}

#[test]
fn queue_edit_drain_and_failed_queue_preserve_reply_targets() {
    let (mut c, mut rx) = attached_client(true);
    c.set_pending_reply(Some(minimal_reply()));
    c.draft = "   ".into();
    assert!(!c.queue_current_draft_with_reply(Some(sample_reply())));
    assert_eq!(c.pending_reply(), Some(&minimal_reply()));

    c.draft = "queued 1".into();
    assert!(c.queue_current_draft_with_reply(Some(sample_reply())));
    let qid = c.queue.entries[0].id.clone();
    assert!(c.pending_reply().is_none());

    c.draft = "composer wip".into();
    c.set_pending_reply(Some(minimal_reply()));
    assert!(c.begin_queued_edit(&qid));
    assert_eq!(c.draft, "queued 1");
    assert_eq!(c.pending_reply(), Some(&sample_reply()));

    c.clear_pending_reply();
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));
    assert_eq!(c.pending_reply(), Some(&minimal_reply()));

    assert!(c.begin_queued_edit(&qid));
    c.draft = "queued 1 edited".into();
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.queue.entries[0].text, "queued 1 edited");
    assert_eq!(c.queue.entries[0].reply_to, Some(sample_reply()));
    assert_eq!(c.pending_reply(), Some(&minimal_reply()));

    c.chat.finish();
    assert!(c.drain_next_queued());
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, PROMPT_SUBMIT_METHOD);
    assert_eq!(rpcs[0].2["text"], "queued 1 edited");
    assert_eq!(rpcs[0].2["reply_to"]["message_id"], "msg-1");
    assert_eq!(c.pending_reply(), Some(&minimal_reply()));
    assert_eq!(c.draft, "composer wip");
}

#[test]
fn prompt_submit_retries_once_on_4000_and_4001_and_stops_on_second_failure() {
    for err in [
        "invalid params for prompt.submit: reply_to: Extra inputs are not permitted",
        "invalid_params",
        "4001 invalid_params",
    ] {
        let (mut c, mut rx) = attached_client(false);
        c.draft = "why?".into();
        c.send_with_reply(Some(sample_reply()));
        assert!(c.pending_reply().is_none());
        assert_eq!(c.chat.rows[0].reply_to, Some(sample_reply()));

        let first = drain_rpcs(&mut rx);
        assert_eq!(first.len(), 1);
        let (id1, method1, params1) = &first[0];
        assert_eq!(method1, PROMPT_SUBMIT_METHOD);
        assert_eq!(params1["reply_to"]["row_id"], 7);

        c.event(Event::Result {
            id: *id1,
            result: Err(err.into()),
        });
        let second = drain_rpcs(&mut rx);
        assert_eq!(second.len(), 1, "expected single retry for {err}");
        let (id2, method2, params2) = &second[0];
        assert_eq!(method2, PROMPT_SUBMIT_METHOD);
        assert!(params2.get("reply_to").is_none());
        assert_eq!(params2["submission_id"], params1["submission_id"]);
        assert_eq!(params2["text"], "why?");
        assert!(c.chat.rows[0].reply_to.is_none());
        assert!(c.error.is_empty());

        c.event(Event::Result {
            id: *id2,
            result: Ok(json!({"ref": {"session_id": "s1"}, "admission_id": "adm-1", "status": "streaming"})),
        });
        assert_eq!(c.chat.admission, "adm-1");
        assert!(c.draft.is_empty() && c.error.is_empty());
    }

    // Double refusal never loops and restores draft + quote unless user picked a newer quote.
    let (mut c, mut rx) = attached_client(false);
    c.draft = "retry once".into();
    c.send_with_reply(Some(sample_reply()));
    let id1 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id1,
        result: Err("invalid_params".into()),
    });
    let id2 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id2,
        result: Err("invalid_params".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(!c.chat.busy);
    assert_eq!(c.draft, "retry once");
    assert_eq!(c.pending_reply(), Some(&sample_reply()));
    assert!(c.error.contains("invalid_params"));

    // Newer quote is not overwritten when a rejected send restores.
    let (mut c, mut rx) = attached_client(false);
    c.draft = "blocked".into();
    c.send_with_reply(Some(sample_reply()));
    c.set_pending_reply(Some(minimal_reply()));
    let id1 = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: id1,
        result: Err("permission_denied".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(c.pending_reply(), Some(&minimal_reply()));

    // Without reply_to, 4001 invalid_params does not retry and omits reply_to on the wire.
    let (mut c, mut rx) = attached_client(false);
    c.draft = "plain".into();
    c.send();
    let first = drain_rpcs(&mut rx);
    assert!(first[0].2.get("reply_to").is_none());
    c.event(Event::Result {
        id: first[0].0,
        result: Err("invalid_params".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(c.draft, "plain");

    // Stale binding and outcome-unknown errors never trigger a reply_to retry.
    let (mut c, mut rx) = attached_client(false);
    c.draft = "stale".into();
    c.send_with_reply(Some(sample_reply()));
    let id1 = drain_rpcs(&mut rx)[0].0;
    c.binding += 1;
    c.event(Event::Result {
        id: id1,
        result: Err("invalid_params".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());

    // Closed channel on initial send does not recurse or retry.
    let (mut c, rx) = attached_client(false);
    c.draft = "closed".into();
    drop(rx);
    c.send_with_reply(Some(sample_reply()));
    assert_eq!(c.phase, Phase::Lost);
    assert_eq!(c.draft, "closed");
    assert_eq!(c.pending_reply(), Some(&sample_reply()));
}

#[test]
fn prompt_submit_threads_reply_across_attachment_upload_and_session_create() {
    // Attachment upload success carries reply_to; upload failure restores it.
    let (mut c, mut rx) = attached_client(false);
    let file = Attachment::Bytes {
        name: "note.txt".into(),
        data: b"abc".to_vec(),
    };
    c.stage_files(c.view_id, vec![file], || {});
    while !c.poll_files() {
        std::thread::yield_now();
    }
    let pre = drain_rpcs(&mut rx);
    c.draft = "see file".into();
    c.send_with_reply(Some(sample_reply()));
    assert!(c.pending_reply().is_none());
    assert!(drain_rpcs(&mut rx).is_empty());
    let attach_id = pre[0].0;
    c.event(Event::Result {
        id: attach_id,
        result: Ok(json!({"attached": true, "ref_text": "@file:note.txt"})),
    });
    let submit = drain_rpcs(&mut rx);
    assert_eq!(submit[0].1, PROMPT_SUBMIT_METHOD);
    assert_eq!(submit[0].2["reply_to"]["message_id"], "msg-1");

    // Upload failure restores pending_reply (after pre-upload also fails).
    let (mut c, mut rx) = attached_client(false);
    let file = Attachment::Bytes {
        name: "bad.txt".into(),
        data: b"xyz".to_vec(),
    };
    c.stage_files(c.view_id, vec![file], || {});
    while !c.poll_files() {
        std::thread::yield_now();
    }
    let pre = drain_rpcs(&mut rx);
    c.event(Event::Result {
        id: pre[0].0,
        result: Err("pre failed".into()),
    });
    c.draft = "fail upload".into();
    c.send_with_reply(Some(sample_reply()));
    let attach_id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: attach_id,
        result: Err("too big".into()),
    });
    assert_eq!(c.pending_reply(), Some(&sample_reply()));

    // session.create failure restores pending_reply; success forwards it to prompt.submit.
    let (mut c, mut rx) = attached_client(false);
    c.chat.id.clear();
    c.draft = "first".into();
    c.send_with_reply(Some(sample_reply()));
    assert!(c.pending_reply().is_none());
    let create_id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: create_id,
        result: Err("boom".into()),
    });
    assert_eq!(c.draft, "first");
    assert_eq!(c.pending_reply(), Some(&sample_reply()));

    c.send();
    let create_id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: create_id,
        result: Ok(json!({"session_id": "s-new", "stored_session_id": "s-new", "messages": []})),
    });
    let after = drain_rpcs(&mut rx);
    let submit = after
        .iter()
        .find(|r| r.1 == PROMPT_SUBMIT_METHOD)
        .expect("submit after create");
    assert_eq!(submit.2["session_id"], "s-new");
    assert_eq!(submit.2["reply_to"]["message_id"], "msg-1");
}

#[test]
fn session_submit_and_replace_queued_retry_once_and_validate() {
    let (mut c, mut rx) = attached_client(false);
    let bad = c.session_submit(&SessionSubmitParams::new(" ", "hi"));
    assert!(bad.try_recv().unwrap().is_err());
    let bad_rq = c.replace_queued_prompt(&ReplaceQueuedParams::new("s1", "", "sub", "hi"));
    assert!(bad_rq.try_recv().unwrap().is_err());

    let s_params = SessionSubmitParams::new("s1", "hello")
        .with_submission_id(Some("sub-s".into()))
        .with_reply_to(Some(sample_reply()));
    let s_rx = c.session_submit(&s_params);
    assert!(!c.files_locked());
    let s1 = drain_rpcs(&mut rx);
    assert_eq!(s1[0].1, SESSION_SUBMIT_METHOD);
    assert_eq!(s1[0].2["reply_to"]["message_id"], "msg-1");
    c.event(Event::Result {
        id: s1[0].0,
        result: Err("invalid params for session.submit: reply_to: Extra inputs".into()),
    });
    let s2 = drain_rpcs(&mut rx);
    assert_eq!(s2.len(), 1);
    assert!(s2[0].2.get("reply_to").is_none());
    assert_eq!(s2[0].2["submission_id"], "sub-s");
    c.event(Event::Result {
        id: s2[0].0,
        result: Ok(json!({"admission_id": "a-s", "status": "queued"})),
    });
    assert_eq!(s_rx.try_recv().unwrap().unwrap()["admission_id"], "a-s");
    assert!(c.chat.admission.is_empty());

    // replace_queued: 4001 retries once, second 4001 returns error without looping.
    let r_params = ReplaceQueuedParams::new("s1", "adm-old", "sub-r", "new text")
        .with_reply_to(Some(sample_reply()));
    let r_rx = c.replace_queued_prompt(&r_params);
    let r1 = drain_rpcs(&mut rx);
    assert_eq!(r1[0].1, PROMPT_REPLACE_QUEUED_METHOD);
    assert_eq!(r1[0].2["reply_to"]["row_id"], 7);
    c.event(Event::Result {
        id: r1[0].0,
        result: Err("4001 invalid_params".into()),
    });
    let r2 = drain_rpcs(&mut rx);
    assert_eq!(r2.len(), 1);
    assert!(r2[0].2.get("reply_to").is_none());
    assert_eq!(r2[0].2["admission_id"], "adm-old");
    assert_eq!(r2[0].2["submission_id"], "sub-r");
    c.event(Event::Result {
        id: r2[0].0,
        result: Err("invalid_params".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(r_rx.try_recv().unwrap().unwrap_err(), "invalid_params");

    // Non-4000/4001 error does not retry and redacts connection token.
    let r_rx2 = c.replace_queued_prompt(&r_params);
    let r3 = drain_rpcs(&mut rx);
    c.event(Event::Result {
        id: r3[0].0,
        result: Err("denied secret-tok".into()),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(r_rx2.try_recv().unwrap().unwrap_err(), "denied [redacted]");

    // Offline rejects immediately without sending RPC.
    c.phase = Phase::Lost;
    let off = c.session_submit(&SessionSubmitParams::new("s1", "hi"));
    assert!(off.try_recv().unwrap().is_err());
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[test]
fn replace_draft_reply_raw_targets_prior_reply_while_editing_without_promoting() {
    let (mut c, _rx) = attached_client(false);
    let draft_q = sample_reply();
    let edit_q = minimal_reply();
    let held_q = ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "held failure".into(),
        message_id: Some("msg-held".into()),
        row_id: None,
    };
    c.draft.clear();
    c.set_pending_reply(Some(draft_q.clone()));
    c.recover_failed_queue_submission("held".into(), Vec::new(), Some(held_q.clone()));
    assert_eq!(c.failed_submissions().len(), 1);

    // Non-editing: replaces pending_reply without promoting held failure.
    assert_eq!(c.replace_draft_reply_raw(None), Some(draft_q.clone()));
    assert_eq!(c.pending_reply(), None);
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.replace_draft_reply_raw(Some(draft_q.clone())), None);
    assert_eq!(c.pending_reply(), Some(&draft_q));

    // Editing: replaces queue.prior_reply, leaves pending_reply (edit_q) intact, no promotion.
    c.queue.entries.push(QueuedPrompt {
        id: "q-1".into(),
        text: "queued".into(),
        attachments: Vec::new(),
        expanded: false,
        reply_to: Some(edit_q.clone()),
    });
    assert!(c.begin_queued_edit("q-1"));
    assert_eq!(c.pending_reply(), Some(&edit_q));
    assert_eq!(c.replace_draft_reply_raw(None), Some(draft_q.clone()));
    assert_eq!(c.pending_reply(), Some(&edit_q));
    assert_eq!(c.failed_submissions().len(), 1);
    // Restore on simulated refused close.
    assert_eq!(c.replace_draft_reply_raw(Some(draft_q.clone())), None);
    assert_eq!(c.pending_reply(), Some(&edit_q));
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.pending_reply(), Some(&draft_q));
    assert_eq!(c.failed_submissions().len(), 1);

    // Clear prior_reply and close: edit_q stays on entry, draft_q is gone, held failure promotes.
    assert!(c.begin_queued_edit("q-1"));
    assert_eq!(c.replace_draft_reply_raw(None), Some(draft_q));
    c.chat.stored = "s1".into();
    c.close(0);
    c.reopen();
    assert_eq!(c.queue.entries[0].reply_to, Some(edit_q));
    assert_eq!(c.draft, "held");
    assert_eq!(c.pending_reply(), Some(&held_q));
    assert!(c.failed_submissions().is_empty());
}
