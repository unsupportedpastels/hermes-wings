//! GPUI tests for the delayed calm reconnecting notice while an online painted chat
//! is reopening (`opening_tab` > 2 s) and for its immediate transition on resume/failure.
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ConnectionNotice;
use wings_i18n::generated::strings;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};

use super::PAUSED_NOTICE_DELAY;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

pub(crate) fn finish_sess_1_resume_and_reopen(
    c: &mut Client,
    resume_id: u64,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> u64 {
    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "sess-1",
            "stored_session_id": "sess-1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "last_sequence": 2,
            "revision": 1,
            "execution_generation": 1,
            "running": false,
            "messages": [
                {"id": "m1", "role": "user", "content": "hello"},
                {"id": "m2", "role": "assistant", "content": "world"},
            ],
        })),
    });
    while rx.try_recv().is_ok() {}
    c.tabs[0].chat.rows[0].key
}

pub(crate) fn take_resume(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> u64 {
    std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
            _ => None,
        })
        .expect("session.resume RPC")
}

#[gpui::test]
fn online_slow_reopen_queues_send_and_reports_slow_response_after_two_seconds(
    cx: &mut TestAppContext,
) {
    opening_stop(cx, true);
}

#[gpui::test]
fn online_slow_reopen_idle_stop_returns_the_message(cx: &mut TestAppContext) {
    opening_stop(cx, false);
}

fn opening_stop(cx: &mut TestAppContext, running: bool) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    let subagents: Vec<_> = (1..=15)
        .map(|i| json!({"id": format!("sub-{i:02}"), "goal": "work", "status": "running"}))
        .collect();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.phase = Phase::Online;
        client.open_session("long-6500");
        let open_id = take_resume(&mut rx);
        client.event(Event::Result {
            id: open_id,
            result: Ok(json!({
                "session_id": "long-6500",
                "stored_session_id": "long-6500",
                "subscription_id": "sub-live",
                "replay_epoch": "ep-1",
                "last_sequence": 6500,
                "revision": 10,
                "execution_generation": 4,
                "running": running,
                "messages": [{"id": "m1", "role": "assistant", "content": "painted tail"}],
                "subagents": subagents,
            })),
        });
        while rx.try_recv().is_ok() {}
        // Trigger an in-flight `session.resume` while the socket remains Online.
        client.refresh_chat();
        assert!(client.opening_tab(client.tabs[0].view_id));
        cx.set_global(Pcg(client));
    });
    let resume_id = take_resume(&mut rx);
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    // Quiet window: a direct send remains forbidden, but Enter puts text into the local FIFO.
    win.update(&mut v, |ws, w, cx| {
        assert!(!ws.workspace.composer.send_disabled);
        assert_eq!(ws.workspace.composer.connection_notice, None);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.draft = "wait while reopening".into();
            assert!(!g.0.send_checked());
            assert_eq!(g.0.draft, "wait while reopening");
        });
        ws.workspace.composer.text = "wait while reopening".into();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("wait while reopening", cx));
        ws.handle_composer_action_in(wings_composer::model::ComposerAction::Submit, w, cx);
        assert!(ws.workspace.composer.text.is_empty());
        let tab = &cx.global::<Pcg>().0.tabs[0];
        assert_eq!(tab.queue.entries[0].text, "wait while reopening");
        assert!(tab.draft.is_empty());
        assert!(ws.workspace.composer.busy);
        ws.handle_composer_action_in(wings_composer::model::ComposerAction::Stop, w, cx);
        assert_eq!(ws.workspace.composer.text, "wait while reopening");
        assert!(cx.global::<Pcg>().0.tabs[0].queue.entries.is_empty());
    })
    .unwrap();

    v.executor().advance_clock(PAUSED_NOTICE_DELAY / 2);
    v.run_until_parked();
    win.update(&mut v, |ws, _, _| {
        assert_eq!(ws.workspace.composer.connection_notice, None);
    })
    .unwrap();

    v.executor().advance_clock(PAUSED_NOTICE_DELAY);
    v.run_until_parked();
    win.update(&mut v, |ws, _, _| {
        assert_eq!(
            ws.workspace.composer.connection_notice,
            Some(ConnectionNotice {
                message: strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE.to_owned(),
                can_retry: false,
                reconnecting: true,
            })
        );
        assert!(!ws.workspace.composer.send_disabled);
    })
    .unwrap();

    // Completing `session.resume` clears the notice and re-enables sending immediately.
    win.update(&mut v, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Ok(json!({
                    "session_id": "long-6500",
                    "stored_session_id": "long-6500",
                    "subscription_id": "sub-live-2",
                    "replay_epoch": "ep-1",
                    "last_sequence": 6500,
                    "revision": 10,
                    "execution_generation": 4,
                    "running": true,
                    "messages": [],
                })),
            });
        });
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.connection_notice, None);
        assert!(!ws.workspace.composer.send_disabled);
    })
    .unwrap();
}

#[gpui::test]
fn restarting_offline_submit_queues_locally_without_offline_toast(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.phase = Phase::Online;
        client.open_session("restart-1");
        let open_id = take_resume(&mut rx);
        client.event(Event::Result {
            id: open_id,
            result: Ok(json!({
                "session_id": "restart-1",
                "stored_session_id": "restart-1",
                "subscription_id": "sub-r",
                "replay_epoch": "ep-1",
                "last_sequence": 1,
                "revision": 1,
                "execution_generation": 1,
                "running": false,
                "messages": [{"id": "m1", "role": "assistant", "content": "ready"}],
            })),
        });
        while rx.try_recv().is_ok() {}
        client.phase = Phase::Connecting;
        client.recovery.reason = "restarting".into();
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connecting,
            opts,
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(!ws.workspace.composer.send_disabled);
        assert_eq!(ws.workspace.composer.connection_notice, None);
        ws.workspace.composer.text = "send after restart".into();
        ws.handle_composer_action(wings_composer::model::ComposerAction::Submit, cx);
        assert!(ws.workspace.composer.text.is_empty());
        let q = &cx.global::<Pcg>().0.tabs[0].queue.entries;
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].text, "send after restart");
        assert!(
            ws.shell
                .toasts
                .iter()
                .all(|t| !t.title.contains("Connect to a Hermes server"))
        );
    })
    .unwrap();
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .all(|c| !matches!(c, Command::Rpc { ref method, .. } if method == "prompt.submit"))
    );
}
