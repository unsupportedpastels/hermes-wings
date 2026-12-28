//! Wire-compatibility regression tests against `c78524ca` (`1.0.4`) canonical contracts
//! (`extra="forbid"` / `4001 invalid_params`), attached-session stream framing, and catalog reload.
use super::*;
use crate::api::{Command, Connection, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn online_attached(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: profile.into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "execution_generation": 2,
            "revision": 4,
            "last_sequence": 5,
            "running": false,
            "messages": [
                {"role": "user", "text": "hi", "row_id": 10},
                {"role": "assistant", "text": "hello", "row_id": 11},
            ],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn assert_keys_subset(params: &Value, allowed: &[&str]) {
    let obj = params.as_object().expect("params object");
    for key in obj.keys() {
        assert!(
            allowed.contains(&key.as_str()),
            "unexpected param key {key:?} in {params}"
        );
    }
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

#[test]
fn model_and_create_omit_empty_provider_and_confirm_and_reject_empty_model() {
    let (mut c, mut rx) = online_attached("default");
    c.model(
        Model {
            provider: "   ".into(),
            model: "gpt-test".into(),
        },
        Some("  ".into()),
    );
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "session.mutate");
    assert_keys_subset(
        &rpcs[0].2,
        &[
            "session_id",
            "request_id",
            "operation",
            "expected_revision",
            "expected_generation",
            "payload",
            "profile",
        ],
    );
    assert_eq!(rpcs[0].2["operation"], "model");
    assert_eq!(rpcs[0].2["payload"], json!({"model": "gpt-test"}));

    // Empty model is ignored on an attached session rather than sent for 4001.
    c.model(
        Model {
            provider: "nous".into(),
            model: " ".into(),
        },
        None,
    );
    assert!(drain_rpcs(&mut rx).is_empty());

    // Blank draft session.create omits empty provider.
    c.new_tab();
    c.chat.model = Model {
        provider: String::new(),
        model: "gpt-test".into(),
    };
    c.draft = "first".into();
    c.send();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "session.create");
    assert_eq!(rpcs[0].2["model"], "gpt-test");
    assert!(rpcs[0].2.get("provider").is_none());
}

#[test]
fn stop_and_clarify_emit_only_canonical_keys_without_hold_when_unsupported() {
    let (mut c, mut rx) = online_attached("default");
    c.chat.busy = true;
    c.chat.hold_supported = false;
    c.stop();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs[0].1, "session.interrupt");
    assert_keys_subset(
        &rpcs[0].2,
        &["session_id", "execution_generation", "profile"],
    );
    assert!(rpcs[0].2.get("hold_queue").is_none());

    // Clear pending stop, enable hold_supported, and verify hold_queue is gated on it.
    let stop_id = rpcs[0].0;
    c.event(Event::Result {
        id: stop_id,
        result: Ok(json!({})),
    });
    c.chat.hold_supported = true;
    c.stop();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs[0].2["hold_queue"], true);

    // Canonical clarify.respond emits closed key set {session_id, execution_generation, prompt_id, answer, profile}.
    c.chat
        .ask(json!("c1"), Some(2), false, json!({"question": "ok?"}));
    let dec = c.decision().unwrap();
    c.answer_for(&dec, "yes");
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs[0].1, "clarify.respond");
    assert_eq!(
        rpcs[0].2,
        json!({
            "session_id": "s1",
            "prompt_id": "c1",
            "execution_generation": 2,
            "answer": "yes",
            "profile": "default",
        })
    );
}

#[test]
fn rewind_refuses_unsaved_rows_and_failed_mutate_does_not_submit() {
    let (mut c, mut rx) = online_attached("default");
    let view = c.view_id;
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-1",
            "execution_generation": 2,
            "revision": 4,
            "messages": [
                {"role": "user", "text": "unsaved"},
                {"role": "assistant", "text": "reply"},
                {"role": "user", "text": "zero", "row_id": 0},
            ],
        }),
        false,
    );
    let _ = drain_rpcs(&mut rx);
    c.edit_message(view, 0, "edited".into(), false);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(c.chat.rows.len(), 3);
    assert!(c.error.contains("not saved yet"));

    c.error.clear();
    c.edit_message(view, 2, "edited zero".into(), false);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(c.error.contains("not saved yet"));

    c.error.clear();
    c.regenerate_turn(view, 1, false);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(c.error.contains("not saved yet"));

    // Failed session.mutate(rewind) must not send prompt.submit; it restores draft, refreshes, and sets error.
    let (mut c, mut rx) = online_attached("default");
    let view = c.view_id;
    c.edit_message(view, 0, "rewritten".into(), false);
    let mutate = drain_rpcs(&mut rx);
    assert_eq!(mutate.len(), 1);
    assert_eq!(mutate[0].1, "session.mutate");
    c.event(Event::Result {
        id: mutate[0].0,
        result: Err("revision_conflict".into()),
    });
    let after = drain_rpcs(&mut rx);
    assert!(
        after.iter().all(|(_, m, _)| m != "prompt.submit"),
        "must not submit after failed rewind: {after:?}"
    );
    assert!(after.iter().any(|(_, m, _)| m == "session.resume"));
    assert!(!c.chat.busy);
    assert_eq!(c.draft, "rewritten");
    assert!(c.error.contains("revision_conflict"));
}

#[test]
fn attached_reasoning_and_tool_start_arm_busy_and_block_premature_drain() {
    for (kind, payload) in [
        ("reasoning.delta", json!({"text": "thinking"})),
        ("reasoning.available", json!({"text": "thought"})),
        ("tool.start", json!({"tool_id": "t1", "name": "terminal"})),
    ] {
        let (mut c, mut rx) = online_attached("default");
        assert!(!c.chat.busy);
        c.chat.queued_submission = true;
        c.queue.entries.push(queue::QueuedPrompt {
            id: "q1".into(),
            text: "queued follow-up".into(),
            attachments: vec![],
            expanded: false,
            reply_to: None,
        });
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": kind,
                "session_id": "s1",
                "subscription_id": "sub-1",
                "replay_epoch": "ep-1",
                "execution_generation": 2,
                "seq": 6,
                "payload": payload,
            }),
        });
        assert!(c.chat.busy, "{kind} must set chat.busy = true");
        assert!(!c.chat.queued_submission, "{kind} clears queued_submission");
        assert_eq!(
            c.queue.entries.len(),
            1,
            "{kind} must not prematurely auto-drain queue"
        );
        assert!(drain_rpcs(&mut rx).is_empty());
    }

    // Stale/foreign/empty/tool.complete frames must NOT flip chat.busy to true.
    for (label, frame) in [
        (
            "stale seq",
            json!({"type":"reasoning.delta","session_id":"s1","seq":5,"payload":{"text":"x"}}),
        ),
        (
            "stale generation",
            json!({"type":"reasoning.delta","session_id":"s1","seq":6,"execution_generation":1,"payload":{"text":"x"}}),
        ),
        (
            "wrong subscription",
            json!({"type":"tool.start","session_id":"s1","subscription_id":"sub-other","seq":6,"payload":{"tool_id":"t1","name":"terminal"}}),
        ),
        (
            "foreign profile",
            json!({"type":"tool.start","session_id":"s1","profile":"other","seq":6,"payload":{"tool_id":"t1","name":"terminal"}}),
        ),
        (
            "empty reasoning",
            json!({"type":"reasoning.delta","session_id":"s1","seq":6,"payload":{"text":""}}),
        ),
        (
            "tool.complete",
            json!({"type":"tool.complete","session_id":"s1","seq":6,"payload":{"tool_id":"t1","name":"terminal"}}),
        ),
        (
            "prompt.suggestion",
            json!({"type":"prompt.suggestion","session_id":"s1","seq":6,"payload":{"text":"next?","turn_id":"turn-1"}}),
        ),
    ] {
        let (mut c, _rx) = online_attached("default");
        c.event(Event::Notification {
            method: "event".into(),
            params: frame,
        });
        assert!(!c.chat.busy, "{label} must leave chat.busy false");
    }
}

#[test]
fn model_catalog_changed_and_initial_resume_reload_models() {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let boot = drain_rpcs(&mut rx);
    assert!(
        boot.iter()
            .any(|(_, m, p)| m == "model.options" && p.get("session_id").is_none())
    );

    // Foreign profile model_catalog.changed is ignored.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "model_catalog.changed", "profile": "other", "payload": {}}),
    });
    assert!(drain_rpcs(&mut rx).is_empty());

    // In-scope model_catalog.changed reloads even while an earlier model.options is still pending.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "model_catalog.changed", "payload": {}}),
    });
    let reloaded = drain_rpcs(&mut rx);
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0].1, "model.options");
    assert!(reloaded[0].2.get("refresh").is_none());

    // Opening a session with a model whose provider is absent from model_catalog
    // (chat.id: "" -> "s-gem") reloads model.options with session_id once.
    c.open_session("s-gem");
    let resume_id = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .expect("session.resume")
        .0;
    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "s-gem",
            "stored_session_id": "s-gem",
            "subscription_id": "sub-g",
            "execution_generation": 1,
            "model": "gemini-2.5-pro",
            "provider": "gemini",
            "messages": [],
        })),
    });
    let after_first = drain_rpcs(&mut rx);
    // `install_snapshot` sends Action::Capabilities; Action::Resume also sends Action::Models
    // (so 2 session-scoped `model.options` calls land, superseding connect's sessionless read).
    let scoped: Vec<_> = after_first
        .iter()
        .filter(|(_, m, p)| m == "model.options" && p["session_id"] == "s-gem")
        .collect();
    assert_eq!(
        scoped.len(),
        2,
        "expected Capabilities + session-scoped Models after initial resume: {after_first:?}"
    );
    // Complete pending model.options, then refresh the already-attached session: no extra Action::Models reload.
    for (id, m, _) in after_first {
        if m == "model.options" {
            c.event(Event::Result {
                id,
                result: Ok(
                    json!({"providers": [{"slug": "gemini", "models": ["gemini-2.5-pro"]}]}),
                ),
            });
        }
    }
    assert!(c.model_catalog.iter().any(|p| p.slug == "gemini"));
    c.refresh_chat();
    let resume2 = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .expect("second session.resume")
        .0;
    c.event(Event::Result {
        id: resume2,
        result: Ok(json!({
            "session_id": "s-gem",
            "stored_session_id": "s-gem",
            "subscription_id": "sub-g2",
            "execution_generation": 1,
            "model": "gemini-2.5-pro",
            "provider": "gemini",
            "messages": [],
        })),
    });
    let after_second = drain_rpcs(&mut rx);
    assert!(
        !c.models_loading(),
        "re-resuming an already-attached session must not emit a duplicate Action::Models: {after_second:?}"
    );
    // Only Action::Capabilities (1) — not Action::Models (2) — may be emitted by install_snapshot.
    assert!(
        after_second
            .iter()
            .filter(|(_, m, _)| m == "model.options")
            .count()
            <= 1
    );
}
