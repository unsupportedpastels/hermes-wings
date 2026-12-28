//! Deterministic tests for [`super::display`] (`display.status` RPC fencing,
//! caching, Overview `ScreenTone::Off` projection, and cache invalidation).
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::chat_items::ScreenTone;
use wings_protocol::core::display_state::parse_tone;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::ShellState;

use super::cache::{SidebarKeyInput, sidebar_key};
use super::display::{
    DISPLAY_RETRY_BACKOFF, DisplayFlightFence, DisplayStatusCache, METHOD_DISPLAY_STATUS,
    maybe_fetch_display_status, maybe_fetch_display_status_unguarded,
};
use super::live_project_glue::bump_connection_generation;
use super::project_client_at;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::LiveState;
use crate::runtime::{Inbox, RuntimeHandle};
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

#[path = "live_project_display_window_tests.rs"]
mod window;

fn make_runtime() -> (
    RuntimeHandle,
    UnboundedReceiver<Command>,
    mpsc::Sender<Event>,
) {
    let (wire_tx, wire_rx) = unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel();
    let (dummy_tx, _dummy_rx) = unbounded_channel();
    let (_dummy_ev_tx, dummy_ev_rx) = mpsc::channel();
    let (_, _, broker) = services::Signal::default().wrap((dummy_tx, dummy_ev_rx), || {});
    let (inbox, ready_rx) = Inbox::from_channel(events_rx);
    (
        RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker),
        wire_rx,
        events_tx,
    )
}

fn drain_display_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == METHOD_DISPLAY_STATUS
        {
            out.push((id, params));
        }
    }
    out
}

fn online_workspace(
    cx: &mut gpui::TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    UnboundedReceiver<Command>,
    mpsc::Sender<Event>,
) {
    install_test_guards();
    let (handle, mut wire_rx, events_tx) = make_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18644".into(),
            token: "synthetic-local-token".into(),
            ..Default::default()
        };
        ws.connect_connection(conn, w, cx);
        while wire_rx.try_recv().is_ok() {}
        events_tx.send(Event::Connecting(String::new())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(w, cx);
        assert_eq!(ws.connection_mode, ConnectionMode::Connected);
    })
    .unwrap();
    while wire_rx.try_recv().is_ok() {}
    (win, wire_rx, events_tx)
}

fn deliver_result(cx: &mut gpui::TestAppContext, id: u64, result: Result<Value, String>) {
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    cx.run_until_parked();
}

#[gpui::test]
fn display_status_off_shows_overview_screen_card_and_dedups(cx: &mut gpui::TestAppContext) {
    let (win, mut wire_rx, _) = online_workspace(cx);
    let now = Instant::now();
    win.update(cx, |ws, w, cx| {
        assert!(!ws.workspace.overview.shows_screen());
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
        // Duplicate call while in flight is suppressed.
        assert!(!maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let rpcs = drain_display_rpcs(&mut wire_rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1["profile"], json!("default"));

    deliver_result(
        cx,
        rpcs[0].0,
        Ok(json!({
            "profile": "default",
            "supported": true,
            "installed": true,
            "running": false
        })),
    );
    win.update(cx, |ws, w, cx| {
        let ov = &ws.workspace.overview;
        assert!(ov.shows_screen());
        assert_eq!(ov.agent.screen_tone, Some(ScreenTone::Off));
        assert_eq!(ov.agent.screen_status_label, "Screen is off");
        assert!(!ov.agent.screen_running);
        assert!(ov.agent.bot_mode_loaded && ws.workspace.agents[0].card.is_bot);
        // Settled entry does not re-query.
        assert!(!maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    assert!(drain_display_rpcs(&mut wire_rx).is_empty());
}

#[gpui::test]
fn display_status_running_leases_and_unsupported_tones(cx: &mut gpui::TestAppContext) {
    let (win, mut wire_rx, _) = online_workspace(cx);
    let now = Instant::now();
    let send = |win: &WindowHandle<WingsWorkspace>,
                cx: &mut gpui::TestAppContext,
                rx: &mut UnboundedReceiver<Command>,
                prof: &str,
                payload: Value| {
        win.update(cx, |ws, w, cx| {
            ws.live.display_status.clear();
            assert!(maybe_fetch_display_status_unguarded(ws, prof, now, w, cx));
        })
        .unwrap();
        let id = drain_display_rpcs(rx)[0].0;
        deliver_result(cx, id, Ok(payload));
    };

    send(
        &win,
        cx,
        &mut wire_rx,
        "default",
        json!({"supported": true, "installed": true, "running": true, "lease": {"holder": "agent"}}),
    );
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace.overview.agent.screen_tone,
            Some(ScreenTone::Live)
        );
        assert!(ws.workspace.overview.agent.screen_running && ws.workspace.overview.shows_screen());
    })
    .unwrap();

    send(
        &win,
        cx,
        &mut wire_rx,
        "default",
        json!({"supported": true, "installed": true, "running": true, "lease": {"holder": "human", "viewer_id": "v-other"}}),
    );
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace.overview.agent.screen_tone,
            Some(ScreenTone::Other)
        );
        assert!(ws.workspace.overview.agent.screen_running && ws.workspace.overview.shows_screen());
    })
    .unwrap();

    assert_eq!(
        parse_tone(
            &json!({"running": true, "lease": {"holder": "human", "viewer_id": "v-self"}}),
            Some("v-self"),
        ),
        Some(ScreenTone::Human)
    );

    send(
        &win,
        cx,
        &mut wire_rx,
        "default",
        json!({"supported": false, "installed": false, "running": false}),
    );
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace.overview.agent.screen_tone,
            Some(ScreenTone::Unsupported)
        );
        assert!(!ws.workspace.overview.shows_screen());
        assert!(
            !ws.workspace.overview.agent.bot_mode_loaded && !ws.workspace.agents[0].card.is_bot
        );
    })
    .unwrap();
}

#[gpui::test]
fn display_status_method_not_found_marks_unavailable_and_stops_retrying(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut wire_rx, _) = online_workspace(cx);
    let now = Instant::now();
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let id = drain_display_rpcs(&mut wire_rx)[0].0;
    deliver_result(cx, id, Err("method_not_found: display.status".into()));

    win.update(cx, |ws, w, cx| {
        let entry = ws.live.display_status.entry("default").unwrap();
        assert!(entry.unavailable && entry.in_flight_token.is_none());
        assert!(!ws.workspace.overview.shows_screen());
        assert!(!maybe_fetch_display_status_unguarded(
            ws,
            "default",
            now + Duration::from_secs(3600),
            w,
            cx,
        ));
    })
    .unwrap();
    assert!(drain_display_rpcs(&mut wire_rx).is_empty());
}

#[gpui::test]
fn display_status_fences_stale_replies_and_guarded_mode(cx: &mut gpui::TestAppContext) {
    let (win, mut wire_rx, events_tx) = online_workspace(cx);
    let now = Instant::now();

    // Guarded test mode blocks un-exempt dispatch.
    win.update(cx, |ws, w, cx| {
        assert!(!maybe_fetch_display_status(ws, "default", w, cx));
    })
    .unwrap();
    assert!(drain_display_rpcs(&mut wire_rx).is_empty());

    // Offline / fixture mode blocks even the unguarded helper.
    win.update(cx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        assert!(!maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
        ws.connection_mode = ConnectionMode::Fixture;
        assert!(!maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
        ws.connection_mode = ConnectionMode::Connected;
    })
    .unwrap();

    // Pushed `display.status` supersedes an in-flight RPC reply.
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let stale_id = drain_display_rpcs(&mut wire_rx)[0].0;
    events_tx
        .send(Event::Notification {
            method: "event".into(),
            params: json!({"type": "display.status", "payload": {"status": "stopped"}}),
        })
        .unwrap();
    win.update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    deliver_result(cx, stale_id, Ok(json!({"status": "running"})));
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace.overview.agent.screen_tone,
            Some(ScreenTone::Off)
        );
        assert!(
            ws.live
                .display_status
                .entry("default")
                .is_none_or(|e| e.in_flight_token.is_none())
        );
    })
    .unwrap();

    // `sidebar_epoch` change drops an in-flight reply even without bumping `connection_generation`.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Connecting;
            g.0.event(Event::Connected);
        });
    });
    while wire_rx.try_recv().is_ok() {}
    win.update(cx, |ws, w, cx| {
        ws.live.display_status.clear();
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let epoch_stale = drain_display_rpcs(&mut wire_rx)[0].0;
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Connecting;
            g.0.event(Event::Connected);
        });
    });
    while wire_rx.try_recv().is_ok() {}
    deliver_result(cx, epoch_stale, Ok(json!({"status": "running"})));
    win.read_with(cx, |ws, _| {
        let entry = ws.live.display_status.entry("default").unwrap();
        assert!(entry.tone.is_none());
        assert!(entry.in_flight_token.is_none());
    })
    .unwrap();

    // Connection generation bump drops an in-flight reply.
    win.update(cx, |ws, w, cx| {
        ws.live.display_status.clear();
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
        let _ = bump_connection_generation(ws);
    })
    .unwrap();
    let gen_stale = drain_display_rpcs(&mut wire_rx)[0].0;
    deliver_result(cx, gen_stale, Ok(json!({"status": "running"})));
    win.read_with(cx, |ws, _| {
        assert!(ws.live.display_status.entry("default").is_none());
        assert_eq!(
            ws.workspace.overview.agent.screen_tone,
            Some(ScreenTone::Off)
        );
    })
    .unwrap();

    // Transient error backs off without spinning, then clears on profile switch.
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let err_id = drain_display_rpcs(&mut wire_rx)[0].0;
    deliver_result(cx, err_id, Err("temporary timeout".into()));
    win.update(cx, |ws, w, cx| {
        assert!(
            ws.live
                .display_status
                .entry("default")
                .unwrap()
                .in_flight_token
                .is_none()
        );
        assert!(!maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
        assert!(maybe_fetch_display_status_unguarded(ws, "beta", now, w, cx));
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    assert_eq!(drain_display_rpcs(&mut wire_rx).len(), 2);
}

#[test]
fn cache_request_epoch_fence_pushed_live_to_stopped_and_sidebar_hash() {
    install_test_guards();
    let now = Instant::now();
    let mut cache = DisplayStatusCache::default();
    let t1 = cache.begin_request("default", 0, now).unwrap();
    let f1 = DisplayFlightFence {
        conn: 1,
        slot: 0,
        sidebar_epoch: 1,
        profile: "default".into(),
        request_epoch: t1,
        event_epoch: 0,
    };
    // Simulate a newer request epoch superseding `t1`.
    assert!(!cache.finish_reply(&f1, 0, Err("transient".into()), now));
    let t2 = cache
        .begin_request("default", 0, now + DISPLAY_RETRY_BACKOFF)
        .unwrap();
    assert!(t2 > t1);
    assert!(!cache.finish_reply(&f1, 0, Ok(json!({"status": "running"})), now));
    let f2 = DisplayFlightFence {
        request_epoch: t2,
        ..f1.clone()
    };
    // Wrong profile in payload is ignored; mismatched event epoch drops reply.
    assert!(!cache.finish_reply(
        &f2,
        0,
        Ok(json!({"profile": "other", "status": "running"})),
        now
    ));
    let t3 = cache
        .begin_request("default", 0, now + DISPLAY_RETRY_BACKOFF * 2)
        .unwrap();
    let f3 = DisplayFlightFence {
        request_epoch: t3,
        ..f2
    };
    assert!(!cache.finish_reply(&f3, 1, Ok(json!({"status": "running"})), now));
    assert!(cache.entry("default").unwrap().tone.is_none());

    // Transition pushed Live -> pushed stopped updates Overview to Off and changes cache hash.
    let mut client = Client::new(unbounded_channel().0);
    client.connect(Connection {
        url: "http://127.0.0.1:18644".into(),
        token: "synthetic-local-token".into(),
        ..Default::default()
    });
    client.phase = Phase::Online;
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
    let dots = HashMap::new();
    let key_of = |c: &Client, l: &LiveState, w: &LoadedWorkspace| {
        sidebar_key(&SidebarKeyInput {
            client: c,
            live: l,
            ws: w,
            roster: &[],
            active_profile: "default",
            active_sid: None,
            dots: &dots,
            now_epoch_s: 1_000,
        })
    };

    let k_init = key_of(&client, &live, &ws);
    let tk = live
        .display_status
        .begin_request("default", 0, now)
        .unwrap();
    assert!(live.display_status.finish_reply(
        &DisplayFlightFence {
            conn: 0,
            slot: 0,
            sidebar_epoch: 0,
            profile: "default".into(),
            request_epoch: tk,
            event_epoch: 0,
        },
        0,
        Ok(json!({"status": "running"})),
        now,
    ));
    let k_rpc_live = key_of(&client, &live, &ws);
    assert_ne!(k_init, k_rpc_live);
    project_client_at(&client, &mut live, &mut ws, &mut sh, 1_000);
    assert_eq!(ws.overview.agent.screen_tone, Some(ScreenTone::Live));

    // Pushed Live then pushed stopped -> Off (not stuck on stale RPC Live, not vanished).
    client.apply_display_status("default", &json!({"status": "running"}));
    project_client_at(&client, &mut live, &mut ws, &mut sh, 1_000);
    assert_eq!(ws.overview.agent.screen_tone, Some(ScreenTone::Live));
    let k_push_live = key_of(&client, &live, &ws);

    client.apply_display_status("default", &json!({"status": "stopped"}));
    let k_push_off = key_of(&client, &live, &ws);
    assert_ne!(k_push_live, k_push_off);
    assert!(!client.agent_screens.contains_key("default"));
    project_client_at(&client, &mut live, &mut ws, &mut sh, 1_000);
    assert_eq!(ws.overview.agent.screen_tone, Some(ScreenTone::Off));
    assert_eq!(ws.overview.agent.screen_status_label, "Screen is off");
    assert!(ws.overview.shows_screen() && !ws.overview.agent.screen_running);
}

#[gpui::test]
fn display_status_early_drop_clears_in_flight_on_epoch_and_offline(cx: &mut gpui::TestAppContext) {
    let (win, mut wire_rx, _) = online_workspace(cx);
    let now = Instant::now();
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let id1 = drain_display_rpcs(&mut wire_rx)[0].0;
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Connecting;
            g.0.event(Event::Connected);
        });
    });
    while wire_rx.try_recv().is_ok() {}
    deliver_result(cx, id1, Ok(json!({"status": "running"})));
    win.update(cx, |ws, w, cx| {
        let entry = ws.live.display_status.entry("default").unwrap();
        assert!(entry.tone.is_none() && entry.in_flight_token.is_none());
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();

    let id2 = drain_display_rpcs(&mut wire_rx)[0].0;
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Connecting));
    deliver_result(cx, id2, Ok(json!({"status": "running"})));
    win.read_with(cx, |ws, _| {
        let entry = ws.live.display_status.entry("default").unwrap();
        assert!(entry.tone.is_none() && entry.in_flight_token.is_none());
    })
    .unwrap();
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online));
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_status_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    assert_eq!(drain_display_rpcs(&mut wire_rx).len(), 1);
}
