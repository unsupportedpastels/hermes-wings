use std::time::Duration;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::view::render_composer;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::status_stack::{BackgroundProcess, BackgroundState, StatusStack};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::NavDestination;
use wings_ui::{Theme, work};

use super::*;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::status_stack_glue::sync_client_status_stack;
use crate::subagent_glue::SubagentPollState;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

pub(super) fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

pub(super) fn drain_process_lists(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String)> {
    drain_rpcs(rx)
        .into_iter()
        .filter(|(_, m, _)| m == "process.list")
        .map(|(id, _, p)| (id, p["session_id"].as_str().unwrap_or("").to_owned()))
        .collect()
}

pub(super) fn setup_client(
    tabs: &[(&str, &str)],
) -> (Client, UnboundedReceiver<Command>, Vec<u64>) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let _ = drain_rpcs(&mut rx);
    let mut vids = Vec::new();
    for (ix, (stored, runtime)) in tabs.iter().enumerate() {
        if ix > 0 {
            client.new_tab();
        }
        client.tabs[ix].profile = "default".into();
        client.tabs[ix].chat.stored = (*stored).into();
        client.tabs[ix].chat.id = (*runtime).into();
        client.tabs[ix].binding = (ix as u64) + 1;
        vids.push(client.tabs[ix].view_id);
    }
    client.selected = 0;
    let _ = drain_rpcs(&mut rx);
    (client, rx, vids)
}

pub(super) fn open_live_window(
    cx: &mut TestAppContext,
    pinned_view: Option<u64>,
) -> (WindowHandle<Ws>, VisualTestContext) {
    let win = cx.add_window(|w, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        if let Some(vid) = pinned_view {
            let prev = cx.update_global::<Pcg, _>(|g, _| {
                let saved = g.0.selected;
                if let Some(ix) = g.0.index_of(vid) {
                    g.0.selected = ix;
                }
                saved
            });
            ws.project_client_now(cx);
            let gen_id = ws.live.connection_generation;
            ws.live_draft = Some((gen_id, vid, String::new()));
            ws.live.multi_window_pinned = true;
            cx.update_global::<Pcg, _>(|g, _| g.0.selected = prev);
        }
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

pub(super) fn push_roster(
    client: &mut Client,
    rx: &mut UnboundedReceiver<Command>,
    payload: Value,
) {
    client.refresh_live_work_rosters(&["default".into()], Instant::now());
    let id = drain_rpcs(rx)
        .into_iter()
        .find(|(_, m, _)| m == "subagent.roster")
        .map(|(id, _, _)| id)
        .expect("subagent.roster emitted");
    client.event(Event::Result {
        id,
        result: Ok(payload),
    });
}

#[gpui::test]
fn cold_open_fetches_once_with_terminal_closed_and_shows_placeholder_then_row(
    cx: &mut TestAppContext,
) {
    install_test_guards();
    let (mut client, mut rx, _) = setup_client(&[("s-bg", "")]);
    push_roster(
        &mut client,
        &mut rx,
        json!({"sessions": [{"session_id": "s-bg", "background": 1}]}),
    );
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);

    // While session.resume is unbound, no process.list is sent, yet placeholder count is shown.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.shell.overview_open);
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.background_task_count, 1);
        assert!(ws.workspace.composer.status_ui.background_placeholder);
        assert!(ws.workspace.composer.show_status_grip);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());

    // session.resume binds the runtime id; repeated syncs issue exactly one process.list.
    cx.update(|app| {
        let tab = &mut app.global_mut::<Pcg>().0.tabs[0];
        tab.chat.id = "rt-bg".into();
        tab.binding = 2;
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    let calls = drain_process_lists(&mut rx);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "rt-bg");
    let rpc_id = calls[0].0;

    // Reply hydrates the real row and clears the placeholder flag.
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: rpc_id,
            result: Ok(json!({
                "processes": [{
                    "session_id": "proc-1",
                    "command": "hermes index compact",
                    "status": "running"
                }]
            })),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.background_task_count, 1);
        assert!(!ws.workspace.composer.status_ui.background_placeholder);
        assert_eq!(ws.workspace.composer.status_stack.background.len(), 1);
        assert_eq!(
            ws.workspace.composer.status_stack.background[0].title,
            "hermes index compact"
        );
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
}

#[gpui::test]
fn tab_switch_ends_while_hidden_and_late_reply_does_not_pollute_other_tab(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-a", "rt-a"), ("s-b", "rt-b")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);

    // Open tab A.
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    let calls_a = drain_process_lists(&mut rx);
    assert_eq!(calls_a.len(), 1);
    let rpc_a1 = calls_a[0].0;
    assert_eq!(calls_a[0].1, "rt-a");

    // Switch to tab B before tab A's reply arrives.
    cx.update(|app| app.global_mut::<Pcg>().0.selected = 1);
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    let calls_b = drain_process_lists(&mut rx);
    assert_eq!(calls_b.len(), 1);
    let rpc_b1 = calls_b[0].0;
    assert_eq!(calls_b[0].1, "rt-b");

    // Late answer for tab A arrives while tab B is shown; tab B remains empty.
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: rpc_a1,
            result: Ok(json!({
                "processes": [{"session_id": "pa", "command": "alpha", "status": "running"}]
            })),
        });
        c.event(Event::Result {
            id: rpc_b1,
            result: Ok(json!({ "processes": [] })),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.background_task_count, 0);
        assert!(ws.workspace.composer.status_stack.background.is_empty());
        assert!(!ws.workspace.composer.show_status_grip);
    })
    .unwrap();

    // Advancing 15s while on empty tab B sends zero polls (neither tab B nor hidden tab A).
    let t0 = vcx.executor().now();
    win.update(&mut vcx, |ws, _, cx| {
        tick_at(ws, true, t0 + Duration::from_secs(15), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());

    // Return to tab A: triggers a single process.list; server reports it ended while hidden.
    cx.update(|app| app.global_mut::<Pcg>().0.selected = 0);
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    let calls_a2 = drain_process_lists(&mut rx);
    assert_eq!(calls_a2.len(), 1);
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: calls_a2[0].0,
            result: Ok(json!({ "processes": [] })),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.background_task_count, 0);
        assert!(ws.workspace.composer.status_stack.background.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn second_window_targets_pinned_view_and_shares_poll_cadence(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, vids) = setup_client(&[("s-a", "rt-a"), ("s-b", "rt-b")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win1, mut vcx1) = open_live_window(cx, Some(vids[0]));
    let (win2, mut vcx2) = open_live_window(cx, Some(vids[1]));
    let _ = drain_rpcs(&mut rx);

    let t0 = vcx1.executor().now();
    win1.update(&mut vcx1, |ws, _, cx| on_sync_at(ws, true, t0, cx))
        .unwrap();
    win2.update(&mut vcx2, |ws, _, cx| on_sync_at(ws, true, t0, cx))
        .unwrap();
    let calls = drain_process_lists(&mut rx);
    assert_eq!(calls.len(), 2, "calls={calls:?}");
    assert_eq!(calls[0].1, "rt-a");
    assert_eq!(calls[1].1, "rt-b");
    cx.update(|app| {
        assert_eq!(app.global::<Pcg>().0.selected, 0);
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: calls[0].0,
            result: Ok(json!({
                "processes": [{"session_id": "pa", "command": "alpha", "status": "running"}]
            })),
        });
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: calls[1].0,
            result: Ok(json!({ "processes": [] })),
        });
    });

    // Pin window 2 to tab A as well; both ticking at +5s share a single 5-second poll.
    win2.update(&mut vcx2, |ws, _, _| {
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vids[0], String::new()));
        ws.status_card.bg_sync.last_synced = Some((vids[0], 1, "rt-a".into()));
    })
    .unwrap();
    let t1 = t0 + BACKGROUND_POLL_INTERVAL;
    win1.update(&mut vcx1, |ws, _, cx| tick_at(ws, true, t1, cx))
        .unwrap();
    let poll = drain_process_lists(&mut rx);
    assert_eq!(poll.len(), 1);
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: poll[0].0,
            result: Ok(json!({
                "processes": [{"session_id": "pa", "command": "alpha", "status": "running"}]
            })),
        });
    });
    win2.update(&mut vcx2, |ws, _, cx| {
        tick_at(ws, true, t1 + Duration::from_secs(1), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
}

#[gpui::test]
fn reconnect_rebind_focus_visibility_and_nav_return_refetch(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);
    let t0 = vcx.executor().now();

    // Initial sync + reply with running process.
    win.update(&mut vcx, |ws, _, cx| on_sync_at(ws, true, t0, cx))
        .unwrap();
    let id1 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id1,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "job", "status": "running"}]
            })),
        });
    });

    // Window focus while visible refetches once; while hidden sends 0.
    win.update(&mut vcx, |ws, _, cx| {
        on_focus_at(ws, false, t0 + Duration::from_secs(1), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
    win.update(&mut vcx, |ws, _, cx| {
        on_focus_at(ws, true, t0 + Duration::from_secs(1), cx);
    })
    .unwrap();
    let id2 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id2,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "job", "status": "running"}]
            })),
        });
    });

    // Hiding sends 0; becoming visible refetches once.
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, false, t0 + Duration::from_secs(2), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, true, t0 + Duration::from_secs(2), cx);
    })
    .unwrap();
    let id3 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id3,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "job", "status": "running"}]
            })),
        });
    });

    // Leaving native nav sends 0; returning to Chats refetches once.
    win.update(&mut vcx, |ws, w, cx| {
        ws.navigate_to(NavDestination::Settings, t0 + Duration::from_secs(3), w, cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
    win.update(&mut vcx, |ws, w, cx| {
        ws.navigate_to(NavDestination::Chats, t0 + Duration::from_secs(3), w, cx);
    })
    .unwrap();
    let id4 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id4,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "job", "status": "running"}]
            })),
        });
    });

    // Same-id rebind (binding increments while chat.id stays "rt-1") refetches once.
    cx.update(|app| app.global_mut::<Pcg>().0.tabs[0].binding = 9);
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, true, t0 + Duration::from_secs(4), cx);
    })
    .unwrap();
    let id5 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id5,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "job", "status": "running"}]
            })),
        });
    });

    // Reconnect: on_connected clears cache, held row shows until process.list settles,
    // and on_sync emits a single fresh process.list.
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.event(Event::Disconnected("drop".into()));
        let _ = drain_rpcs(&mut rx);
        c.phase = Phase::Online;
        c.tabs[0].chat.id = "rt-1".into();
        c.tabs[0].binding = 10;
    });
    win.update(&mut vcx, |ws, _, cx| {
        let mut polls = SubagentPollState::default();
        sync_client_status_stack(
            &cx.global::<Pcg>().0,
            &mut polls,
            &mut ws.workspace.composer,
            0,
        );
        assert_eq!(ws.workspace.composer.background_task_count, 1);
        assert!(!ws.workspace.composer.status_ui.background_placeholder);
        on_connected(ws, cx);
        on_sync_at(ws, true, t0 + Duration::from_secs(5), cx);
    })
    .unwrap();
    assert_eq!(drain_process_lists(&mut rx).len(), 1);
}

#[gpui::test]
fn five_second_poll_notices_silent_exit_and_stops_when_idle(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);
    let t0 = vcx.executor().now();

    win.update(&mut vcx, |ws, _, cx| on_sync_at(ws, true, t0, cx))
        .unwrap();
    let id1 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id1,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "long-job", "status": "running"}]
            })),
        });
    });

    // +4s: no poll yet.
    win.update(&mut vcx, |ws, _, cx| {
        tick_at(ws, true, t0 + Duration::from_secs(4), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());

    // +5s while hidden: no poll.
    win.update(&mut vcx, |ws, _, cx| {
        tick_at(ws, false, t0 + Duration::from_secs(5), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());

    // Restore sync marker (simulate staying visible) and verify +5s polls once.
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.status_card.bg_sync.last_synced = Some((vid, 1, "rt-1".into()));
        tick_at(ws, true, t0 + Duration::from_secs(5), cx);
    })
    .unwrap();
    let poll = drain_process_lists(&mut rx);
    assert_eq!(poll.len(), 1);

    // Server reports silent exit.
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: poll[0].0,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "long-job", "status": "exited", "exit_code": 0}]
            })),
        });
    });
    // Subsequent ticks (+10s, +20s) send zero polls because no row is running.
    win.update(&mut vcx, |ws, _, cx| {
        tick_at(ws, true, t0 + Duration::from_secs(10), cx);
        tick_at(ws, true, t0 + Duration::from_secs(20), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
}

#[gpui::test]
fn roster_backstop_dismiss_stop_several_and_errors(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, vids) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);
    let t0 = vcx.executor().now();

    // Initial open settles empty.
    win.update(&mut vcx, |ws, _, cx| on_sync_at(ws, true, t0, cx))
        .unwrap();
    let id1 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id1,
            result: Ok(json!({ "processes": [] })),
        });
    });

    // New roster snapshot reports background work we do not have -> 1 process.list.
    cx.update(|app| {
        push_roster(
            &mut app.global_mut::<Pcg>().0,
            &mut rx,
            json!({"sessions": [{"session_id": "s-1", "background": 2}]}),
        );
    });
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, true, t0 + Duration::from_secs(1), cx);
        on_sync_at(ws, true, t0 + Duration::from_secs(1), cx);
    })
    .unwrap();
    let calls_r1 = drain_process_lists(&mut rx);
    assert_eq!(calls_r1.len(), 1);
    // Even if that reply comes back empty, the same roster revision must not re-probe.
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: calls_r1[0].0,
            result: Ok(json!({ "processes": [] })),
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, true, t0 + Duration::from_secs(1), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());

    // A second, newer roster snapshot reporting missing background work triggers 1 probe.
    cx.update(|app| {
        push_roster(
            &mut app.global_mut::<Pcg>().0,
            &mut rx,
            json!({"sessions": [{"session_id": "s-1", "background": 2}]}),
        );
    });
    win.update(&mut vcx, |ws, _, cx| {
        on_sync_at(ws, true, t0 + Duration::from_secs(1), cx);
    })
    .unwrap();
    let id2 = drain_process_lists(&mut rx)[0].0;

    // Reply with several processes (2 running, 1 done).
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id2,
            result: Ok(json!({
                "processes": [
                    {"session_id": "p1", "command": "one", "status": "running"},
                    {"session_id": "p2", "command": "two", "status": "running"},
                    {"session_id": "p3", "command": "three", "status": "exited", "exit_code": 0}
                ]
            })),
        });
    });

    // Dismissing p3 keeps it dismissed across a subsequent refetch.
    cx.update(|app| {
        app.global_mut::<Pcg>()
            .0
            .dismiss_background_process(vids[0], "p3");
    });
    win.update(&mut vcx, |ws, _, cx| {
        on_focus_at(ws, true, t0 + Duration::from_secs(2), cx);
    })
    .unwrap();
    let id3 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: id3,
            result: Ok(json!({
                "processes": [
                    {"session_id": "p1", "command": "one", "status": "running"},
                    {"session_id": "p2", "command": "two", "status": "running"},
                    {"session_id": "p3", "command": "three", "status": "exited", "exit_code": 0}
                ]
            })),
        });
        assert_eq!(c.tabs[0].chat.status_stack.background.len(), 2);
        assert!(
            c.tabs[0]
                .chat
                .status_stack
                .dismissed_background
                .contains("p3")
        );
    });

    // Stopping p1 sends process.kill and removes p1 on success.
    cx.update(|app| {
        app.global_mut::<Pcg>()
            .0
            .stop_background_process(vids[0], "p1");
    });
    let kill_id = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "process.kill")
        .map(|(id, _, _)| id)
        .expect("process.kill emitted");
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: kill_id,
            result: Ok(json!({ "status": "ok" })),
        });
        assert_eq!(c.tabs[0].chat.status_stack.background.len(), 1);
        assert_eq!(c.tabs[0].chat.status_stack.background[0].id, "p2");
    });
    // Drain the post-kill refresh and fail it with method not found -> no more polls.
    let after_kill = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: after_kill,
            result: Err("method not found".into()),
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        tick_at(ws, true, t0 + Duration::from_secs(10), cx);
        on_focus_at(ws, true, t0 + Duration::from_secs(11), cx);
    })
    .unwrap();
    assert!(drain_process_lists(&mut rx).is_empty());
}

#[path = "background_process_lifecycle_tests.rs"]
mod lifecycle;
#[path = "background_process_sync_ui_tests.rs"]
mod ui;
