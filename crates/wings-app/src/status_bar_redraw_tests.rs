use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Event;
use wings_protocol::core::{Client, Phase};
use wings_ui::work;

use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::live_pump;
use crate::live_client::stream_gate::Batch;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

fn open_connected(cx: &mut TestAppContext) -> (Win, VisualTestContext) {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "s-1".into();
    client.tabs[0].chat.stored = "s-1".into();
    client.tabs[0].chat.cwd = Some("/home/dev/wings".into());
    client.tabs[0].chat.push("user", "Hello".into());
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.gateway_url = Some("http://127.0.0.1:8080".into());
        ws.shell.sidebar_open = true;
        ws.shell.status_bar_open = true;
        ws.shell.hidden_items.clear();
        ws.sync_live_after(w, cx);
        w.activate_window();
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("init");
    vcx.run_until_parked();
    (win, vcx)
}

fn push_event(win: Win, vcx: &mut VisualTestContext, kind: &str, payload: Value) {
    let params = json!({ "type": kind, "session_id": "s-1", "payload": payload });
    let event = Event::Notification {
        method: "event".into(),
        params,
    };
    win.update(vcx, |ws, w, cx| {
        ws.live.stream.batch = Batch::of(std::slice::from_ref(&event));
        cx.global_mut::<Pcg>().0.event(event);
        live_pump::apply_drained(ws, true, None, false, false, w, cx);
    })
    .expect("event");
    vcx.run_until_parked();
}

#[gpui::test]
fn status_bar_does_not_rebuild_during_200_streamed_pieces_or_window_notifies(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = open_connected(cx);
    // Seed a running turn and usage so the bar is settled before streaming.
    push_event(win, &mut vcx, "message.start", json!({ "turn_id": "t-1" }));
    push_event(
        win,
        &mut vcx,
        "session.usage",
        json!({
            "usage": {
                "context_used": 120_000,
                "context_max": 1_000_000,
                "avg_tps": 84.0,
                "cache_hit_pct": 90.0,
            }
        }),
    );
    vcx.executor().advance_clock(Duration::from_millis(60));
    vcx.run_until_parked();

    let before = work::so_far();
    let mut last_bar = win
        .read_with(&vcx, |ws, _| {
            (ws.shell.status_bar.clone(), ws.shell.status_bar_scope)
        })
        .expect("read");
    let mut model_changes = 0u64;
    for i in 0..200 {
        let prev_builds = work::so_far().status_bar_builds;
        push_event(
            win,
            &mut vcx,
            "message.delta",
            json!({ "text": format!("tok{i} ") }),
        );
        vcx.executor().advance_clock(Duration::from_millis(10));
        vcx.run_until_parked();
        // Simulate periodic root window rebuilds (e.g. caret blink / hover / toast)
        // while the status bar model itself did not change.
        if i % 10 == 0 {
            win.update(&mut vcx, |_, _, cx| cx.notify())
                .expect("notify");
            vcx.run_until_parked();
        }
        let cur_bar = win
            .read_with(&vcx, |ws, _| {
                (ws.shell.status_bar.clone(), ws.shell.status_bar_scope)
            })
            .expect("read");
        if cur_bar != last_bar {
            model_changes += 1;
            eprintln!(
                "  BAR_CHANGE i={i} running={:?}->{:?} session={:?}->{:?}",
                last_bar.0.running_timer,
                cur_bar.0.running_timer,
                last_bar.0.session_timer,
                cur_bar.0.session_timer,
            );
            last_bar = cur_bar;
        } else {
            let db = work::so_far().status_bar_builds - prev_builds;
            if db > 0 {
                eprintln!("  BAR_REBUILD_UNCHANGED i={i} delta={db}");
            }
        }
    }
    let after = work::so_far();
    let bar_builds = after.status_bar_builds - before.status_bar_builds;
    let win_builds = after.window_builds - before.window_builds;
    let chat_builds = after.chat_builds - before.chat_builds;
    eprintln!(
        "STREAM_200_TIMERS bar_builds={bar_builds} model_changes={model_changes} win_builds={win_builds} chat_builds={chat_builds}"
    );
    assert!(
        win_builds >= 20,
        "expected root notifies during test, got win_builds={win_builds}"
    );
    assert!(
        bar_builds <= model_changes,
        "status bar rebuilt {bar_builds} times for {model_changes} model changes (win_builds={win_builds})"
    );
}

#[gpui::test]
fn status_bar_zero_rebuilds_during_200_streamed_pieces_when_timers_hidden(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_connected(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.hidden_items.insert("running-timer".into());
        ws.shell.hidden_items.insert("session-timer".into());
        cx.notify();
    })
    .expect("hide");
    vcx.run_until_parked();
    push_event(win, &mut vcx, "message.start", json!({ "turn_id": "t-1" }));
    push_event(
        win,
        &mut vcx,
        "session.usage",
        json!({ "usage": { "context_used": 120_000, "context_max": 1_000_000, "avg_tps": 84.0 } }),
    );
    vcx.executor().advance_clock(Duration::from_millis(60));
    vcx.run_until_parked();

    let before = work::so_far();
    for i in 0..200 {
        push_event(
            win,
            &mut vcx,
            "message.delta",
            json!({ "text": format!("tok{i} ") }),
        );
        vcx.executor().advance_clock(Duration::from_millis(10));
        vcx.run_until_parked();
        if i % 10 == 0 {
            win.update(&mut vcx, |_, _, cx| cx.notify())
                .expect("notify");
            vcx.run_until_parked();
        }
    }
    let after = work::so_far();
    let bar_builds = after.status_bar_builds - before.status_bar_builds;
    let win_builds = after.window_builds - before.window_builds;
    eprintln!("STREAM_200_STEADY bar_builds={bar_builds} win_builds={win_builds}");
    assert!(win_builds >= 20, "win_builds={win_builds}");
    assert_eq!(bar_builds, 0, "status bar rebuilt while standing still");
}

#[gpui::test]
fn status_bar_tick_only_rebuilds_status_bar_not_sidebar_or_chat(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_connected(cx);
    let before = work::so_far();
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.status_bar.tokens_per_sec = Some(99.0);
        crate::workspace::cached_panes::notify_status_bar_change(ws, cx);
    })
    .expect("tick");
    vcx.run_until_parked();
    let after = work::so_far();
    assert_eq!(after.status_bar_builds - before.status_bar_builds, 1);
    assert_eq!(after.chat_builds - before.chat_builds, 0);
    assert_eq!(after.sidebar_builds - before.sidebar_builds, 0);
    assert!(after.window_builds - before.window_builds <= 1);
}

#[gpui::test]
fn live_reconnect_and_hardware_failure_keep_status_bar_populated(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_connected(cx);
    // The turn asks the gateway for its starting commit on a thread of its own.
    vcx.background_executor.allow_parking();
    let (tx, _rx) = unbounded_channel();
    let mut connected = Client::new(tx);
    connected.connect(wings_protocol::api::Connection {
        url: "https://gateway.example.test".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    connected.event(Event::Connecting(String::new()));
    connected.event(Event::Connected);
    assert_eq!(connected.phase, Phase::Online);
    connected.tabs[0].chat.id = "s-1".into();
    connected.tabs[0].chat.stored = "s-1".into();
    connected.tabs[0].chat.cwd = Some("/home/dev/wings".into());
    win.update(&mut vcx, |ws, w, cx| {
        ws.gateway_url = Some("https://gateway.example.test".into());
        cx.set_global(Pcg(connected));
        crate::live_project::live_project_glue::ra::system_resources_poll::seed_label_for_test(
            &cx.global::<Pcg>().0,
            &ws.live.http_client,
            ws.live.connection_generation,
            "GPU 42% · 12G/24G",
        );
        ws.shell.status_bar.system_resources = Some("GPU 42% · 12G/24G".into());
        ws.live.server_version = Some("1.2.3".into());
        ws.sync_live_after(w, cx);
    })
    .expect("seed");
    push_event(win, &mut vcx, "message.start", json!({ "turn_id": "t-1" }));
    push_event(
        win,
        &mut vcx,
        "session.usage",
        json!({
            "usage": {
                "context_used": 347_800,
                "context_max": 1_000_000,
                "avg_tps": 84.0,
            }
        }),
    );

    // Drop to Phase::Lost (brief reconnect): all same-scope chips stay intact.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Lost;
        });
        ws.sync_live_after(w, cx);
    })
    .expect("lost");
    vcx.run_until_parked();

    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/home/dev/wings"));
        assert_eq!(ws.shell.status_bar.context_used, Some(347_800));
        assert_eq!(ws.shell.status_bar.tokens_per_sec, Some(84.0));
        assert_eq!(
            ws.shell.status_bar.system_resources.as_deref(),
            Some("GPU 42% · 12G/24G")
        );
        assert!(ws.shell.status_bar.running_timer.is_some());
    })
    .expect("read");
    vcx.update(|_, cx| {
        crate::live_project::live_project_glue::ra::system_resources_poll::clear_client(
            &cx.global::<Pcg>().0,
        );
    });
}
