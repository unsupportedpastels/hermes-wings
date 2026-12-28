//! Multi-window colliding-ID tests ensuring queue, voice, reconnect-wait, and
//! warm-start `send_later` helpers act only on the window's displayed tab (`B`),
//! leaving global `client.selected` (`A`) untouched.
use gpui::{AppContext, BorrowAppContext, TestAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction as CA;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::queue::QueuedPrompt;
use wings_protocol::core::{Client, Phase};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn attach_tab(c: &mut Client, rx: &mut UnboundedReceiver<Command>, sid: &str, busy: bool) {
    c.open_session(sid);
    let rpcs = drain_rpcs(rx);
    let (id, _, _) = rpcs
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .expect("session.resume");
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "subscription_id": format!("sub-{sid}"),
            "replay_epoch": "ep-1",
            "last_sequence": 2,
            "revision": 1,
            "execution_generation": 5,
            "running": busy,
            "messages": [{"id": "m1", "role": "assistant", "content": format!("hi {sid}")}],
        })),
    });
    let _ = drain_rpcs(rx);
}

#[gpui::test]
fn secondary_window_queue_voice_and_send_later_target_displayed_tab_only(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    let (view_a, view_b) = cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.phase = Phase::Online;
        attach_tab(&mut c, &mut rx, "sess-a", true);
        let va = c.tabs[0].view_id;
        c.new_tab();
        attach_tab(&mut c, &mut rx, "sess-b", true);
        let vb = c.tabs[1].view_id;
        for (idx, text) in [(0, "alpha queued"), (1, "beta queued")] {
            c.tabs[idx].queue.parked = true;
            c.tabs[idx].queue.entries.push(QueuedPrompt {
                id: "dup-id".into(),
                text: text.into(),
                attachments: Vec::new(),
                expanded: false,
                reply_to: None,
            });
        }
        // Keep global selection pinned on tab A while the window displays tab B.
        c.selected = 0;
        cx.set_global(Pcg(c));
        (va, vb)
    });

    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);

    win.update(&mut v, |ws, _, cx| {
        ws.set_live_draft_snapshot(Some(view_b), String::new(), cx);
        assert_eq!(
            crate::workspace::draft_store::displayed_view_id(ws),
            Some(view_b)
        );

        // ToggleQueuedExpand with colliding id toggles B only.
        assert!(super::handle_extended_queue_action(
            ws,
            CA::ToggleQueuedExpand("dup-id".into()),
            cx
        ));
        cx.read_global::<Pcg, _>(|g, _| {
            assert!(!g.0.tabs[0].queue.entries[0].expanded);
            assert!(g.0.tabs[1].queue.entries[0].expanded);
            assert_eq!(g.0.tabs[g.0.selected].view_id, view_a);
        });

        // ResumeQueue unparks B only.
        assert!(super::handle_extended_queue_action(ws, CA::ResumeQueue, cx));
        cx.read_global::<Pcg, _>(|g, _| {
            assert!(g.0.tabs[0].queue.parked);
            assert!(!g.0.tabs[1].queue.parked);
        });

        // DeliverNextQueued sends session.steer for B only, never A.
        assert!(super::handle_extended_queue_action(
            ws,
            CA::DeliverNextQueued,
            cx
        ));
    })
    .unwrap();

    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "session.steer" && p["session_id"] == "sess-b"),
        "expected steer for sess-b: {rpcs:?}"
    );
    assert!(
        rpcs.iter().all(|(_, _, p)| p["session_id"] != "sess-a"),
        "sess-a must stay untouched: {rpcs:?}"
    );

    // send_spoken sends on B and clears held_enter on B only (never A).
    win.update(&mut v, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].busy_input_mode = None;
            g.0.tabs[0].draft = "held in a".into();
            g.0.selected = 0;
            g.0.submit_busy_draft();
            assert!(g.0.tabs[0].has_held_enter());
            g.0.tabs[1].chat.busy = true;
            g.0.tabs[1].busy_input_mode = None;
            g.0.tabs[1].queue.entries.clear();
        });
        assert!(!crate::voice_conv::send_spoken(
            ws,
            "held in beta",
            None,
            cx
        ));
        cx.read_global::<Pcg, _>(|g, _| {
            assert!(
                g.0.tabs[0].has_held_enter(),
                "send_spoken failure in B must not clear held_enter on A"
            );
            assert!(!g.0.tabs[1].has_held_enter());
            assert!(g.0.spoken.is_none());
            assert_eq!(g.0.tabs[g.0.selected].view_id, view_a);
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter().all(|(_, _, p)| p["session_id"] != "sess-a"),
        "sess-a must stay untouched by voice send: {rpcs:?}"
    );

    // When tab A is opening and tab B is ready, send_later in window B returns false.
    win.update(&mut v, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.selected = 0;
            g.0.refresh_chat();
            assert!(g.0.opening_tab(view_a));
            assert!(!g.0.opening_tab(view_b));
        });
        ws.workspace.composer.text = "ready in b".into();
        assert!(!crate::saved_sidebar::send_later(ws, cx));
    })
    .unwrap();
}

#[gpui::test]
fn escape_respects_sidebar_search_and_new_session_picker_before_stopping(cx: &mut TestAppContext) {
    use gpui::{Focusable, Modifiers};
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.phase = Phase::Online;
        attach_tab(&mut c, &mut rx, "sess-esc", true);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.workspace
            .sidebar
            .agents
            .push(wings_sidebar::model::AgentCardModel {
                profile: "scout".into(),
                display_name: "Scout".into(),
                ..Default::default()
            });
        crate::workspace::cached_panes::redraw_sidebar(ws, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let _ = drain_rpcs(&mut rx);

    // 1. Two-step Escape inside the real sidebar search field never cancels the running turn.
    win.update(&mut v, |ws, w, cx| {
        ws.handle_sidebar_action(wings_sidebar::model::SidebarAction::ToggleSearch, w, cx);
        assert!(
            ws.workspace.sidebar.search_open && crate::chat_search::input::is_focused(ws, w, cx)
        );
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_input("needle");
    v.run_until_parked();
    win.update(&mut v, |ws, w, cx| {
        assert_eq!(ws.workspace.sidebar.search_query, "needle");
        assert!(crate::chat_search::input::is_focused(ws, w, cx));
        assert!(ws.workspace.sidebar.search_focused);
    })
    .unwrap();
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    let stops: Vec<_> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "session.interrupt" || m == "prompt.cancel")
        .collect();
    assert!(
        stops.is_empty(),
        "search Escape must not stop turn: {stops:?}"
    );

    // 2. Escape in the focused composer dismisses an open agent new-session picker first.
    win.update(&mut v, |ws, w, cx| {
        let _ = crate::chat_search::input::blur(ws, w, cx);
        ws.workspace.sidebar.search_open = false;
        ws.workspace.sidebar.search_focused = false;
        crate::workspace::cached_panes::redraw_sidebar(ws, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    if let Some(bounds) = v.debug_bounds("portal-new-session-picker") {
        v.simulate_click(bounds.center(), Modifiers::default());
        v.run_until_parked();
        win.update(&mut v, |ws, w, cx| {
            let h = ws.composer_input.focus_handle(cx);
            w.focus(&h, cx);
            ws.workspace.composer.focused = true;
        })
        .unwrap();
        v.run_until_parked();
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|w, cx| assert!(!wings_sidebar::is_new_session_picker_open(w, cx)));
        let stops: Vec<_> = drain_rpcs(&mut rx)
            .into_iter()
            .filter(|(_, m, _)| m == "session.interrupt" || m == "prompt.cancel")
            .collect();
        assert!(
            stops.is_empty(),
            "picker Escape must not stop turn: {stops:?}"
        );
    } else {
        panic!("expected portal-new-session-picker trigger in sidebar");
    }

    // 3. Once no menu or search field is open, Escape in the focused composer stops the turn.
    win.update(&mut v, |ws, w, cx| {
        let h = ws.composer_input.focus_handle(cx);
        w.focus(&h, cx);
        ws.workspace.composer.focused = true;
        ws.workspace.sidebar.search_focused = false;
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    let stops: Vec<_> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "session.interrupt" || m == "prompt.cancel")
        .collect();
    assert_eq!(
        stops.len(),
        1,
        "clear composer Escape must stop turn: {stops:?}"
    );
}

#[gpui::test]
fn shared_tab_queue_mutation_redraws_peer_window_without_stealing(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    let view_a = cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.phase = Phase::Online;
        attach_tab(&mut c, &mut rx, "sess-shared", true);
        c.tabs[0].queue.parked = true;
        c.tabs[0].queue.entries.push(QueuedPrompt {
            id: "q-shared".into(),
            text: "shared queued prompt".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: None,
        });
        let va = c.tabs[0].view_id;
        cx.set_global(Pcg(c));
        va
    });

    let win_a = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        )
    });
    let mut va_ctx = VisualTestContext::from_window(win_a.into(), cx);
    win_a
        .update(&mut va_ctx, |ws, w, cx| {
            ws.sync_from_client(w, cx);
            assert!(ws.workspace.composer.queue_ui.parked);
        })
        .unwrap();
    va_ctx.run_until_parked();

    let win_b = cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        );
        crate::window_tabs::set_pending_share(cx.entity_id(), Some(view_a), true, cx);
        crate::window_tabs::attach_new_window(view_a, true, cx);
        ws.set_live_draft_snapshot(Some(view_a), String::new(), cx);
        ws
    });
    let mut vb_ctx = VisualTestContext::from_window(win_b.into(), cx);
    win_b
        .update(&mut vb_ctx, |ws, w, cx| {
            ws.sync_from_client(w, cx);
            assert!(crate::window_tabs::view_held(
                cx.entity_id(),
                view_a,
                true,
                cx
            ));
            assert!(super::handle_extended_queue_action(ws, CA::ResumeQueue, cx));
        })
        .unwrap();
    cx.run_until_parked();

    win_a
        .read_with(&va_ctx, |ws, _| {
            assert!(!ws.workspace.composer.queue_ui.parked);
            assert_eq!(
                crate::workspace::draft_store::displayed_view_id(ws),
                Some(view_a)
            );
        })
        .unwrap();
}

#[gpui::test]
fn portal_busy_actions_geometry_focus_offline_and_shortcuts(cx: &mut TestAppContext) {
    use gpui::{Focusable, Modifiers, px};
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        crate::keymap_glue::install(cx);
        assert_eq!(
            wings_ui::shortcuts::hint("composer.send").as_deref(),
            Some("↵")
        );
        let want_queue = if cfg!(target_os = "macos") {
            "⌘↵"
        } else {
            "Ctrl+↵"
        };
        assert_eq!(
            wings_ui::shortcuts::hint("composer.queue").as_deref(),
            Some(want_queue)
        );
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.phase = Phase::Online;
        attach_tab(&mut c, &mut rx, "sess-cta", true);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        let h = ws.composer_input.focus_handle(cx);
        w.focus(&h, cx);
        ws.workspace.composer.focused = true;
        ws.composer_input
            .update(cx, |i, cx| i.set_text("follow up", cx));
        ws.workspace.composer.text = "follow up".into();
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].draft = "follow up".into());
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let _ = drain_rpcs(&mut rx);

    // Busy with typed text keeps primary Stop (no `composer-send`), ordered Steer · Queue · Stop,
    // each 36x36 with 2px gaps (`portal-actions.tsx:94-148`, `portal-composer.css:1141`).
    assert!(v.debug_bounds("composer-send").is_none());
    let steer = v.debug_bounds("portal-composer-steer").expect("steer");
    let queue = v.debug_bounds("portal-composer-queue").expect("queue");
    let stop = v.debug_bounds("portal-composer-stop").expect("stop");
    for b in [steer, queue, stop] {
        assert_eq!(b.size.width, px(36.0));
        assert_eq!(b.size.height, px(36.0));
    }
    assert_eq!(queue.left() - steer.right(), px(2.0));
    assert_eq!(stop.left() - queue.right(), px(2.0));
    assert_eq!(steer.top(), queue.top());
    assert_eq!(queue.top(), stop.top());

    // Offline keeps Steer and Queue mounted at identical bounds but non-clickable, while Stop
    // stays clickable (Row 24) and focus stays in the message box.
    win.update(&mut v, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        ws.sync_from_client(w, cx);
        assert!(ws.workspace.composer.send_disabled);
        assert!(ws.workspace.composer.queue_ui.can_steer_draft);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    assert_eq!(v.debug_bounds("portal-composer-steer"), Some(steer));
    assert_eq!(v.debug_bounds("portal-composer-queue"), Some(queue));
    v.simulate_click(steer.center(), Modifiers::default());
    v.simulate_click(queue.center(), Modifiers::default());
    v.run_until_parked();
    assert!(drain_rpcs(&mut rx).is_empty());
    win.read_with(&v, |ws, cx| {
        assert_eq!(ws.workspace.composer.text, "follow up");
        assert!(cx.global::<Pcg>().0.tabs[0].queue.entries.is_empty());
    })
    .unwrap();

    // Clicking Stop online with text typed sends `session.interrupt` and keeps composer focused.
    win.update(&mut v, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        ws.sync_from_client(w, cx);
        let h = ws.composer_input.focus_handle(cx);
        w.focus(&h, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let _ = drain_rpcs(&mut rx);
    v.simulate_click(stop.center(), Modifiers::default());
    v.run_until_parked();
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, _)| m == "session.interrupt"));
    assert!(rpcs.iter().all(|(_, m, _)| m != "prompt.submit"));
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
    })
    .unwrap();
}
