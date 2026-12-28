//! Unit and GPUI tests for the dedicated Bot Screen viewer route, direct path
//! loading, and strictly allowlisted, profile-pinned `display.*` RPC dispatch.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::{
    BrowserHost, RecordingWebView, WebViewBackend, WebViewConfig, WebViewInitOptions,
};

use super::super::super::super::screen_spec::BotScreenTarget;
use super::super::{
    build_screen_route, is_allowed_screen_route, open_target_with, process_own_bridge,
};
use super::{
    BOT_SCREEN_RPC_METHOD, DISPLAY_REFRESH_KIND, canonical_display_method, load_if_needed,
    scope_display_params, try_dispatch, try_dispatch_unguarded,
};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::runtime::{Inbox, RuntimeHandle};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
#[path = "bot_screen_viewer_window_tests.rs"]
mod window;

struct TempWebapp(PathBuf);

impl TempWebapp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wings-bsv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>").unwrap();
        std::fs::write(
            dir.join("assets/rfb-D8RYcRc2.js"),
            b"export default class{}",
        )
        .unwrap();
        Self(dir)
    }
}

impl Drop for TempWebapp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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

fn online_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (handle, mut wire_rx, events_tx) = make_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.connect_connection(
            Connection {
                url: "http://127.0.0.1:18644".into(),
                token: "synthetic-local-token".into(),
                ..Default::default()
            },
            w,
            cx,
        );
        while wire_rx.try_recv().is_ok() {}
        events_tx.send(Event::Connecting(String::new())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(w, cx);
        assert_eq!(ws.connection_mode, ConnectionMode::Connected);
    })
    .unwrap();
    while wire_rx.try_recv().is_ok() {}
    (win, vcx, wire_rx)
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    rec.calls()
        .into_iter()
        .filter_map(|c| {
            let raw = c
                .strip_prefix("evaluate_script window.__wingsRecv&&window.__wingsRecv(")?
                .strip_suffix(')')?;
            serde_json::from_str::<Value>(raw).ok()
        })
        .collect()
}

fn viewer_target(profile: &str, conn: &str, start: bool) -> BotScreenTarget {
    let wid = format!("hermes-bots:screen:{profile}");
    BotScreenTarget {
        pane_id: format!("plugin-workspace:{wid}"),
        workspace_id: wid,
        profile: profile.to_owned(),
        connection_id: conn.to_owned(),
        route: build_screen_route(profile, conn, start).unwrap(),
        title: Some(profile.to_owned()),
        start,
    }
}

fn open_rec(
    ws: &mut WingsWorkspace,
    target: BotScreenTarget,
    w: &mut gpui::Window,
    cx: &mut gpui::Context<WingsWorkspace>,
) -> RecordingWebView {
    let slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::default();
    let sc = Rc::clone(&slot);
    let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
        let r = RecordingWebView::with_options(c, o, b);
        *sc.borrow_mut() = Some(r.clone());
        Ok((Box::new(r) as Box<dyn WebViewBackend>, None))
    };
    open_target_with(ws, target, mk, w, cx).unwrap();
    slot.borrow().clone().unwrap()
}

#[test]
fn route_builder_and_validator_enforce_bot_screen_path_and_strict_query() {
    assert_eq!(
        build_screen_route("ops", "local", false).as_deref(),
        Some("/__wings/bot-screen?profile=ops&connectionId=local&start=0")
    );
    assert_eq!(
        build_screen_route("ops", "remote-1", true).as_deref(),
        Some("/__wings/bot-screen?profile=ops&connectionId=remote-1&start=1")
    );
    for (p, c) in [
        ("", "local"),
        ("../evil", "local"),
        ("ops", "bad conn"),
        ("ops", "a/b"),
        ("ops&token=x", "local"),
    ] {
        assert!(build_screen_route(p, c, false).is_none(), "{p:?} {c:?}");
    }
    for bad in [
        "/__wings/bot-screen",
        "/__wings/bot-screen?",
        "/__wings/bot-screen?profile=ops",
        "/__wings/bot-screen?profile=ops&connectionId=local&start=2",
        "/__wings/bot-screen?profile=ops&connectionId=local&token=secret",
        "/profiles?profile=ops&connectionId=local&screen=start",
        "/__wings/bot-screen/../index.html?profile=ops&connectionId=local",
    ] {
        assert!(!is_allowed_screen_route(bad), "accepted: {bad:?}");
    }
    assert!(is_allowed_screen_route(
        "/__wings/bot-screen?profile=ops&connectionId=local"
    ));
}

#[test]
fn display_rpc_allowlist_and_profile_pinning_reject_tampering() {
    for ok in [
        "display.status",
        "display.start",
        "display.stop",
        "display.observe",
        "display.install",
        "display.lease.acquire",
        "display.lease.release",
        "display.thumbnail",
        "display.switchSandboxImage",
    ] {
        assert_eq!(canonical_display_method(ok), Some(ok));
    }
    for bad in [
        "config.set",
        "sessions.send",
        "display.exec",
        "display.STATUS",
        "display.status ",
        "",
    ] {
        assert!(canonical_display_method(bad).is_none(), "accepted: {bad}");
    }
    assert_eq!(
        scope_display_params("display.status", None, "ops").unwrap(),
        json!({ "profile": "ops" })
    );
    assert_eq!(
        scope_display_params(
            "display.observe",
            Some(&json!({ "profile": "ops", "viewer_id": "v-1" })),
            "ops"
        )
        .unwrap(),
        json!({ "profile": "ops", "viewer_id": "v-1" })
    );
    assert_eq!(
        scope_display_params(
            "display.status",
            Some(&json!({ "profile": "other" })),
            "ops"
        ),
        Err("profile_mismatch")
    );
    assert_eq!(
        scope_display_params("display.status", Some(&json!({ "profile": 123 })), "ops"),
        Err("profile_mismatch")
    );
    assert_eq!(
        scope_display_params(
            "display.status",
            Some(&json!({ "hermes_home": "/etc" })),
            "ops"
        ),
        Err("invalid_params")
    );
    assert_eq!(
        scope_display_params("display.lease.acquire", Some(&json!({})), "ops"),
        Err("invalid_params")
    );
    assert_eq!(
        scope_display_params("display.status", Some(&json!("bad")), "ops"),
        Err("invalid_params")
    );
}

#[gpui::test]
fn bot_screen_loads_direct_path_and_pins_rpc_to_target_profile(cx: &mut TestAppContext) {
    let webapp = TempWebapp::new("rpc");
    let (win, mut vcx, mut wire_rx) = online_workspace(cx);
    let rec = win
        .update(&mut vcx, |ws, w, cx| {
            ws.options.webapp_dir = Some(webapp.0.clone());
            let r = open_rec(ws, viewer_target("ops", "local", true), w, cx);
            ws.browser_pane.bot_screen.mark_ready();
            let loaded: Vec<String> = r
                .calls()
                .into_iter()
                .filter_map(|c| c.strip_prefix("load_url ").map(str::to_owned))
                .collect();
            assert_eq!(loaded.len(), 1);
            assert!(
                loaded[0].ends_with("/__wings/bot-screen?profile=ops&connectionId=local&start=1")
                    && !loaded[0].contains("/index.html#"),
                "unexpected load_url: {}",
                loaded[0]
            );
            // Rejected RPCs never leave the workspace.
            for (id, method, params, want_err) in [
                ("e1", "config.set", json!({ "k": "v" }), "forbidden_method"),
                ("e2", "display.status", json!({ "profile": "other" }), "profile_mismatch"),
                ("e3", "display.status", json!({ "extra": 1 }), "invalid_params"),
            ] {
                let raw = json!({
                    "type": "guest.bridge",
                    "payload": { "id": id, "method": BOT_SCREEN_RPC_METHOD, "args": [method, params] }
                })
                .to_string();
                process_own_bridge(ws, PORTAL_BRIDGE_HANDLER, &raw, w, cx);
                let reply = host_msgs(&r).pop().unwrap();
                assert_eq!(reply["payload"]["id"], json!(id));
                assert_eq!(reply["payload"]["payload"]["ok"], json!(false));
                assert_eq!(reply["payload"]["payload"]["error"], json!(want_err));
            }
            assert!(wire_rx.try_recv().is_err());

            // Valid RPC is blocked under test isolation guards via process_own_bridge / try_dispatch.
            let ok_raw = json!({
                "type": "guest.bridge",
                "payload": { "id": "iso1", "method": BOT_SCREEN_RPC_METHOD, "args": ["display.observe", {}] }
            })
            .to_string();
            process_own_bridge(ws, PORTAL_BRIDGE_HANDLER, &ok_raw, w, cx);
            let iso_reply = host_msgs(&r).pop().unwrap();
            assert_eq!(iso_reply["payload"]["id"], json!("iso1"));
            assert_eq!(
                iso_reply["payload"]["payload"],
                json!({ "ok": false, "error": "offline" })
            );
            assert!(wire_rx.try_recv().is_err());

            // Valid RPC is forwarded with profile pinned to `ops` via unguarded test entry.
            let handle = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
            let ok_msg = PortalBridgeFromWeb::BridgeCall {
                id: "ok1".into(),
                method: BOT_SCREEN_RPC_METHOD.into(),
                args: vec![json!("display.observe"), json!({})],
            };
            assert!(try_dispatch_unguarded(
                ws,
                &ok_msg,
                handle.surface(),
                handle.generation(),
                w,
                cx,
            ));
            r
        })
        .unwrap();

    let (rpc_id, method, params) = match wire_rx.try_recv().expect("forwarded rpc") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected Command::Rpc"),
    };
    assert_eq!(method, "display.observe");
    assert_eq!(params, json!({ "profile": "ops" }));

    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc_id,
                result: Ok(json!({ "running": true, "ticket": "t-1", "viewer_id": "v-1" })),
            });
        });
    });
    vcx.run_until_parked();
    let reply = host_msgs(&rec)
        .into_iter()
        .find(|m| m["payload"]["id"] == "ok1")
        .expect("rpc reply");
    assert_eq!(
        reply["payload"]["payload"],
        json!({ "ok": true, "result": { "running": true, "ticket": "t-1", "viewer_id": "v-1" } })
    );

    // Switching profile on the viewer forces a fresh direct load_url.
    win.update(&mut vcx, |ws, w, cx| {
        let _ = open_target_with(
            ws,
            viewer_target("research", "local", false),
            |_, _, _| panic!("should reuse mounted host"),
            w,
            cx,
        )
        .unwrap();
        let loaded: Vec<String> = rec
            .calls()
            .into_iter()
            .filter_map(|c| c.strip_prefix("load_url ").map(str::to_owned))
            .collect();
        assert_eq!(loaded.len(), 2);
        assert!(
            loaded[1].ends_with("/__wings/bot-screen?profile=research&connectionId=local&start=0")
        );
        // Switch to `default` and verify pushed `display.status` emits a refresh notification.
        let _ = open_target_with(
            ws,
            viewer_target("default", "local", false),
            |_, _, _| panic!("should reuse mounted host"),
            w,
            cx,
        )
        .unwrap();
        ws.browser_pane.bot_screen.mark_ready();
    })
    .unwrap();

    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": "display.status",
                    "payload": { "status": "running" }
                }),
            });
        });
    });
    vcx.run_until_parked();
    let refreshed = host_msgs(&rec).into_iter().any(|m| {
        m["type"] == "host.deepLink"
            && m["payload"]["kind"] == DISPLAY_REFRESH_KIND
            && m["payload"]["profile"] == "default"
    });
    assert!(refreshed, "expected botScreen.refresh notification");
}

#[gpui::test]
fn try_dispatch_blocks_under_isolation_guards_even_when_online(cx: &mut TestAppContext) {
    let webapp = TempWebapp::new("iso-gate");
    let (win, mut vcx, mut wire_rx) = online_workspace(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.options.webapp_dir = Some(webapp.0.clone());
        let rec = open_rec(ws, viewer_target("ops", "local", false), w, cx);
        ws.browser_pane.bot_screen.mark_ready();
        let handle = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
        let msg = PortalBridgeFromWeb::BridgeCall {
            id: "g1".into(),
            method: BOT_SCREEN_RPC_METHOD.into(),
            args: vec![json!("display.status"), json!({})],
        };
        assert!(try_dispatch(
            ws,
            &msg,
            handle.surface(),
            handle.generation(),
            w,
            cx,
        ));
        let reply = host_msgs(&rec).pop().unwrap();
        assert_eq!(reply["payload"]["id"], json!("g1"));
        assert_eq!(
            reply["payload"]["payload"],
            json!({ "ok": false, "error": "offline" })
        );
        assert!(wire_rx.try_recv().is_err());
    })
    .unwrap();
}

#[gpui::test]
fn viewer_gen_and_route_fence_block_stale_observe_replies(cx: &mut TestAppContext) {
    let webapp = TempWebapp::new("fence");
    let (win, mut vcx, mut wire_rx) = online_workspace(cx);
    let rec = win
        .update(&mut vcx, |ws, w, cx| {
            ws.options.webapp_dir = Some(webapp.0.clone());
            assert_eq!(ws.browser_pane.bot_screen.viewer_gen, 0);
            let r = open_rec(ws, viewer_target("ops", "local", false), w, cx);
            ws.browser_pane.bot_screen.mark_ready();
            let g_mount = ws.browser_pane.bot_screen.viewer_gen;
            assert!(g_mount >= 2, "mount_target + load_url should bump gen");

            let handle = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
            let req = |id: &str| PortalBridgeFromWeb::BridgeCall {
                id: id.into(),
                method: BOT_SCREEN_RPC_METHOD.into(),
                args: vec![json!("display.observe"), json!({})],
            };
            assert!(try_dispatch_unguarded(
                ws,
                &req("obs-plugin"),
                handle.surface(),
                handle.generation(),
                w,
                cx,
            ));
            assert!(try_dispatch_unguarded(
                ws,
                &req("obs-aba"),
                handle.surface(),
                handle.generation(),
                w,
                cx,
            ));

            // Switch to a same-scope /plugins/... route before obs-plugin completes.
            let mut plugin_target = viewer_target("ops", "local", false);
            plugin_target.route = "/plugins/demo".into();
            let _ = open_target_with(
                ws,
                plugin_target,
                |_, _, _| panic!("should reuse mounted host"),
                w,
                cx,
            )
            .unwrap();
            ws.browser_pane.bot_screen.mark_ready();
            let g_plugin = ws.browser_pane.bot_screen.viewer_gen;
            assert!(g_plugin > g_mount);
            r
        })
        .unwrap();

    let next_rpc_id = |rx: &mut UnboundedReceiver<Command>| match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected Command::Rpc"),
    };
    let id_plugin = next_rpc_id(&mut wire_rx);
    let id_aba = next_rpc_id(&mut wire_rx);

    let deliver = |vcx: &mut VisualTestContext, id: u64| {
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({ "ticket": "t-stale", "viewer_id": "v-stale" })),
                });
            });
        });
        vcx.run_until_parked();
    };
    deliver(&mut vcx, id_plugin);
    assert!(
        !host_msgs(&rec)
            .iter()
            .any(|m| m["payload"]["id"] == "obs-plugin"),
        "stale display.observe leaked into same-scope /plugins/... load"
    );

    // Return to the exact same viewer route (ABA): obs-aba must still be dropped.
    win.update(&mut vcx, |ws, w, cx| {
        let g_before = ws.browser_pane.bot_screen.viewer_gen;
        let _ = open_target_with(
            ws,
            viewer_target("ops", "local", false),
            |_, _, _| panic!("should reuse mounted host"),
            w,
            cx,
        )
        .unwrap();
        ws.browser_pane.bot_screen.mark_ready();
        let g_back = ws.browser_pane.bot_screen.viewer_gen;
        assert!(g_back > g_before);

        // Route-only check blocks delivery even if viewer_gen were unchanged.
        let handle = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
        let msg = PortalBridgeFromWeb::BridgeCall {
            id: "obs-route".into(),
            method: BOT_SCREEN_RPC_METHOD.into(),
            args: vec![json!("display.observe"), json!({})],
        };
        assert!(try_dispatch_unguarded(
            ws,
            &msg,
            handle.surface(),
            handle.generation(),
            w,
            cx,
        ));
        ws.browser_pane.bot_screen.target.as_mut().unwrap().route = "/plugins/mutated".into();
    })
    .unwrap();
    let id_route = next_rpc_id(&mut wire_rx);
    deliver(&mut vcx, id_aba);
    deliver(&mut vcx, id_route);
    for stale in ["obs-aba", "obs-route"] {
        assert!(
            !host_msgs(&rec).iter().any(|m| m["payload"]["id"] == stale),
            "stale reply {stale} must not deliver"
        );
    }

    // load_if_needed and close() both bump viewer_gen monotonically (never reset to 0).
    win.update(&mut vcx, |ws, _, _| {
        let bs = &mut ws.browser_pane.bot_screen;
        let t = viewer_target("ops", "local", false);
        let cfg = wings_webview::embed::PortalEmbedConfig::new(webapp.0.clone());
        let g1 = bs.viewer_gen;
        let _ = load_if_needed(bs, &cfg, "http://127.0.0.1:9", &t, (true, false, None));
        let g2 = bs.viewer_gen;
        assert_eq!(g2, g1 + 1);
        bs.close();
        assert_eq!(bs.viewer_gen, g2 + 1);
    })
    .unwrap();
}

#[gpui::test]
fn bot_screen_tracks_viewer_id_and_projects_human_vs_other_tone(cx: &mut TestAppContext) {
    use crate::live_project::display::{
        METHOD_DISPLAY_STATUS, METHOD_DISPLAY_THUMBNAIL, maybe_fetch_display_status_unguarded,
        maybe_fetch_display_thumbnail_unguarded, parse_and_decode_thumbnail,
    };
    use std::time::Instant;
    use wings_overview::screen_thumb::ScreenThumbnail;
    use wings_protocol::{chat_items::ScreenTone as St, core::Phase};

    let (long, ok256) = ("v".repeat(257), "v".repeat(256));
    let ms = "display.observe|display.lease.acquire|display.lease.release";
    for m in ms.split('|') {
        for bad in [
            json!(""),
            json!("   "),
            json!("v\n1"),
            json!(long),
            json!(42),
        ] {
            let p = json!({ "viewer_id": bad });
            assert_eq!(
                scope_display_params(m, Some(&p), "default"),
                Err("invalid_params")
            );
        }
        let p = json!({ "viewer_id": ok256 });
        let want = json!({ "profile": "default", "viewer_id": ok256 });
        assert_eq!(scope_display_params(m, Some(&p), "default").unwrap(), want);
    }

    let webapp = TempWebapp::new("viewer-id");
    let (win, mut vcx, mut rx) = online_workspace(cx);
    type WsCx<'a> = gpui::Context<'a, WingsWorkspace>;
    fn send(
        ws: &mut WingsWorkspace,
        id: &str,
        m: &str,
        p: Value,
        w: &mut gpui::Window,
        cx: &mut WsCx<'_>,
    ) {
        let h = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
        let msg = PortalBridgeFromWeb::BridgeCall {
            id: id.into(),
            method: BOT_SCREEN_RPC_METHOD.into(),
            args: vec![json!(m), p],
        };
        let (s, g) = (h.surface(), h.generation());
        assert!(try_dispatch_unguarded(ws, &msg, s, g, w, cx));
    }
    fn vid<'a>(ws: &'a WingsWorkspace, p: &str) -> Option<&'a str> {
        ws.browser_pane.bot_screen.active_viewer_id_for(p)
    }
    fn next_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> u64 {
        loop {
            match rx.try_recv().unwrap() {
                Command::Rpc { id, method, .. } if method == want => return id,
                _ => {}
            }
        }
    }
    fn deliver(vcx: &mut VisualTestContext, id: u64, result: Value) {
        let ev = Event::Result {
            id,
            result: Ok(result),
        };
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(ev)));
        vcx.run_until_parked();
    }
    fn reuse(ws: &mut WingsWorkspace, t: BotScreenTarget, w: &mut gpui::Window, cx: &mut WsCx<'_>) {
        let _ = open_target_with(ws, t, |_, _, _| panic!("reuse"), w, cx).unwrap();
        ws.browser_pane.bot_screen.mark_ready();
    }

    let (obs, acq, rel) = (
        "display.observe",
        "display.lease.acquire",
        "display.lease.release",
    );
    let vp = |v: &str| json!({"viewer_id": v});
    win.update(&mut vcx, |ws, w, cx| {
        ws.options.webapp_dir = Some(webapp.0.clone());
        let _ = open_rec(ws, viewer_target("default", "local", false), w, cx);
        ws.browser_pane.bot_screen.mark_ready();
        send(ws, "b1", obs, vp(""), w, cx);
        send(ws, "b2", obs, vp(&long), w, cx);
        assert_eq!(vid(ws, "default"), None);
        send(ws, "o1", obs, json!({}), w, cx);
    })
    .unwrap();
    let o1 = next_rpc(&mut rx, obs);
    deliver(
        &mut vcx,
        o1,
        json!({"running": true, "ticket": "t1", "viewer_id": "v-mint"}),
    );
    win.read_with(&vcx, |ws, _| {
        assert!(vid(ws, "default") == Some("v-mint") && vid(ws, "other").is_none());
    })
    .unwrap();

    win.update(&mut vcx, |ws, w, cx| {
        send(ws, "o2", obs, json!({}), w, cx);
        for (id, m, p, want) in [
            ("o3", obs, vp("v-self"), "v-self"),
            ("a1", acq, vp("v-acq"), "v-acq"),
            ("r1", rel, vp("v-rel"), "v-rel"),
            ("r2", rel, json!({"force": true}), "v-rel"),
        ] {
            send(ws, id, m, p, w, cx);
            assert_eq!(vid(ws, "default"), Some(want));
        }
    })
    .unwrap();
    let o2 = next_rpc(&mut rx, obs);
    deliver(&mut vcx, o2, json!({"running": true, "viewer_id": ""}));
    let o3 = next_rpc(&mut rx, obs);
    deliver(
        &mut vcx,
        o3,
        json!({"running": true, "viewer_id": "v-stale"}),
    );
    while rx.try_recv().is_ok() {}
    win.read_with(&vcx, |ws, _| assert_eq!(vid(ws, "default"), Some("v-rel")))
        .unwrap();

    let now = Instant::now();
    let check = |vcx: &mut _, rx: &mut _, lvid: &str, cid: &str, want: St| {
        win.update(vcx, |ws, w, cx| {
            if ws.workspace.connection_id != cid {
                ws.workspace.connection_id = cid.to_owned();
                ws.live.project_cache.reconnect.clear();
            }
            ws.live.display_status.clear();
            assert!(maybe_fetch_display_status_unguarded(
                ws, "default", now, w, cx
            ));
        })
        .unwrap();
        let id = next_rpc(rx, METHOD_DISPLAY_STATUS);
        let body = json!({
            "supported": true, "installed": true, "running": true,
            "lease": {"holder": "human", "viewer_id": lvid}
        });
        deliver(vcx, id, body);
        win.read_with(vcx, |ws, _| {
            assert_eq!(ws.workspace.overview.agent.screen_tone, Some(want))
        })
        .unwrap();
    };
    check(&mut vcx, &mut rx, "v-rel", "local", St::Human);
    check(&mut vcx, &mut rx, "v-other", "local", St::Other);
    check(&mut vcx, &mut rx, "v-rel", "remote-1", St::Other);

    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.connection_id = "local".into();
        reuse(ws, viewer_target("default", "local", true), w, cx);
        assert_eq!(vid(ws, "default"), Some("v-rel"));
        reuse(ws, viewer_target("research", "local", false), w, cx);
        assert_eq!((vid(ws, "default"), vid(ws, "research")), (None, None));
        send(ws, "rc", obs, vp("v-r"), w, cx);
        assert_eq!(vid(ws, "research"), Some("v-r"));
        reuse(ws, viewer_target("research", "remote-1", false), w, cx);
        assert_eq!(vid(ws, "research"), None);
        send(ws, "rr", obs, vp("v-r2"), w, cx);
        let mut plug = viewer_target("research", "remote-1", false);
        plug.route = "/plugins/demo".into();
        reuse(ws, plug, w, cx);
        assert_eq!(vid(ws, "research"), None);
        reuse(ws, viewer_target("default", "local", false), w, cx);
        send(ws, "rd", obs, vp("v-disc"), w, cx);
        assert_eq!(vid(ws, "default"), Some("v-disc"));
    })
    .unwrap();
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost));
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| assert_eq!(vid(ws, "default"), None))
        .unwrap();
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online));
    win.update(&mut vcx, |ws, w, cx| {
        send(ws, "cl", obs, vp("v-cl"), w, cx);
        assert_eq!(vid(ws, "default"), Some("v-cl"));
        ws.browser_pane.bot_screen.close();
        assert_eq!(vid(ws, "default"), None);
    })
    .unwrap();
    check(&mut vcx, &mut rx, "v-cl", "local", St::Other);

    while rx.try_recv().is_ok() {}
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg==";
    let img = parse_and_decode_thumbnail(png).unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
        let ds = &mut ws.live.display_status;
        assert!(ds.has_thumbnail_in_flight("default"));
        ds.insert_thumbnail_for_test("default", ScreenThumbnail::new(img));
        ds.clear();
        assert!(ds.thumbnail_len() == 0 && !ds.has_thumbnail_in_flight("default"));
    })
    .unwrap();
    let stale_t = next_rpc(&mut rx, METHOD_DISPLAY_THUMBNAIL);
    deliver(&mut vcx, stale_t, json!({"data_url": png}));
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.live.display_status.thumbnail_len(), 0)
    })
    .unwrap();
}

#[gpui::test]
fn install_output_reaches_only_its_own_agents_page(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = online_workspace(cx);
    win.update(&mut cx, |ws, w, cx| {
        let rec = open_rec(ws, viewer_target("ops", "local", false), w, cx);
        ws.browser_pane.bot_screen.mark_ready();
        super::push_install(ws, Some("other"), &json!({"line": "x"}));
        super::push_install(ws, Some("ops"), &json!({"code": 1}));
        let sent = json!(host_msgs(&rec)).to_string();
        assert!(sent.contains(r#""done":true"#), "{sent}");
        assert!(!sent.contains(r#""line""#), "{sent}");
    })
    .unwrap();
}
