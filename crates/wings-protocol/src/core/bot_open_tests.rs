use super::*;
use crate::remote_owner;

type Queue = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn owner() -> (Client, Queue) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        profile: "atlas".into(),
        url: "http://127.0.0.1:18649".into(),
        oauth: true,
        token: "synthetic".into(),
    });
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connecting(String::new()));
    c.phase = Phase::Online;
    c.agents = vec!["atlas".into(), "birch".into()];
    (c, rx)
}

fn take_rpc(q: &mut Queue, method: &str) -> (u64, Value) {
    while let Ok(cmd) = q.try_recv() {
        if let Command::Rpc {
            id,
            method: m,
            params,
        } = cmd
            && m == method
        {
            return (id, params);
        }
    }
    panic!("expected rpc {method}");
}

fn has_rpc(q: &mut Queue, method: &str) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(cmd) = q.try_recv() {
        if let Command::Rpc {
            method: m, params, ..
        } = cmd
            && m == method
        {
            out.push(params);
        }
    }
    out
}

fn found(root: &str, tip: &str) -> Value {
    json!({"scope":"stored","sessions":[{"id":root,"session_id":tip,"resolved_id":tip,"root_title":"Bot Chat","title":""}]})
}

fn snap(tip: &str, sub: &str) -> Value {
    json!({"session_id":tip,"stored_session_id":tip,"subscription_id":sub,"messages":[]})
}

fn slot_ev(c: &mut Client, slot: u64, event: Event) {
    c.event(Event::Agent {
        slot,
        event: Box::new(event),
    });
}

#[test]
fn in_place_replaces_idle_tab_detaches_and_keeps_side_tabs() {
    let (mut c, mut q) = owner();
    c.chat.id = "old-chat".into();
    c.chat.stored = "old-chat".into();
    c.chat.subscription = "old-sub".into();
    // Side tab stays open beside the replaced tab.
    assert!(c.new_agent_tab("atlas"));
    c.chat.id = "side-chat".into();
    c.chat.stored = "side-chat".into();
    c.select(0);
    let side_view = c.tabs[1].view_id;
    let old_view = c.tabs[0].view_id;
    while q.try_recv().is_ok() {}

    assert!(c.start_bot_mode("atlas", true));
    assert!(!c.poll_bot(true));
    let (list_id, _) = take_rpc(&mut q, "session.list");
    c.event(Event::Result {
        id: list_id,
        result: Ok(found("bot-r", "bot-t")),
    });
    assert!(!c.poll_bot(true));
    let (resume_id, _) = take_rpc(&mut q, "session.resume");
    c.event(Event::Result {
        id: resume_id,
        result: Ok(snap("bot-t", "bot-sub")),
    });
    assert!(c.poll_bot(true));

    assert_eq!(c.tabs.len(), 2, "idle tab replaced in place; side tab kept");
    assert_eq!(c.selected, 0);
    assert_ne!(c.tabs[0].view_id, old_view);
    assert_eq!(c.tabs[0].bot_root.as_deref(), Some("bot-r"));
    assert_eq!(c.tabs[0].chat.id, "bot-t");
    assert_eq!(c.tabs[1].view_id, side_view);
    assert_eq!(c.tabs[1].chat.id, "side-chat");
    let detaches = has_rpc(&mut q, "session.detach");
    assert_eq!(
        detaches,
        vec![json!({"profile": "atlas", "session_id": "old-chat", "subscription_id": "old-sub"})]
    );
}

#[test]
fn in_place_preserves_unsent_draft_and_protected_tab() {
    let (mut c, mut q) = owner();
    c.draft = "unsent text".into();
    assert!(c.start_bot_mode("atlas", true));
    assert!(!c.poll_bot(true));
    let (list_id, _) = take_rpc(&mut q, "session.list");
    c.event(Event::Result {
        id: list_id,
        result: Ok(found("bot-r", "bot-t")),
    });
    assert!(!c.poll_bot(true));
    let (resume_id, _) = take_rpc(&mut q, "session.resume");
    c.event(Event::Result {
        id: resume_id,
        result: Ok(snap("bot-t", "bot-sub")),
    });
    assert!(c.poll_bot(true));
    assert_eq!(
        c.tabs.len(),
        2,
        "drafted tab must stay open beside bot chat"
    );
    assert_eq!(c.tabs[0].draft, "unsent text");
    assert_eq!(c.tabs[1].bot_root.as_deref(), Some("bot-r"));

    // Streaming/protected tab also stays open when opening another agent in place.
    c.tabs[0].draft.clear();
    c.tabs[0].chat.busy = true;
    c.select(0);
    while q.try_recv().is_ok() {}
    assert!(c.start_bot_mode("birch", true));
    assert!(!c.poll_bot(true));
    let Command::Fork { slot, mut commands } = q.try_recv().unwrap() else {
        panic!("expected fork for birch");
    };
    slot_ev(&mut c, slot, Event::Connecting(String::new()));
    slot_ev(&mut c, slot, Event::Connected);
    assert!(!c.poll_bot(true));
    let (b_list, _) = take_rpc(&mut commands, "session.list");
    slot_ev(
        &mut c,
        slot,
        Event::Result {
            id: b_list,
            result: Ok(found("b-r", "b-t")),
        },
    );
    assert!(!c.poll_bot(true));
    let (b_res, _) = take_rpc(&mut commands, "session.resume");
    slot_ev(
        &mut c,
        slot,
        Event::Result {
            id: b_res,
            result: Ok(snap("b-t", "b-sub")),
        },
    );
    assert!(c.poll_bot(true));
    assert_eq!(c.tabs.len(), 3, "streaming tab stays open beside bot chat");
    assert!(c.tabs[0].chat.busy);
}

#[test]
fn superseding_in_flight_attach_detaches_late_subscription_and_opens_second() {
    let (mut c, mut q) = owner();
    assert!(c.start_bot_mode("atlas", true));
    assert!(!c.poll_bot(true));
    let (list_id, _) = take_rpc(&mut q, "session.list");
    c.event(Event::Result {
        id: list_id,
        result: Ok(found("a-r", "a-t")),
    });
    assert!(!c.poll_bot(true));
    let (a_resume_id, _) = take_rpc(&mut q, "session.resume");

    // Supersede atlas while its session.resume (Step::Attach) is still in flight.
    assert!(c.start_bot_mode("birch", false));
    assert_eq!(c.bot_pending_foreground(), Some("birch"));

    // Late attach reply for atlas arrives after supersession -> detached, not opened.
    c.event(Event::Result {
        id: a_resume_id,
        result: Ok(snap("a-t", "stale-sub")),
    });
    assert!(!c.poll_bot(true));
    assert_eq!(c.tabs.len(), 1);
    let mut forked = None;
    let mut detached = Vec::new();
    while let Ok(cmd) = q.try_recv() {
        match cmd {
            Command::Fork { slot, commands } => forked = Some((slot, commands)),
            Command::Rpc { method, params, .. } if method == "session.detach" => {
                detached.push(params)
            }
            _ => {}
        }
    }
    assert_eq!(
        detached,
        vec![json!({"profile": "atlas", "session_id": "a-t", "subscription_id": "stale-sub"})]
    );

    let (slot, mut bq) = forked.expect("birch fork");
    slot_ev(&mut c, slot, Event::Connecting(String::new()));
    slot_ev(&mut c, slot, Event::Connected);
    assert!(!c.poll_bot(true));
    let (b_list, _) = take_rpc(&mut bq, "session.list");
    slot_ev(
        &mut c,
        slot,
        Event::Result {
            id: b_list,
            result: Ok(found("b-r", "b-t")),
        },
    );
    assert!(!c.poll_bot(true));
    let (b_res, _) = take_rpc(&mut bq, "session.resume");
    slot_ev(
        &mut c,
        slot,
        Event::Result {
            id: b_res,
            result: Ok(snap("b-t", "b-sub")),
        },
    );
    assert!(c.poll_bot(true));
    assert_eq!(c.tabs[c.selected].bot_root.as_deref(), Some("b-r"));
    assert_eq!(c.tabs[c.selected].profile, "birch");
}

#[test]
fn repeated_start_coalesces_and_upgrades_in_place_to_tab() {
    let (mut c, mut q) = owner();
    assert!(c.start_bot_mode("atlas", true));
    assert!(!c.poll_bot(true));
    let (list_id, _) = take_rpc(&mut q, "session.list");
    // Second request for the same profile upgrades in_place -> false without a second lookup.
    assert!(c.start_bot_mode("atlas", false));
    assert!(!c.poll_bot(true));
    assert!(q.try_recv().is_err());

    c.event(Event::Result {
        id: list_id,
        result: Ok(json!({"scope": "stored", "sessions": []})),
    });
    assert!(!c.poll_bot(true));
    let (create_id, _) = take_rpc(&mut q, "session.create");
    c.event(Event::Result {
        id: create_id,
        result: Ok(snap("new-t", "new-sub")),
    });
    assert!(c.poll_bot(true));
    assert_eq!(c.tabs.len(), 2, "upgraded to tab mode beside source tab");
}

#[test]
fn remote_bot_dials_own_slot_and_home_bot_works_while_viewing_remote() {
    let (mut c, mut q) = owner();
    let key = "fleet\x1fjarvis-bot-open-test\x1fdefault";
    remote_owner::register(
        key,
        &Connection {
            profile: "default".into(),
            url: "http://127.0.0.1:18650".into(),
            oauth: false,
            token: "remote-tok".into(),
        },
    );
    assert!(c.start_bot_mode(key, true));
    assert!(!c.poll_bot(true));
    let Command::Fork {
        slot: r_slot,
        commands: mut rq,
    } = q.try_recv().unwrap()
    else {
        panic!("expected Command::Fork for remote slot");
    };
    slot_ev(&mut c, r_slot, Event::Connecting(String::new()));
    slot_ev(&mut c, r_slot, Event::Connected);
    assert!(!c.poll_bot(true));
    let (r_list, r_params) = take_rpc(&mut rq, "session.list");
    assert_eq!(r_params["profile"], "default");
    slot_ev(
        &mut c,
        r_slot,
        Event::Result {
            id: r_list,
            result: Ok(found("r-root", "r-tip")),
        },
    );
    assert!(!c.poll_bot(true));
    let (r_res, _) = take_rpc(&mut rq, "session.resume");
    slot_ev(
        &mut c,
        r_slot,
        Event::Result {
            id: r_res,
            result: Ok(snap("r-tip", "r-sub")),
        },
    );
    assert!(c.poll_bot(true));
    assert_eq!(c.tabs.len(), 1);
    assert_eq!(c.tabs[0].profile, key);
    assert_eq!(c.tabs[0].bot_root.as_deref(), Some("r-root"));

    // While viewing the remote tab, opening a home agent checks home_phase() and succeeds.
    assert!(c.start_bot_mode("atlas", false));
    assert_eq!(c.bot_pending_foreground(), Some("atlas"));
}

fn open_bot_tab(c: &mut Client, q: &mut Queue, root: &str, tip: &str, sub: &str) {
    assert!(c.start_bot_mode("atlas", true));
    assert!(!c.poll_bot(true));
    let (list_id, _) = take_rpc(q, "session.list");
    c.event(Event::Result {
        id: list_id,
        result: Ok(found(root, tip)),
    });
    assert!(!c.poll_bot(true));
    let (res_id, _) = take_rpc(q, "session.resume");
    c.event(Event::Result {
        id: res_id,
        result: Ok(snap(tip, sub)),
    });
    assert!(c.poll_bot(true));
    while q.try_recv().is_ok() {}
}

#[test]
fn fronting_busy_bot_chat_defers_refresh_until_reply_ends_preserving_draft_and_parked_queue() {
    let (mut c, mut q) = owner();
    open_bot_tab(&mut c, &mut q, "bot-r", "bot-t", "bot-s");
    // Start a live turn, type an unsent draft, and hold a parked queued message.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.start",
            "session_id": "bot-t",
            "subscription_id": "bot-s",
            "seq": 1,
            "payload": {"turn_id": "t1"}
        }),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.delta",
            "session_id": "bot-t",
            "subscription_id": "bot-s",
            "seq": 2,
            "payload": {"turn_id": "t1", "text": "working..."}
        }),
    });
    assert!(c.chat.busy);
    c.draft = "keep my draft".into();
    c.queue.entries.push(queue::QueuedPrompt {
        id: "q-parked".into(),
        text: "keep parked".into(),
        ..Default::default()
    });
    c.queue.parked = true;
    while q.try_recv().is_ok() {}

    // Fronting while busy must NOT send session.resume mid-turn or disturb draft/queue/stream.
    c.refresh_bot_when_idle(0);
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert!(c.chat.busy);
    assert_eq!(c.draft, "keep my draft");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "keep parked");
    assert!(c.tabs[0].bot_refresh_deferred.is_some());

    // Once the reply ends (message.complete), the deferred refresh fires immediately (once),
    // leaving the draft and parked queue intact, and picks up an external cron/teammate write.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "session_id": "bot-t",
            "subscription_id": "bot-s",
            "seq": 3,
            "payload": {"turn_id": "t1", "text": "done"}
        }),
    });
    assert!(!c.chat.busy);
    let (res_id, res_params) = take_rpc(&mut q, "session.resume");
    assert_eq!(res_params["session_id"], "bot-t");
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert_eq!(c.draft, "keep my draft");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "keep parked");
    assert!(c.tabs[0].bot_refresh_deferred.is_none());

    // Delivering the refreshed snapshot brings in an external schedule/teammate write and still
    // preserves the unsent draft and parked queue entry.
    c.event(Event::Result {
        id: res_id,
        result: Ok(json!({
            "session_id": "bot-t",
            "stored_session_id": "bot-t",
            "subscription_id": "bot-s-2",
            "messages": [
                {"role": "assistant", "content": "cron delivered note"},
                {"role": "assistant", "content": "done"}
            ]
        })),
    });
    assert_eq!(c.draft, "keep my draft");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "keep parked");
    assert!(
        c.chat
            .rows
            .iter()
            .any(|r| r.text.contains("cron delivered note")),
        "refreshed snapshot must include external message"
    );

    // Sweeping again does not emit a duplicate refresh.
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());
}

#[test]
fn deferred_bot_refresh_waits_for_unparked_queue_applies_new_tip_and_dedups_on_manual_refresh() {
    let (mut c, mut q) = owner();
    open_bot_tab(&mut c, &mut q, "bot-r", "bot-t", "bot-s");
    c.chat.busy = true;
    c.queue.entries.push(queue::QueuedPrompt {
        id: "q-live".into(),
        text: "next queued".into(),
        ..Default::default()
    });
    c.queue.parked = false;

    // Defer with an updated lineage tip while busy + unparked queue is waiting.
    c.refresh_or_defer_bot_at(0, Some("bot-tip-2"));
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert_eq!(c.chat.stored, "bot-t", "stored tip waits until idle");

    // Busy clears while an unparked queued entry still awaits drain -> still wait.
    c.chat.busy = false;
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert_eq!(c.queue.entries.len(), 1);

    // Server-side queued count > 0 also waits.
    c.queue.entries.clear();
    c.chat.queued = 1;
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());

    // Once completely idle, poll_history flushes the deferred refresh against the new tip.
    c.chat.queued = 0;
    c.poll_history(|| {});
    let resumes = has_rpc(&mut q, "session.resume");
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0]["session_id"], "bot-tip-2");
    assert_eq!(c.chat.stored, "bot-tip-2");

    // If refresh_chat runs directly while a deferral is armed (e.g. replay gap), no duplicate fires.
    let (mut c2, mut q2) = owner();
    open_bot_tab(&mut c2, &mut q2, "bot-r", "bot-t", "bot-s");
    c2.chat.busy = true;
    c2.refresh_bot_when_idle(0);
    assert!(c2.tabs[0].bot_refresh_deferred.is_some());
    c2.refresh_chat();
    assert_eq!(has_rpc(&mut q2, "session.resume").len(), 1);
    assert!(c2.tabs[0].bot_refresh_deferred.is_none());
    c2.chat.busy = false;
    assert!(!c2.flush_deferred_bot_refreshes());
    // Clicking again while that same session.resume is already in flight does not arm a duplicate.
    assert!(c2.opening_tab(c2.tabs[0].view_id));
    c2.refresh_bot_when_idle(0);
    assert!(c2.tabs[0].bot_refresh_deferred.is_none());
}

#[test]
fn held_message_and_unconfirmed_retry_defer_bot_refresh_across_reconnect_and_run_once() {
    let (mut c, mut q) = owner();
    open_bot_tab(&mut c, &mut q, "bot-r", "bot-t", "bot-s");
    while q.try_recv().is_ok() {}

    // Backend restart drops connection; user sends a plain message which is held locally.
    c.phase = Phase::Lost;
    c.recovery.reason = "restarting".into();
    c.draft = "hold across restart".into();
    assert!(c.send_checked());
    assert!(c.draft.is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "hold across restart");
    assert!(has_rpc(&mut q, "session.send").is_empty());

    // Fronting the agent card arms a deferred refresh instead of dropping/resuming offline.
    c.refresh_bot_when_idle(0);
    assert!(c.tabs[0].bot_refresh_deferred.is_some());
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());

    // Socket comes back while restart flag is still active and queue is held: still blocked.
    c.phase = Phase::Online;
    c.chat.queue_held = true;
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert_eq!(c.queue.entries.len(), 1);

    // Restart clears, but message remains held (`queue_held = true`): still blocked.
    c.recovery.reason.clear();
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());
    assert_eq!(c.queue.entries.len(), 1);

    // Held queue clears, leaving a retained unconfirmed submission id and retry flag: still blocked.
    c.queue.entries.clear();
    c.chat.queue_held = false;
    c.queue.kept.items.push(queue::delivery::Unconfirmed {
        submission: "sub-1".into(),
        text: "retry me".into(),
        files: vec![],
        source: None,
    });
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());

    // Once the unconfirmed retry clears, deferred refresh fires exactly once and never repeats.
    c.queue.kept.items.clear();
    assert!(c.flush_deferred_bot_refreshes());
    assert_eq!(has_rpc(&mut q, "session.resume").len(), 1);
    assert!(c.tabs[0].bot_refresh_deferred.is_none());
    assert!(!c.flush_deferred_bot_refreshes());
    assert!(has_rpc(&mut q, "session.resume").is_empty());
}

#[test]
fn in_place_bot_open_preserves_tab_with_locally_held_restart_message() {
    let (mut c, mut q) = owner();
    c.tabs[0].chat.id = "chat-1".into();
    c.tabs[0].chat.stored = "chat-1".into();
    let src_view = c.tabs[0].view_id;
    c.recovery.reason = "restarting".into();
    c.draft = "do not drop".into();
    assert!(c.send_checked());
    assert!(c.draft.is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    while q.try_recv().is_ok() {}

    // Attempting in-place replacement must open a new tab instead of overwriting the held queue.
    c.place_bot_tab(src_view, true);
    assert_eq!(c.tabs.len(), 2);
    assert_eq!(c.tabs[0].view_id, src_view);
    assert_eq!(c.tabs[0].queue.entries.len(), 1);
    assert_eq!(c.tabs[0].queue.entries[0].text, "do not drop");
}
