//! A held server turn and a local Steer with no delivery confirmation share the queue.
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};
use gpui::{Keystroke, TestAppContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::queue::QueuedPrompt;
use wings_protocol::core::{Chat, Client, Phase};

fn rpc(rx: &mut UnboundedReceiver<Command>, expected: &str) -> (u64, Value) {
    let Ok(Command::Rpc { id, method, params }) = rx.try_recv() else {
        panic!("expected {expected}");
    };
    assert_eq!(method, expected);
    (id, params)
}

#[gpui::test]
fn held_owner_shortcut_keeps_unconfirmed_local_until_its_own_next(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Connecting;
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true}}),
    });
    c.phase = Phase::Online;
    c.chat = Chat::snapshot(&json!({"session_id":"live", "stored_session_id":"stored",
        "replay_epoch":"ep", "last_sequence":5, "execution_generation":7, "running":true}));
    c.queue.entries.push(QueuedPrompt {
        id: "row".into(),
        text: "local".into(),
        ..Default::default()
    });
    assert!(c.steer_queued_now("row"));
    let (id, params) = rpc(&mut rx, "session.steer");
    assert_eq!(
        params,
        json!({"session_id":"live","profile":"default","text":"local","execution_generation":7})
    );
    c.event(Event::Result {
        id,
        result: Ok(json!({"status":"unknown"})),
    });
    let (id, params) = rpc(&mut rx, "session.resume");
    assert_eq!(params["session_id"], "stored");
    let snapshot = json!({
        "session_id":"live", "stored_session_id":"stored", "subscription_id":"sub",
        "replay_epoch":"ep", "last_sequence":9,"execution_generation":7, "running":false,
        "queue_held":true, "pending":[{"admission_id":"server","status":"queued","text":"owner"}],
        "messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"done"}]
    });
    c.event(Event::Result {
        id,
        result: Ok(snapshot),
    });
    let opts = RuntimeOptions {
        state_preset: Some("empty".into()),
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        );
        ws.project_client_now(cx);
        ws
    });
    win.update(cx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus, cx);
        assert!(ws.guarded_shortcut_clear());
        assert!(ws.is_live_mode());
        assert!(ws.workspace.composer.queue_ui.paused);
        assert_eq!(ws.workspace.composer.queued_messages.len(), 2);
        let c = &cx.global::<Pcg>().0;
        assert!(!c.opening() && !c.chat.busy && c.chat.queue_held);
    })
    .unwrap();
    cx.run_until_parked();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { method, .. } = cmd else {
            panic!("unexpected command")
        };
        assert!(
            matches!(
                method.as_str(),
                "config.get" | "approval.pending" | "session.control.read" | "subagent.list"
            ),
            "{method}"
        );
    }
    let shortcut = |cx: &mut TestAppContext| {
        let os = cx.update(|cx| cx.platform_info().os);
        let key = Keystroke::parse_with_os("secondary-shift-k", os).unwrap();
        cx.dispatch_keystroke(win.into(), key);
        cx.run_until_parked();
    };
    shortcut(cx);
    let (id, params) = rpc(&mut rx, "prompt.resume_queue");
    assert_eq!(params, json!({"session_id":"live","profile":"default"}));
    win.update(cx, |ws, _, cx| {
        assert!(ws.workspace.composer.queue_ui.paused);
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(!c.chat.queue_held && c.queue.parked);
        c.event(Event::Result {
            id,
            result: Ok(json!({"queue_held":false})),
        });
        for (seq, kind, payload) in [
            (
                10,
                "session.info",
                json!({"running":true,"execution_generation":8,"queue_held":false,"pending":[]}),
            ),
            (11, "message.complete", json!({"text":"done"})),
        ] {
            c.event(Event::Notification {
                method: "event".into(),
                params: json!({
                    "type":kind, "session_id":"live", "replay_epoch":"ep", "seq":seq,
                    "execution_generation":8, "payload":payload
                }),
            });
        }
        ws.project_client_now(cx);
    })
    .unwrap();
    // Completion refreshes the session lists but must not submit the local row.
    for scope in ["stored", "live"] {
        let (_, params) = rpc(&mut rx, "session.list");
        assert_eq!(params["scope"], scope);
    }
    assert!(rx.is_empty());
    win.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.idle() && !c.chat.queue_held && c.queue.parked);
        let composer = &ws.workspace.composer;
        assert!(composer.queue_ui.paused);
        assert_eq!(composer.queued_messages.len(), 1);
        assert_eq!(composer.queued_messages[0].id, "row");
    })
    .unwrap();
    // With the owner gone the same key explicitly targets the local head.
    shortcut(cx);
    let (_, params) = rpc(&mut rx, "prompt.submit");
    assert_eq!(
        params,
        json!({"session_id":"live","profile":"default","submission_id":"row","text":"local","queued":true})
    );
    assert!(rx.is_empty());
}
