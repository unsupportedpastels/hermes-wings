use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

use gpui::{VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_shell::model::ShellAction;
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use crate::globals::{
    ProtocolClientGlobal as Pcg, RuntimeGlobal, WebViewHostGlobal, register_globals,
};
use crate::live_project::live_project_glue::drain_dirty_changes;
use crate::runtime::{Inbox, RuntimeHandle};
use crate::{RuntimeOptions, install_test_guards};

struct LiveHarness {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
    _events_tx: mpsc::Sender<Event>,
    _wire_rx: UnboundedReceiver<Command>,
}

fn gw_event(ty: &str, sid: &str, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": ty, "session_id": sid, "payload": payload}),
    }
}

fn finish_bootstrap(c: &mut Client, rx: &mut UnboundedReceiver<Command>) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd {
            let reply = match method.as_str() {
                "session.list" => Some(json!({"sessions": [], "next_cursor": ""})),
                "inbox.list" => Some(json!({"items": [], "unread_count": 0})),
                "projects.tree" => Some(json!({"projects": []})),
                _ => None,
            };
            if let Some(body) = reply {
                c.event(Event::Result {
                    id,
                    result: Ok(body),
                });
            }
        }
    }
}

fn setup_live(cx: &mut gpui::TestAppContext) -> LiveHarness {
    install_test_guards();
    let ((wtx, mut wrx), (etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _), (_, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready_rx) = Inbox::from_channel(erx);
    let handle = RuntimeHandle::from_parts(wtx, inbox, ready_rx, broker);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let cn = Connection {
            url: "http://127.0.0.1:18660".into(),
            ..Default::default()
        };
        ws.connect_connection(cn, w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("dial".into()));
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
        cx.update_global::<Pcg, _>(|g, _| finish_bootstrap(&mut g.0, &mut wrx));
        ws.shell.toasts.clear();
        ws.workspace.active_session_id = Some("s1".into());
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.id = "s1".into());
    })
    .expect("setup live harness");
    LiveHarness {
        win,
        vcx,
        _events_tx: etx,
        _wire_rx: wrx,
    }
}

fn push_and_drain(h: &mut LiveHarness, events: Vec<Event>) {
    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                for ev in events {
                    g.0.event(ev);
                }
            });
            drain_dirty_changes(ws, false, w, cx);
        })
        .expect("push and drain");
    h.vcx.run_until_parked();
}

fn advance_ms(h: &mut LiveHarness, ms: u64) {
    h.vcx
        .background_executor
        .advance_clock(Duration::from_millis(ms));
    h.vcx.run_until_parked();
}

fn has_toast(h: &mut LiveHarness, id: &str) -> bool {
    h.win
        .update(&mut h.vcx, |ws, _, _| {
            ws.shell.toasts.iter().any(|t| t.id == id)
        })
        .expect("check toast")
}

fn set_active_session(h: &mut LiveHarness, sid: &str) {
    h.win
        .update(&mut h.vcx, |ws, _, cx| {
            ws.workspace.active_session_id = Some(sid.into());
            cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.id = sid.into());
        })
        .expect("set active session");
}

fn session_clear_events(h: &mut LiveHarness, sid: &str, key: &str) -> Vec<NotificationEvent> {
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(gw_event(
                    "notification.clear",
                    sid,
                    json!({"key": key, "scope": "session"}),
                ));
                g.0.take_notification_events()
            })
        })
        .expect("probe session clear")
}

fn ttl_snapshot(h: &mut LiveHarness) -> (usize, usize, Option<u64>) {
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            cx.has_global::<ToastTtlState>().then(|| {
                let s = cx.global::<ToastTtlState>();
                (
                    s.active.len(),
                    s.entities.len(),
                    s.next_wake.as_ref().map(|w| w.id),
                )
            })
        })
        .expect("read ttl state")
        .unwrap_or((0, 0, None))
}

fn shutdown(h: &mut LiveHarness) {
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
        })
        .expect("shutdown runtime");
}

fn host_messages(rec: &RecordingWebView) -> Vec<Value> {
    rec.calls()
        .iter()
        .filter_map(|c| {
            let raw = c.strip_prefix("evaluate_script window.__wingsRecv&&window.__wingsRecv(")?;
            serde_json::from_str(raw.strip_suffix(')')?).ok()
        })
        .collect()
}

#[gpui::test]
fn explicit_ttl_ms_auto_dismisses_and_clamps_overflow(cx: &mut gpui::TestAppContext) {
    assert_eq!(clamp_ttl_duration(0), None);
    assert_eq!(
        clamp_ttl_duration(u64::MAX),
        Some(Duration::from_millis(MAX_TOAST_TTL_MS))
    );

    let mut h = setup_live(cx);
    let anon_id = h
        .win
        .update(&mut h.vcx, |ws, _, _| {
            format!("gw:anon-{}", ws.next_toast_id)
        })
        .expect("read seq");
    push_and_drain(
        &mut h,
        vec![
            gw_event(
                "notification.show",
                "",
                json!({"text": "Keyed", "level": "info", "kind": "ttl", "ttl_ms": 1200, "key": "k1"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Anon", "level": "warn", "kind": "ttl", "ttl_ms": 1800}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Huge", "level": "info", "kind": "ttl", "ttl_ms": u64::MAX, "key": "huge"}),
            ),
        ],
    );
    assert!(
        has_toast(&mut h, "gw:k1") && has_toast(&mut h, &anon_id) && has_toast(&mut h, "gw:huge")
    );

    advance_ms(&mut h, 1199);
    assert!(
        has_toast(&mut h, "gw:k1") && has_toast(&mut h, &anon_id) && has_toast(&mut h, "gw:huge")
    );

    advance_ms(&mut h, 1);
    assert!(
        !has_toast(&mut h, "gw:k1") && has_toast(&mut h, &anon_id) && has_toast(&mut h, "gw:huge")
    );

    advance_ms(&mut h, 600);
    assert!(!has_toast(&mut h, &anon_id) && has_toast(&mut h, "gw:huge"));

    // Do not advance 24.8 days across live status ticks; clamping is asserted above,
    // and `gw:huge` stays present well past normal TTLs.
    advance_ms(&mut h, 10_000);
    assert!(has_toast(&mut h, "gw:huge"));
    shutdown(&mut h);
}

#[gpui::test]
fn ttl_missing_or_zero_defaults_to_5000ms_for_info_and_success_only(cx: &mut gpui::TestAppContext) {
    let mut h = setup_live(cx);
    let parsed = h
        .win
        .update(&mut h.vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(gw_event(
                    "notification.show",
                    "",
                    json!({"text": "Probe", "level": "info", "kind": "ttl"}),
                ));
                g.0.take_notification_events()
            })
        })
        .expect("probe protocol");
    assert!(
        matches!(
            parsed.as_slice(),
            [NotificationEvent::Show {
                duration_ms: Some(5_000),
                ..
            }]
        ),
        "unexpected parsed event from wings-protocol: {parsed:?}"
    );
    push_and_drain(
        &mut h,
        vec![
            gw_event(
                "notification.show",
                "",
                json!({"text": "Info miss", "level": "info", "kind": "ttl", "key": "i-miss"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Ok zero", "level": "success", "kind": "ttl", "ttl_ms": 0, "key": "s-zero"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Warn miss", "level": "warn", "kind": "ttl", "key": "w-miss"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Err zero", "level": "error", "kind": "ttl", "ttl_ms": 0, "key": "e-zero"}),
            ),
        ],
    );

    advance_ms(&mut h, 4999);
    assert!(
        has_toast(&mut h, "gw:i-miss")
            && has_toast(&mut h, "gw:s-zero")
            && has_toast(&mut h, "gw:w-miss")
            && has_toast(&mut h, "gw:e-zero")
    );

    advance_ms(&mut h, 1);
    let rem = (
        has_toast(&mut h, "gw:i-miss"),
        has_toast(&mut h, "gw:s-zero"),
    );
    assert_eq!(
        rem,
        (false, false),
        "info/success ttl defaults did not expire"
    );
    assert!(has_toast(&mut h, "gw:w-miss") && has_toast(&mut h, "gw:e-zero"));

    advance_ms(&mut h, 10_000);
    assert!(has_toast(&mut h, "gw:w-miss") && has_toast(&mut h, "gw:e-zero"));
    shutdown(&mut h);
}

#[gpui::test]
fn generation_mismatch_ignores_stale_dismiss(cx: &mut gpui::TestAppContext) {
    let mut h = setup_live(cx);
    // Unit check on ToastTtlState directly: overwritten deadline suppresses early firing.
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            let entity = cx.entity_id();
            let now = cx.background_executor().now();
            let mut state = ToastTtlState::default();
            state.entities.insert(
                entity,
                WatchedEntity {
                    weak: cx.weak_entity(),
                    _release: cx.on_release(|_, _| {}),
                },
            );
            let t1 = now + Duration::from_millis(100);
            let t2 = now + Duration::from_millis(300);
            state.arm(entity, "gw:x".into(), t1, None);
            state.arm(entity, "gw:x".into(), t2, None);
            assert!(state.take_due(t1).is_empty());
            assert_eq!(state.take_due(t2).len(), 1);
            assert!(state.take_due(t2).is_empty());
        })
        .expect("unit deadline check");

    // Replace with longer TTL, replace with sticky, manual dismiss, and clear-then-reshow.
    push_and_drain(
        &mut h,
        vec![
            gw_event(
                "notification.show",
                "",
                json!({"text": "V1", "level": "info", "kind": "ttl", "ttl_ms": 1000, "key": "rep"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Ttl", "level": "info", "kind": "ttl", "ttl_ms": 1000, "key": "stk"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Manual", "level": "info", "kind": "ttl", "ttl_ms": 1000, "key": "man"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Cleared", "level": "info", "kind": "ttl", "ttl_ms": 1000, "key": "clr"}),
            ),
        ],
    );

    advance_ms(&mut h, 500);
    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::DismissToast("gw:man".into()), w, cx);
        })
        .expect("manual dismiss");
    push_and_drain(
        &mut h,
        vec![
            gw_event(
                "notification.show",
                "",
                json!({"text": "V2", "level": "info", "kind": "ttl", "ttl_ms": 3000, "key": "rep"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Sticky", "level": "info", "kind": "sticky", "key": "stk"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Manual2", "level": "info", "kind": "ttl", "ttl_ms": 3000, "key": "man"}),
            ),
            gw_event("notification.clear", "", json!({"key": "clr"})),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Reborn", "level": "info", "kind": "sticky", "key": "clr"}),
            ),
        ],
    );

    // Past original 1000ms deadline: none of the replaced/reborn toasts may dismiss.
    advance_ms(&mut h, 600);
    assert!(
        has_toast(&mut h, "gw:rep")
            && has_toast(&mut h, "gw:stk")
            && has_toast(&mut h, "gw:man")
            && has_toast(&mut h, "gw:clr")
    );

    // Past new 3000ms deadline: TTL replacements dismiss; sticky ones remain.
    advance_ms(&mut h, 2400);
    assert!(!has_toast(&mut h, "gw:rep") && !has_toast(&mut h, "gw:man"));
    assert!(has_toast(&mut h, "gw:stk") && has_toast(&mut h, "gw:clr"));
    shutdown(&mut h);
}

#[gpui::test]
fn non_ttl_persistent_notice_stays_until_manual_dismiss(cx: &mut gpui::TestAppContext) {
    let mut h = setup_live(cx);
    push_and_drain(
        &mut h,
        vec![
            gw_event(
                "notification.show",
                "",
                json!({"text": "Sticky", "level": "success", "kind": "sticky", "ttl_ms": 200, "key": "p1"}),
            ),
            gw_event(
                "notification.show",
                "",
                json!({"text": "Agent", "level": "info", "kind": "agent", "ttl_ms": 200, "key": "p2"}),
            ),
        ],
    );

    advance_ms(&mut h, 15_000);
    assert!(has_toast(&mut h, "gw:p1") && has_toast(&mut h, "gw:p2"));

    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::DismissToast("gw:p1".into()), w, cx);
            ws.handle_shell_action(ShellAction::DismissToast("gw:p2".into()), w, cx);
        })
        .expect("manual dismiss persistent");
    assert!(!has_toast(&mut h, "gw:p1") && !has_toast(&mut h, "gw:p2"));
    shutdown(&mut h);
}

#[gpui::test]
fn skin_changed_syncs_theme_to_mounted_secondary_webview(cx: &mut gpui::TestAppContext) {
    let mut h = setup_live(cx);
    let rec = h
        .win
        .update(&mut h.vcx, |ws, w, cx| {
            let browser_host = BrowserHost::recording(
                Rc::new(RefCell::new(Vec::new())),
                Rc::new(RefCell::new(Vec::new())),
                None,
            );
            let rec = RecordingWebView::new(&WebViewConfig::default(), browser_host);
            let rec_for_host = rec.clone();
            cx.update_global::<WebViewHostGlobal, _>(|global, _| {
                global
                    .test_host_mut()
                    .ensure_surface_with(SecondarySurface::Settings, || {
                        Ok((Box::new(rec_for_host), None))
                    })
                    .expect("mount recording webview");
            });
            let ready =
                json!({"type": "guest.ready", "payload": {"bootMs": 1, "route": "/settings"}})
                    .to_string();
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ready, w, cx);
            rec
        })
        .expect("mount webview");

    let before = host_messages(&rec).len();
    push_and_drain(
        &mut h,
        vec![gw_event("skin.changed", "", json!({"name": "noir"}))],
    );
    let after_noir = host_messages(&rec);
    let noir_events: Vec<&Value> = after_noir[before..]
        .iter()
        .filter(|v| v["type"] == "host.themeChanged")
        .collect();
    assert_eq!(noir_events.len(), 1);
    assert_eq!(noir_events[0]["payload"]["skin"], "noir");

    let before_unknown = after_noir.len();
    push_and_drain(
        &mut h,
        vec![gw_event("skin.changed", "", json!({"name": "not-a-skin"}))],
    );
    let after_unknown = host_messages(&rec);
    assert!(
        after_unknown[before_unknown..]
            .iter()
            .all(|v| v["type"] != "host.themeChanged")
    );

    let skin = h
        .win
        .update(&mut h.vcx, |ws, _, _| ws.skin.clone())
        .expect("read skin");
    assert_eq!(skin, "noir");
    shutdown(&mut h);
}

#[gpui::test]
fn manual_dismiss_replacement_prune_and_release_clean_state(cx: &mut gpui::TestAppContext) {
    let show = |k: &str, ms: u64| {
        gw_event(
            "notification.show",
            "",
            json!({"text": "T", "level": "info", "kind": "ttl", "ttl_ms": ms, "key": k}),
        )
    };
    let mut h = setup_live(cx);
    push_and_drain(&mut h, vec![show("k", 5_000)]);
    let (active, entities, wake1) = ttl_snapshot(&mut h);
    assert_eq!((active, entities), (1, 1));
    assert!(wake1.is_some());
    // Manual dismiss immediately prunes `active` and drops the sole wake task.
    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::DismissToast("gw:k".into()), w, cx);
        })
        .expect("dismiss");
    assert_eq!(ttl_snapshot(&mut h), (0, 1, None));
    // Repeated huge-TTL replacements coalesce onto one wake; shorter TTL replaces prior task.
    push_and_drain(&mut h, vec![show("k", 5_000)]);
    let wake_long = ttl_snapshot(&mut h).2;
    for _ in 0..10 {
        push_and_drain(&mut h, vec![show("k", u64::MAX)]);
    }
    assert_eq!(ttl_snapshot(&mut h), (1, 1, wake_long));
    push_and_drain(&mut h, vec![show("k", 1_000)]);
    let wake_short = ttl_snapshot(&mut h).2;
    assert!(wake_short.is_some() && wake_short != wake_long);
    advance_ms(&mut h, 1_000);
    assert!(!has_toast(&mut h, "gw:k") && ttl_snapshot(&mut h) == (0, 1, None));
    // Empty drain prunes externally removed toasts; window release clears per-entity state.
    push_and_drain(&mut h, vec![show("ext", 5_000)]);
    h.win
        .update(&mut h.vcx, |ws, _, _| ws.shell.toasts.clear())
        .expect("clear");
    push_and_drain(&mut h, vec![]);
    assert_eq!(ttl_snapshot(&mut h), (0, 1, None));
    push_and_drain(&mut h, vec![show("rel", 5_000)]);
    shutdown(&mut h);
    h.win
        .update(&mut h.vcx, |_, w, _| w.remove_window())
        .expect("remove");
    h.vcx.run_until_parked();
    let after = cx.update(|app| {
        let s = app.global::<ToastTtlState>();
        (s.active.len(), s.entities.len(), s.next_wake.is_some())
    });
    assert_eq!(after, (0, 0, false));
}

#[gpui::test]
fn ttl_expiry_and_manual_dismiss_release_only_matching_owner(cx: &mut gpui::TestAppContext) {
    let ttl = |sid: &str, key: &str, ms: u64| {
        gw_event(
            "notification.show",
            sid,
            json!({"text": key, "level": "info", "kind": "ttl", "ttl_ms": ms, "key": key}),
        )
    };
    let sticky = |sid: &str, key: &str| {
        gw_event(
            "notification.show",
            sid,
            json!({"text": key, "level": "info", "kind": "sticky", "key": key}),
        )
    };
    let clear = |sid: &str, key: &str| {
        gw_event(
            "notification.clear",
            sid,
            json!({"key": key, "scope": "session"}),
        )
    };
    let mut h = setup_live(cx);

    // 1. Expired session-scoped TTL releases `s1` so a later `s2` sticky clears cleanly.
    push_and_drain(&mut h, vec![ttl("s1", "reuse", 500)]);
    advance_ms(&mut h, 500);
    assert!(!has_toast(&mut h, "gw:reuse"));
    set_active_session(&mut h, "s2");
    push_and_drain(&mut h, vec![sticky("s2", "reuse")]);
    assert_eq!(
        session_clear_events(&mut h, "s2", "reuse"),
        vec![NotificationEvent::Clear {
            id: "reuse".into(),
            session_id: Some("s2".into()),
        }]
    );

    // 2. Sessionless TTL passes `Some("")` (not `None`), leaving `s1` and `s2` sticky intact.
    set_active_session(&mut h, "s1");
    push_and_drain(&mut h, vec![sticky("s1", "mixed")]);
    set_active_session(&mut h, "s2");
    push_and_drain(&mut h, vec![sticky("s2", "mixed"), ttl("", "mixed", 500)]);
    advance_ms(&mut h, 500);
    assert!(session_clear_events(&mut h, "s1", "mixed").is_empty());
    assert_eq!(
        session_clear_events(&mut h, "s2", "mixed"),
        vec![NotificationEvent::Clear {
            id: "mixed".into(),
            session_id: None,
        }]
    );

    // 3. Solo sessionless TTL releases `NO_SESSION_OWNER` so later `s2` sticky clears cleanly.
    push_and_drain(&mut h, vec![ttl("", "solo-anon", 500)]);
    advance_ms(&mut h, 500);
    push_and_drain(
        &mut h,
        vec![sticky("s2", "solo-anon"), clear("s2", "solo-anon")],
    );
    assert!(!has_toast(&mut h, "gw:solo-anon"));

    // 4. Manual dismiss of sessionless TTL releases only `""`; sticky `s1` survives.
    set_active_session(&mut h, "s1");
    push_and_drain(
        &mut h,
        vec![sticky("s1", "man-mix"), ttl("", "man-mix", 5_000)],
    );
    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::DismissToast("gw:man-mix".into()), w, cx);
        })
        .expect("manual dismiss mixed");
    assert!(session_clear_events(&mut h, "s2", "man-mix").is_empty());
    assert_eq!(session_clear_events(&mut h, "s1", "man-mix").len(), 1);
    push_and_drain(&mut h, vec![ttl("s1", "man-solo", 5_000)]);
    h.win
        .update(&mut h.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::DismissToast("gw:man-solo".into()), w, cx);
        })
        .expect("manual dismiss solo");
    set_active_session(&mut h, "s2");
    push_and_drain(&mut h, vec![sticky("s2", "man-solo")]);
    assert_eq!(
        session_clear_events(&mut h, "s2", "man-solo"),
        vec![NotificationEvent::Clear {
            id: "man-solo".into(),
            session_id: Some("s2".into()),
        }]
    );

    // 5. Same-owner TTL->sticky upgrade keeps `s1`; cross-owner TTL->sticky releases `s1`.
    set_active_session(&mut h, "s1");
    push_and_drain(&mut h, vec![ttl("s1", "up", 500), sticky("s1", "up")]);
    assert!(session_clear_events(&mut h, "s2", "up").is_empty());
    assert_eq!(
        session_clear_events(&mut h, "s1", "up"),
        vec![NotificationEvent::Clear {
            id: "up".into(),
            session_id: Some("s1".into()),
        }]
    );
    push_and_drain(&mut h, vec![ttl("s1", "swap", 5_000)]);
    set_active_session(&mut h, "s2");
    push_and_drain(&mut h, vec![sticky("s2", "swap")]);
    push_and_drain(&mut h, vec![clear("s2", "swap")]);
    assert!(!has_toast(&mut h, "gw:swap"));

    // 6. Anonymous TTL never dismisses a keyed sessionless notice colliding with `anon-<seq>`.
    let seq = h
        .win
        .update(&mut h.vcx, |ws, _, _| ws.next_toast_id)
        .expect("read seq");
    let collide = format!("anon-{seq}");
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(sticky("", &collide));
                let _ = g.0.take_notification_events();
            });
        })
        .expect("seed keyed sessionless owner");
    push_and_drain(
        &mut h,
        vec![gw_event(
            "notification.show",
            "",
            json!({"text": "Anon", "level": "info", "kind": "ttl", "ttl_ms": 500}),
        )],
    );
    advance_ms(&mut h, 500);
    assert!(session_clear_events(&mut h, "s1", &collide).is_empty());

    // 7. Rejected background `Show` for `s1` suppresses stale TTL release of `s1`.
    set_active_session(&mut h, "s1");
    push_and_drain(&mut h, vec![ttl("s1", "bg", 500)]);
    set_active_session(&mut h, "s2");
    push_and_drain(&mut h, vec![sticky("s1", "bg")]);
    advance_ms(&mut h, 500);
    assert!(session_clear_events(&mut h, "s2", "bg").is_empty());
    assert_eq!(session_clear_events(&mut h, "s1", "bg").len(), 1);

    // 8. Stale `connection_generation`, wrong slot/profile, or offline phase skips release.
    set_active_session(&mut h, "s1");
    push_and_drain(&mut h, vec![ttl("s1", "gen-k", 500)]);
    let (gen_id, slot, profile) = h
        .win
        .update(&mut h.vcx, |ws, _, cx| {
            ws.live.connection_generation += 1;
            let c = &cx.global::<Pcg>().0;
            (
                ws.live.connection_generation,
                c.agent_slot(),
                c.profile().to_owned(),
            )
        })
        .expect("bump gen");
    advance_ms(&mut h, 500);
    assert!(session_clear_events(&mut h, "s2", "gen-k").is_empty());
    assert_eq!(session_clear_events(&mut h, "s1", "gen-k").len(), 1);

    push_and_drain(&mut h, vec![sticky("s1", "slot-k")]);
    h.win
        .update(&mut h.vcx, |_, _, cx| {
            let base = NoticeOwner {
                key: "slot-k".into(),
                session_id: "s1".into(),
                slot,
                profile: profile.clone(),
                connection_generation: gen_id,
            };
            let wrong_slot = NoticeOwner {
                slot: slot + 1,
                ..base.clone()
            };
            let wrong_profile = NoticeOwner {
                profile: "beta".into(),
                ..base.clone()
            };
            dismiss_owners(&[wrong_slot, wrong_profile], Some(gen_id), true, cx);
            dismiss_owners(std::slice::from_ref(&base), Some(gen_id), false, cx);
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            dismiss_owners(std::slice::from_ref(&base), Some(gen_id), true, cx);
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        })
        .expect("probe dismiss guards");
    assert!(session_clear_events(&mut h, "s2", "slot-k").is_empty());
    assert_eq!(session_clear_events(&mut h, "s1", "slot-k").len(), 1);

    shutdown(&mut h);
}
