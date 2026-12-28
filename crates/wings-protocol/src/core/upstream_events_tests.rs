use super::*;
use crate::api::{Command, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn online_client() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "synth-ev-tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.pending.clear();
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "execution_generation": 2,
            "seq": 10,
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn push(c: &mut Client, params: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
}

#[test]
fn canonical_upstream_event_set_excludes_rpcs_and_already_wired() {
    let handled = [
        "moa.aggregating",
        "moa.phase",
        "moa.progress",
        "moa.reference",
        "browser.progress",
        "bot_relay.outbox.pending",
        "display.install.done",
        "display.install.log",
        "review.summary",
        "preview.open",
        "preview.close",
        "preview.restart.progress",
        "preview.restart.complete",
        "pane.reveal",
        "tip.show",
        "plugin.card",
        "voice.interrupted",
        "voice.partial",
        "voice.status",
        "voice.transcript",
        "free_tier.challenge",
        "onboarding.ended",
        "setup.ready",
    ];
    for kind in handled {
        assert!(Client::is_upstream_event(kind), "missing {kind}");
    }
    for excluded in [
        "rollback.session_diff",
        "message.reaction",
        "wake.detected",
        "model_catalog.changed",
        "device.authorize",
        "preview.act",
        "plugin.request",
        "session.export",
        "session.account_usage",
        "display.in_app_tips",
        "session.started",
        "bot_relay.cancel",
        "bot_relay.settle",
    ] {
        assert!(
            !Client::is_upstream_event(excluded),
            "unexpected {excluded}"
        );
    }
}

#[test]
fn setup_events_of_the_installation_count_from_every_agent() {
    let (mut c, _rx) = online_client();
    for kind in ["free_tier.challenge", "onboarding.ended", "setup.ready"] {
        push(
            &mut c,
            json!({"type":kind,"profile":"another","payload":{}}),
        );
        let seen = c.take_upstream_events().len();
        assert_eq!(seen, usize::from(kind != "setup.ready"), "{kind}");
        push(&mut c, json!({"type":kind,"payload":{}}));
        assert_eq!(c.take_upstream_events().len(), 1, "{kind}");
    }
}

#[test]
fn moa_events_update_reasoning_disclosure_matching_desktop() {
    let (mut c, _rx) = online_client();
    push(
        &mut c,
        json!({"type":"moa.progress","session_id":"s1","seq":11,"payload":{"label":"m-a","refs_done":1,"refs_total":2}}),
    );
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].role, "reasoning");
    assert_eq!(c.chat.rows[0].text, "◇ MoA refs 1/2 — m-a\n");

    push(
        &mut c,
        json!({"type":"moa.progress","session_id":"s1","seq":12,"payload":{"label":"m-b","refs_done":2,"refs_total":2}}),
    );
    assert_eq!(
        c.chat.rows[0].text,
        "◇ MoA refs 1/2 — m-a\n◇ MoA refs 2/2 — m-b\n"
    );

    push(
        &mut c,
        json!({"type":"moa.phase","session_id":"s1","seq":13,"payload":{"phase":"aggregator"}}),
    );
    assert!(c.chat.rows[0].text.ends_with("◇ MoA aggregating…\n"));

    // First reference replaces the progress trail; second appends.
    push(
        &mut c,
        json!({"type":"moa.reference","session_id":"s1","seq":14,"payload":{"label":"m-a","index":1,"count":2,"text":"alpha"}}),
    );
    assert_eq!(c.chat.rows[0].text, "◇ Reference 1/2 — m-a\nalpha\n\n");

    push(
        &mut c,
        json!({"type":"moa.reference","session_id":"s1","seq":15,"payload":{"label":" ","index":2,"count":2,"text":"beta"}}),
    );
    assert_eq!(
        c.chat.rows[0].text,
        "◇ Reference 1/2 — m-a\nalpha\n\n◇ Reference 2/2 — reference\nbeta\n\n"
    );

    // moa.aggregating does not mutate the transcript.
    let before = c.chat.rows[0].text.clone();
    push(
        &mut c,
        json!({"type":"moa.aggregating","session_id":"s1","seq":16,"payload":{"aggregator":"agg"}}),
    );
    assert_eq!(c.chat.rows[0].text, before);
    assert_eq!(c.take_upstream_events().len(), 6);
}

#[test]
fn review_summary_plugin_card_and_browser_progress_dedupe_and_fence() {
    let (mut c, _rx) = online_client();

    push(
        &mut c,
        json!({"type":"browser.progress","session_id":"s1","seq":11,"payload":{"message":"Connecting CDP","level":"info"}}),
    );
    assert_eq!(c.chat.status, "Connecting CDP");

    // Stale seq is dropped without updating status or queuing.
    push(
        &mut c,
        json!({"type":"browser.progress","session_id":"s1","seq":11,"payload":{"message":"Old","level":"info"}}),
    );
    assert_eq!(c.chat.status, "Connecting CDP");

    // review.summary strips leading non-alphanumeric prefix and dedupes even at seq 0.
    push(
        &mut c,
        json!({"type":"review.summary","session_id":"s1","payload":{"text":"* Saved skill"}}),
    );
    push(
        &mut c,
        json!({"type":"review.summary","session_id":"s1","replayed":true,"payload":{"text":"* Saved skill"}}),
    );
    push(
        &mut c,
        json!({"type":"review.summary","session_id":"s1","payload":{"text":"   "}}),
    );
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "review:Saved skill");

    // plugin.card dedupes by (plugin_id, card_id).
    let card = json!({"type":"plugin.card","session_id":"s1","payload":{"plugin_id":"p1","card_id":"c1","text":"Card body"}});
    push(&mut c, card.clone());
    push(&mut c, card);
    assert_eq!(c.chat.rows.len(), 2);
    assert_eq!(c.chat.rows[1].text, "Card body");

    // Wrong subscription, replay_epoch, execution_generation, or foreign profile are rejected.
    for bad in [
        json!({"type":"review.summary","session_id":"s1","subscription_id":"sub-other","payload":{"text":"bad1"}}),
        json!({"type":"review.summary","session_id":"s1","replay_epoch":"ep-old","payload":{"text":"bad2"}}),
        json!({"type":"review.summary","session_id":"s1","execution_generation":1,"payload":{"text":"bad3"}}),
        json!({"type":"review.summary","session_id":"s1","profile":"other","payload":{"text":"bad4"}}),
        json!({"type":"review.summary","session_id":"s1","payload":{"profile":"other","text":"bad5"}}),
        json!({"type":"review.summary","session_id":"unopened","payload":{"text":"bad6"}}),
    ] {
        push(&mut c, bad);
    }
    assert_eq!(c.chat.rows.len(), 2);
    let types: Vec<String> = c
        .take_upstream_events()
        .into_iter()
        .map(|v| v["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(types, ["browser.progress", "review.summary", "plugin.card"]);
}

#[test]
fn display_install_preview_pane_voice_and_bot_relay_events() {
    let (mut c, _rx) = online_client();

    // Foreign profile_key is rejected.
    push(
        &mut c,
        json!({"type":"display.install.log","payload":{"profile_key":"other","line":"skip"}}),
    );
    push(
        &mut c,
        json!({"type":"display.install.done","payload":{"profile_key":"other","code":0,"status":{"status":"running"}}}),
    );
    assert!(c.agent_screens.is_empty());
    assert_eq!(c.upstream_event_count(), 0);

    // Non-zero exit code records the event without marking the screen Live.
    push(
        &mut c,
        json!({"type":"display.install.done","payload":{"profile_key":"default","code":1,"status":{"status":"running"}}}),
    );
    assert!(c.agent_screens.is_empty());
    assert_eq!(
        c.take_upstream_events_for_type("display.install.done")
            .len(),
        1
    );

    push(
        &mut c,
        json!({"type":"display.install.log","payload":{"profile_key":"default","line":"installing..."}}),
    );
    push(
        &mut c,
        json!({"type":"display.install.done","payload":{"profile_key":"default","code":0,"status":{"status":"running"}}}),
    );
    assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Live));

    // on_screen reflects whether the session is the selected tab on this slot.
    push(
        &mut c,
        json!({"type":"preview.open","session_id":"s1","payload":{"url":"http://127.0.0.1:4000"}}),
    );
    push(
        &mut c,
        json!({"type":"pane.reveal","session_id":"bg-sess","payload":{"pane":"preview"}}),
    );
    push(
        &mut c,
        json!({"type":"preview.close","session_id":"s1","payload":{}}),
    );
    push(
        &mut c,
        json!({"type":"preview.restart.progress","payload":{"task_id":"t1","text":"booting"}}),
    );
    push(
        &mut c,
        json!({"type":"preview.restart.complete","payload":{"task_id":"t1","text":"ready"}}),
    );
    push(
        &mut c,
        json!({"type":"preview.restart.progress","payload":{"task_id":"","text":"skip"}}),
    );

    // Voice events.
    push(
        &mut c,
        json!({"type":"voice.status","payload":{"state":"listening"}}),
    );
    push(
        &mut c,
        json!({"type":"voice.partial","payload":{"text":"hel"}}),
    );
    push(
        &mut c,
        json!({"type":"voice.transcript","payload":{"text":"hello","typed":false}}),
    );
    push(
        &mut c,
        json!({"type":"voice.interrupted","session_id":"s1","payload":{}}),
    );

    // bot_relay.outbox.pending coalesces identical pending entries.
    push(
        &mut c,
        json!({"type":"bot_relay.outbox.pending","payload":{}}),
    );
    push(
        &mut c,
        json!({"type":"bot_relay.outbox.pending","payload":{}}),
    );
    assert_eq!(
        c.take_upstream_events_for_type("bot_relay.outbox.pending")
            .len(),
        1
    );

    let opened = c.take_upstream_events_for_type("preview.open");
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0]["on_screen"], json!(true));
    let revealed = c.take_upstream_events_for_type("pane.reveal");
    assert_eq!(revealed.len(), 1);
    assert_eq!(revealed[0]["on_screen"], json!(false));

    // Remaining: log, done, preview.close, restart.progress, restart.complete, 4 voice events = 9.
    assert_eq!(c.take_upstream_events().len(), 9);
    assert_eq!(c.upstream_event_count(), 0);
}

#[test]
fn disconnect_reconnect_and_ring_cap_fence_stale_events() {
    let (mut c, mut rx) = online_client();

    // Ring buffer caps at MAX_EVENTS, keeping newest.
    for i in 0..(MAX_EVENTS + 10) {
        push(
            &mut c,
            json!({"type":"voice.partial","payload":{"text": format!("p{i}")}}),
        );
    }
    assert_eq!(c.upstream_event_count(), MAX_EVENTS);
    let drained = c.take_upstream_events();
    assert_eq!(drained[0]["payload"]["text"], json!("p10"));
    assert_eq!(
        drained[MAX_EVENTS - 1]["payload"]["text"],
        json!(format!("p{}", MAX_EVENTS + 9))
    );

    // pending_starts > 0 drops notifications.
    c.pending_starts = 1;
    push(
        &mut c,
        json!({"type":"voice.status","payload":{"state":"idle"}}),
    );
    assert_eq!(c.upstream_event_count(), 0);
    c.pending_starts = 0;

    // Secondary slot survives root disconnect while root events are pruned.
    c.set_agents_for_test(vec!["default".into(), "beta".into()]);
    let beta = c.ensure_agent("beta").expect("fork beta");
    let _beta_rx = match rx.try_recv() {
        Ok(Command::Fork { commands, .. }) => commands,
        _ => panic!("expected Fork"),
    };
    let to_beta = |ev| Event::Agent {
        slot: beta,
        event: Box::new(ev),
    };
    c.event(to_beta(Event::Connecting(String::new())));
    c.event(to_beta(Event::Connected));

    push(
        &mut c,
        json!({"type":"voice.status","payload":{"state":"root-live"}}),
    );
    c.event(to_beta(Event::Notification {
        method: "event".into(),
        params: json!({"type":"voice.status","payload":{"state":"beta-live"}}),
    }));
    // Unscoped preview.open on background slot is not on screen while slot 0 is selected.
    c.event(to_beta(Event::Notification {
        method: "event".into(),
        params: json!({"type":"preview.open","payload":{"url":"http://127.0.0.1:5000"}}),
    }));
    assert_eq!(c.upstream_event_count(), 3);

    c.event(Event::Disconnected("root-drop".into()));
    let remaining = c.take_upstream_events();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0]["profile"], json!("beta"));
    assert_eq!(remaining[1]["on_screen"], json!(false));

    // Reconnecting root drops any event queued prior to the new epoch.
    c.dial();
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    push(
        &mut c,
        json!({"type":"voice.status","payload":{"state":"before-reconnect"}}),
    );
    assert_eq!(c.upstream_event_count(), 1);
    c.event(Event::Disconnected("drop-2".into()));
    c.dial();
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(c.upstream_event_count(), 0);
    push(
        &mut c,
        json!({"type":"voice.status","payload":{"state":"before-clear"}}),
    );
    c.clear_upstream_events();
    assert_eq!(c.upstream_event_count(), 0);
}

#[test]
fn buffered_session_events_replay_once_after_attach_without_duplicating_globals() {
    let (mut c, mut rx) = online_client();
    let view = c.view_id;
    c.refresh_chat();
    assert!(c.opening_tab(view));
    let mut resume_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.resume"
        {
            resume_id = Some(id);
        }
    }
    let resume_id = resume_id.expect("session.resume rpc");

    let live_card = json!({
        "type": "plugin.card",
        "session_id": "s1",
        "subscription_id": "sub-2",
        "replay_epoch": "ep-2",
        "seq": 11,
        "payload": {"plugin_id": "p1", "card_id": "c-live", "text": "Card during attach"}
    });
    let stale_card = json!({
        "type": "plugin.card",
        "session_id": "s1",
        "subscription_id": "sub-2",
        "replay_epoch": "ep-2",
        "seq": 10,
        "payload": {"plugin_id": "p1", "card_id": "c-stale", "text": "Stale card"}
    });
    let reveal = json!({
        "type": "pane.reveal",
        "session_id": "s1",
        "subscription_id": "sub-2",
        "replay_epoch": "ep-2",
        "seq": 12,
        "payload": {"pane": "preview"}
    });
    push(&mut c, live_card.clone());
    push(&mut c, stale_card);
    push(&mut c, reveal);
    assert!(c.chat.rows.is_empty());
    assert_eq!(c.upstream_event_count(), 0);
    assert_eq!(c.early.len(), 3);

    // Global notifications run once on receipt even when tagged with an opening session_id.
    push(
        &mut c,
        json!({"type": "display.install.log", "session_id": "s1", "payload": {"profile_key": "default", "line": "step 1"}}),
    );
    push(
        &mut c,
        json!({"type": "bot_relay.outbox.pending", "session_id": "s1", "payload": {"count": 1}}),
    );
    let globals: Vec<String> = c
        .take_upstream_events()
        .into_iter()
        .map(|v| v["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(globals, ["display.install.log", "bot_relay.outbox.pending"]);

    // Completing attach replays buffered frames through dispatch_frame before Chat::receive.
    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-2",
            "replay_epoch": "ep-2",
            "execution_generation": 2,
            "seq": 10,
            "messages": [],
        })),
    });
    assert!(!c.opening_tab(view));
    assert!(c.early.is_empty());
    assert_eq!(c.chat.seq, 12);
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "Card during attach");
    let replayed = c.take_upstream_events();
    let types: Vec<&str> = replayed
        .iter()
        .map(|v| v["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["plugin.card", "pane.reveal"]);
    assert_eq!(replayed[1]["on_screen"], json!(true));

    // Retries (same seq, newer seq with same card_id, or direct dispatch_frame) never duplicate.
    push(&mut c, live_card.clone());
    push(
        &mut c,
        json!({
            "type": "plugin.card",
            "session_id": "s1",
            "subscription_id": "sub-2",
            "replay_epoch": "ep-2",
            "seq": 13,
            "payload": {"plugin_id": "p1", "card_id": "c-live", "text": "Card during attach"}
        }),
    );
    c.dispatch_frame(
        Event::Notification {
            method: "event".into(),
            params: live_card,
        },
        c.next_id,
    );
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.upstream_event_count(), 0);

    // Session-bound notifications drop when pending_starts > 0 or through < tab.binding.
    let newer = json!({
        "type": "plugin.card",
        "session_id": "s1",
        "subscription_id": "sub-2",
        "replay_epoch": "ep-2",
        "seq": 14,
        "payload": {"plugin_id": "p1", "card_id": "c-new", "text": "Should drop"}
    });
    c.pending_starts = 1;
    push(&mut c, newer.clone());
    c.pending_starts = 0;
    c.dispatch_frame(
        Event::Notification {
            method: "event".into(),
            params: newer,
        },
        resume_id.saturating_sub(1),
    );
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.upstream_event_count(), 0);
}
