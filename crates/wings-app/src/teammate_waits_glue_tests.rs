use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    WindowHandle, div, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction as CA;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::teammate_waits::TeammateDelivery;
use wings_protocol::core::{Client, Phase};
use wings_ui::Theme;

use super::*;
use crate::globals::register_globals;
use crate::workspace::workspace_scroll::dock_foot;
use crate::{RuntimeOptions, install_test_guards};

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        // Showing a chat reads its goal, loop and heartbeat once; that is not under test here.
        if let Command::Rpc { method, params, .. } = cmd
            && method != "session.control.read"
        {
            out.push((method, params));
        }
    }
    out
}

fn take_rpc_id(rx: &mut UnboundedReceiver<Command>, want: &str) -> (u64, Value) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == want
        {
            return (id, params);
        }
    }
    panic!("expected rpc {want}");
}

fn take_fork(rx: &mut UnboundedReceiver<Command>) -> (u64, UnboundedReceiver<Command>) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { slot, commands } = cmd {
            return (slot, commands);
        }
    }
    panic!("expected Command::Fork");
}

fn delivery(id: &str, target: &str, state: &str) -> TeammateDelivery {
    TeammateDelivery {
        delivery_id: id.into(),
        target: target.into(),
        target_handle: format!("@{target}"),
        state: state.into(),
        since: 100.0,
        preview: "Please check".into(),
        waiting_on: None,
        reason: (state == "failed").then(|| "delivery_timeout".into()),
        error: None,
    }
}

fn bot_client_with_roster(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
    u64,
    u64,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    let conn = Connection {
        url: "http://127.0.0.1:18649".into(),
        token: "tok".into(),
        ..Connection::default()
    };
    client.connect(conn);
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let (roster_id, _) = take_rpc_id(&mut rx, "profiles.list");
    client.event(Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "display_name": "Default", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "birch", "display_name": "Birch Bot", "last_session": null, "canonical_session": null, "worker_session": null},
            ]
        })),
    });
    while rx.try_recv().is_ok() {}

    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-a".into();
    client.tabs[0].bot_root = None;
    client.new_tab();
    client.tabs[1].chat.id = "sess-bot".into();
    client.tabs[1].bot_root = Some("bot-root-1".into());
    client.tabs[1].teammate_waits = vec![
        delivery("d-work", "birch", "working"),
        delivery("d-fail", "ghost", "failed"),
    ];
    let vid_a = client.tabs[0].view_id;
    let vid_b = client.tabs[1].view_id;
    client.selected = 0;
    while rx.try_recv().is_ok() {}

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1);
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vid_b, String::new()));
        ws.live.multi_window_pinned = true;
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx, vid_a, vid_b)
}

#[gpui::test]
fn poll_respects_bot_root_throttle_and_pinned_displayed_view(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, vid_a, _vid_b) = bot_client_with_roster(cx);
    let t0 = cx.background_executor.now();
    win.update(&mut vcx, |ws, _w, cx| {
        assert!(ws.poll_teammate_waits(cx));
        assert!(!poll_teammate_waits_at(ws, t0 + Duration::from_secs(4), cx));
    })
    .unwrap();

    assert_eq!(
        drain_rpcs(&mut rx),
        vec![("bot_delivery.list".into(), json!({ "profile": "default" }))]
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
    });

    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[1].teammate_waits_unsupported = true);
    win.update(&mut vcx, |ws, _w, cx| {
        assert!(!poll_teammate_waits_at(
            ws,
            t0 + TEAMMATE_WAITS_POLL_INTERVAL,
            cx
        ));
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, 424_242, String::new()));
        assert!(!poll_teammate_waits_at(
            ws,
            t0 + Duration::from_secs(10),
            cx
        ));
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn open_unopened_teammate_uses_canonical_bot_attach_and_preserves_window_binding(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx, vid_a, vid_b) = bot_client_with_roster(cx);
    // Warm the 5 s delivery throttle so subsequent poll_teammate_waits calls prove the
    // pending Bot Chat visit advances independently of the delivery-list throttle.
    win.update(&mut vcx, |ws, _w, cx| assert!(ws.poll_teammate_waits(cx)))
        .unwrap();
    let _ = drain_rpcs(&mut rx);

    win.update(&mut vcx, |ws, w, cx| {
        let theme = Theme::dark();
        assert!(render_strip_at(ws, 160.0, &theme, cx).is_some());
        assert!(!ws.handle_teammate_wait_action(&CA::ToggleTodos, Some(w), cx));
        assert!(ws.handle_teammate_wait_action(&CA::dismiss_teammate_wait("d-work"), Some(w), cx));
        assert!(ws.handle_teammate_wait_action(&CA::dismiss_teammate_wait("d-fail"), Some(w), cx));
        assert!(ws.handle_teammate_wait_action(&CA::open_teammate_wait("ghost"), Some(w), cx));
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(!c.dismissed_deliveries.contains("d-work"));
        assert!(c.dismissed_deliveries.contains("d-fail"));
        assert_eq!(
            resolve_target_on_client(c, &c.tabs[1].teammate_waits[0]),
            ("Birch Bot".into(), true)
        );
        assert!(!resolve_target_on_client(c, &c.tabs[1].teammate_waits[1]).1);
    });

    // Clicking Open on unopened "birch" calls start_bot (forks slot, no blank draft tab).
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_teammate_wait_action(&CA::open_teammate_wait("birch"), Some(w), cx));
        // Repeating Open while pending neither forks twice nor mints a draft.
        assert!(ws.handle_teammate_wait_action(&CA::open_teammate_wait("birch"), Some(w), cx));
        assert_eq!(displayed_view_id(ws), Some(vid_b));
    })
    .unwrap();
    let (slot, mut birch_rx) = take_fork(&mut rx);
    assert!(matches!(
        birch_rx.try_recv(),
        Ok(Command::Connect(conn)) if conn.profile == "birch"
    ));
    assert!(drain_rpcs(&mut rx).is_empty());
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "must not create a blank draft tab");
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
        assert_eq!(c.bot_pending(), Some("birch"));
    });

    // Another window polling must not cancel the originating window's pending visit.
    let other_win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.multi_window_pinned = true;
        ws
    });
    let mut other_vcx = VisualTestContext::from_window(other_win.into(), cx);
    other_win
        .update(&mut other_vcx, |ws, _w, cx| {
            let _ = ws.poll_teammate_waits(cx);
        })
        .unwrap();
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.bot_pending(), Some("birch")));

    // Birch slot connects -> poll advances Dial -> Lookup (session.list).
    let agent_ev = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(agent_ev(Event::Connecting(String::new())));
        c.event(agent_ev(Event::Connected));
    });
    while birch_rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, _w, cx| {
        let _ = ws.poll_teammate_waits(cx);
        assert_eq!(displayed_view_id(ws), Some(vid_b));
    })
    .unwrap();
    let (list_id, list_params) = take_rpc_id(&mut birch_rx, "session.list");
    assert_eq!(list_params["profile"], "birch");
    assert_eq!(list_params["title"], "Bot Chat");

    // Lookup finds canonical Bot Chat -> poll advances Lookup -> Attach (session.resume).
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(agent_ev(Event::Result {
            id: list_id,
            result: Ok(json!({
                "scope": "stored",
                "sessions": [{
                    "id": "birch-root",
                    "session_id": "birch-tip",
                    "resolved_id": "birch-tip",
                    "root_title": "Bot Chat",
                    "title": ""
                }]
            })),
        }));
    });
    win.update(&mut vcx, |ws, _w, cx| {
        let _ = ws.poll_teammate_waits(cx);
    })
    .unwrap();
    let (resume_id, resume_params) = take_rpc_id(&mut birch_rx, "session.resume");
    assert_eq!(resume_params["session_id"], "birch-tip");

    // Resume completes -> pinned window fronts canonical Bot Chat while client.selected stays on A.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(agent_ev(Event::Result {
            id: resume_id,
            result: Ok(json!({
                "session_id": "birch-tip",
                "stored_session_id": "birch-tip",
                "subscription_id": "sub-birch",
                "info": { "profile": "birch" }
            })),
        }));
    });
    let birch_vid = win
        .update(&mut vcx, |ws, _w, cx| {
            assert!(ws.poll_teammate_waits(cx));
            displayed_view_id(ws).expect("pinned window moved to canonical bot chat")
        })
        .unwrap();
    assert_ne!(birch_vid, vid_a);
    assert_ne!(birch_vid, vid_b);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.bot_pending(), None);
        assert_eq!(c.tabs.len(), 3);
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
        let tab = c
            .tabs
            .iter()
            .find(|t| t.view_id == birch_vid)
            .expect("birch tab");
        assert_eq!(tab.profile, "birch");
        assert_eq!(tab.bot_root.as_deref(), Some("birch-root"));
    });
    while birch_rx.try_recv().is_ok() {}
    while rx.try_recv().is_ok() {}

    // Switching back to vid_b and repeating Open fronts the exact same canonical tab (no new tab).
    win.update(&mut vcx, |ws, w, cx| {
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vid_b, String::new()));
        assert!(ws.handle_teammate_wait_action(&CA::open_teammate_wait("birch"), Some(w), cx));
        assert_eq!(displayed_view_id(ws), Some(birch_vid));
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 3);
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
    });
    let repeat_rpcs = drain_rpcs(&mut birch_rx);
    assert!(
        !repeat_rpcs.iter().any(|(m, _)| matches!(
            m.as_str(),
            "session.list" | "session.resume" | "session.create"
        )),
        "repeat Open must front existing canonical tab without re-lookup: {repeat_rpcs:?}"
    );
    let mut root_forked = false;
    while let Ok(cmd) = rx.try_recv() {
        root_forked |= matches!(cmd, Command::Fork { .. });
    }
    assert!(!root_forked, "repeat Open must not fork again");
}

#[gpui::test]
fn open_teammate_cancels_pending_bot_when_originating_window_navigates_away(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx, vid_a, _vid_b) = bot_client_with_roster(cx);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_teammate_wait_action(&CA::open_teammate_wait("birch"), Some(w), cx));
    })
    .unwrap();
    let _ = take_fork(&mut rx);
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.bot_pending(), Some("birch")));

    win.update(&mut vcx, |ws, _w, cx| {
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vid_a, String::new()));
        assert!(!ws.poll_teammate_waits(cx));
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.bot_pending(), None);
        assert_eq!(c.tabs.len(), 2);
    });
}

struct DockMeasureHarness {
    ws: gpui::Entity<WingsWorkspace>,
    has_grip: bool,
    surf_h: Rc<Cell<gpui::Pixels>>,
    total_h: Rc<Cell<gpui::Pixels>>,
}

impl Render for DockMeasureHarness {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::dark();
        let bg = theme.canvas();
        let editor = div().w_full().h(px(44.0));
        let composer = if self.has_grip {
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(div().w_full().h(px(80.0)))
                .child(editor)
        } else {
            editor
        };
        let (foot, measured_surf) = dock_foot(composer, bg, self.has_grip, None);
        let wrapped = self.ws.update(cx, |ws, cx| {
            ws.wrap_dock_foot_with_teammate_waits(foot, bg, &theme, cx)
        });
        let out_surf = Rc::clone(&self.surf_h);
        let out_total = Rc::clone(&self.total_h);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0())
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .child(wrapped)
                    .on_children_prepainted(move |children, _, _| {
                        if let Some(fb) = children.first() {
                            out_total.set(fb.size.height);
                        }
                        out_surf.set(measured_surf.get());
                    }),
            )
    }
}

#[gpui::test]
fn wrap_dock_foot_preserves_editor_surface_measurement(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx, vid_a, _vid_b) = bot_client_with_roster(cx);
    let ws_entity = win.entity(&vcx).unwrap();
    for has_grip in [false, true] {
        let surf_h = Rc::new(Cell::new(px(0.0)));
        let total_h = Rc::new(Cell::new(px(0.0)));
        let h_surf = Rc::clone(&surf_h);
        let h_total = Rc::clone(&total_h);
        let ws_clone = ws_entity.clone();
        let harness = cx.open_window(size(px(800.0), px(600.0)), |_, _| DockMeasureHarness {
            ws: ws_clone,
            has_grip,
            surf_h: h_surf,
            total_h: h_total,
        });
        let mut hvcx = VisualTestContext::from_window(harness.into(), cx);
        hvcx.refresh().unwrap();
        hvcx.run_until_parked();
        assert_eq!(surf_h.get(), px(44.0), "has_grip={has_grip}");
        let min_expected = if has_grip { 80.0 + 44.0 } else { 44.0 } + 16.0 + 12.0 + 10.0;
        assert!(
            f32::from(total_h.get()) > min_expected,
            "has_grip={has_grip} total={:?}",
            total_h.get()
        );
    }

    // Non-bot tab A returns dock_foot untouched (preserves its 16 px top padding).
    win.update(&mut vcx, |ws, _w, cx| {
        let theme = Theme::light();
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vid_a, String::new()));
        let mut plain =
            ws.wrap_dock_foot_with_teammate_waits(div().pt(px(16.0)), theme.canvas(), &theme, cx);
        assert_eq!(plain.style().padding.top, Some(px(16.0).into()));
        let _ = plain.into_any_element();
    })
    .unwrap();
}
