use crate::globals::{ProtocolClientGlobal as Pcg, RuntimeGlobal, register_globals};
use crate::live_project::subagent_sidebar_sync::parse_sessions_snapshot as parse;
use crate::upstream::connection_store::{PendingConnectionApply as Pca, SavedConnection};
use crate::{RuntimeOptions, install_test_guards, live_client::direct_conn};
use crate::{runtime::RuntimeHandle, runtime::Wake, secondary::SecondaryRouteRequest};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::{api::Command, api::Event, core::Client, core::Phase};
use wings_webview::{
    BridgeContext, BrowserHost, RecordingWebView, SecondarySurface as SS, WebViewConfig,
};
use {super::*, wings_protocol::http_proxy::HttpProxyClient, wings_shell::model::NavDestination};
use {
    serde_json::Value, serde_json::json, std::sync::mpsc::Sender, wings_ui::Theme,
    wings_ui::ThemeMode,
};
type Ws = WingsWorkspace;
use gpui::TestAppContext;
type Win = gpui::WindowHandle<Ws>;
type CmdRx = UnboundedReceiver<Command>;
fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    let parse = |c: String| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok();
    rec.calls().into_iter().filter_map(parse).collect()
}
fn mount_recording(ws: &mut Ws, cx: &mut App) -> RecordingWebView {
    mount_surface(ws, SS::Settings, cx)
}
fn mount_surface(ws: &mut Ws, surf: SS, cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    let f = move |g: &mut WebViewHostGlobal, _: &mut App| {
        g.test_host_mut()
            .ensure_surface_with(surf, || Ok((Box::new(cl), None)))
    };
    ws.secondary.slot_handle = Some(cx.update_global(f).unwrap());
    rec
}
type Vcx = gpui::VisualTestContext;
fn pca(mode: &str) -> Pca {
    let mut p = Pca::default();
    p.mode.push_str(mode);
    p
}
fn tmp_dir(tag: &str, create: bool) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wings-{tag}-{}", std::process::id()));
    let _ = (
        std::fs::remove_dir_all(&d),
        create.then(|| std::fs::create_dir_all(&d).unwrap()),
    );
    d
}
fn no_pend(ws: &Ws) -> bool {
    let u = ws.secondary.upstream();
    u.take_pending_connection_apply().is_none()
}
fn last_conn(rx: &mut CmdRx) -> Option<Connection> {
    let pick = |c| match c {
        Command::Connect(cn) => Some(cn),
        _ => None,
    };
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(pick)
        .last()
}
fn live_window(cx: &mut TestAppContext) -> (Win, CmdRx) {
    install_test_guards();
    let ((tx, rx), o) = (unbounded_channel(), RuntimeOptions::default());
    cx.update(|cx| {
        register_globals(cx, o.clone(), None);
        cx.set_global(Pcg(Client::new(tx)));
    });
    let w = cx.add_window(|w, cx| Ws::new_for_options(o, w, cx));
    (w, rx)
}
fn fixture_window(cx: &mut TestAppContext) -> Win {
    install_test_guards();
    let (mut o, _) = (RuntimeOptions::default(), ());
    o.fixture_mode = true;
    cx.update(|cx| register_globals(cx, o.clone(), None));
    cx.add_window(|w, cx| Ws::new_for_options(o, w, cx))
}
#[gpui::test]
fn host_ops_clipboard_dialog_notify_and_theme_sync(cx: &mut TestAppContext) {
    let win = fixture_window(cx);
    win.update(cx, |ws, window, cx| {
        let rec = mount_recording(ws, cx);
    let send = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut Context<WingsWorkspace>, v: Value| {
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &v.to_string(), w, cx);
    };
        for msg in [json!({"type":"guest.ready","payload":{"bootMs":1,"route":"/settings"}}), json!({"type":"guest.clipboard","payload":{"id":"c1","op":"writeText","text":"hello"}}), json!({"type":"guest.clipboard","payload":{"id":"c2","op":"readText"}}), json!({"type":"guest.clipboard","payload":{"id":"c3","op":"saveImage"}}), json!({"type":"guest.dialog","payload":{"id":"d1","op":"selectPaths","options":{}}}), json!({"type":"guest.notify","payload":{"id":"n1","title":"Exported","body":"Saved"}})] { send(ws, window, cx, msg); }
        let (m, ok) = (host_msgs(&rec), json!({ "ok": true }));
        let want = [ok.clone(), json!({ "ok": true, "text": "hello" }), json!({ "ok": false, "error": themes::CLIPBOARD_DENIED_ERR }), json!({ "ok": false, "canceled": true }), json!({ "ok": false })];
        want.iter().enumerate().for_each(|(i, w)| assert_eq!(&m[i]["payload"]["payload"], w));
        assert!(ws.shell.toasts.iter().any(|t| t.title == "Exported" && t.message.as_deref() == Some("Saved")));
        let theme_count = |n| host_msgs(&rec)[n..].iter().filter(|x| x["type"] == "host.themeChanged").count();
        let pref = json!({ "type": "guest.bridge", "payload": { "id": "p1", "method": "uiPreferences.write", "args": [{ "values": { "hermes-desktop-mode-v1": "light", "hermes-desktop-theme-v2": "mono" } }] } });
        let n = host_msgs(&rec).len(); send(ws, window, cx, pref.clone()); assert_eq!((ws.theme.mode, ws.skin.as_str(), theme_count(n)), (ThemeMode::Light, "mono", 1));
        let n = host_msgs(&rec).len(); send(ws, window, cx, pref); assert_eq!(theme_count(n), 0);
        let rep = json!({"type":"guest.themeReported","payload":{"mode":"dark","renderedMode":"dark","chromeBg":"#000"}});
        let n = host_msgs(&rec).len(); send(ws, window, cx, rep); assert!(ws.theme.mode == ThemeMode::Light && host_msgs(&rec).len() == n, "a painted preview is not a choice");
    })
    .unwrap();
}
#[gpui::test]
fn apply_pending_bridge_reconnect_consumes_and_updates_inputs(cx: &mut TestAppContext) {
    let (win, mut wire_rx) = live_window(cx);
    win.update(cx, |ws, window, cx| {
        let rec = mount_recording(ws, cx);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let ti = &ws.token_input;
        ti.update(cx, |i, cx| i.set_text("stale-token", cx));
        // No pending update: no-op.
        let before = host_msgs(&rec).len();
        ws.apply_pending_bridge_reconnect(window, cx);
        assert_eq!(host_msgs(&rec).len(), before);
        assert_eq!(ws.token_input.read(cx).text(), "stale-token");
        // Remote apply with saved primary connection entry.
        let up = ws.secondary.upstream();
        let url_s = "https://remote.example:8443";
        let s = str::to_owned;
        let mut rem = SavedConnection::default();
        (rem.id, rem.label, rem.kind, rem.url) = (s("rem-1"), s("Remote"), s("remote"), s(url_s));
        (rem.auth_mode, rem.oauth_connected) = (s("oauth"), true);
        (rem.profile, rem.is_primary) = (s("ops"), true);
        up.with_store(|s| s.save_all(vec![rem])).unwrap();
        let (mut app, url) = (Pca::default(), url_s);
        (app.url, app.token, app.mode) = (s(url), s("oauth-access-token"), s("remote"));
        (app.profile, app.oauth) = (s("ops"), true);
        up.queue_connection_apply(app);
        ws.apply_pending_bridge_reconnect(window, cx);
        assert!(no_pend(ws) && ws.gateway_input.read(cx).text() == url);
        let c = last_conn(&mut wire_rx).expect("expected Command::Connect for remote apply");
        assert!(ws.token_input.read(cx).text().is_empty() && c.url == url);
        assert!(c.token == "oauth-access-token" && c.oauth && c.profile == "ops");
        let last = host_msgs(&rec).pop().expect("expected host notification");
        let lp = &last["payload"];
        assert!(last["type"] == "host.connectionsChanged" && lp["connectionId"] == "rem-1");
        let before = host_msgs(&rec).len();
        let u = ws.secondary.upstream();
        u.queue_connection_apply(pca("remote"));
        ws.apply_pending_bridge_reconnect(window, cx);
        assert!(lp["reason"] == "updated" && no_pend(ws));
        assert!(ws.gateway_input.read(cx).text() == url && host_msgs(&rec).len() == before);
        let up = ws.secondary.upstream();
        up.with_store(|s| s.save_all(Vec::new())).unwrap();
        up.queue_connection_apply(pca("local"));
        ws.token_input
            .update(cx, |i, cx| i.set_text("temp-tok", cx));
        assert!(wire_rx.try_recv().is_err());
        ws.apply_pending_bridge_reconnect(window, cx);
        assert!(no_pend(ws) && ws.gateway_input.read(cx).text() == DEFAULT_GATEWAY_URL);
        let lc = last_conn(&mut wire_rx).unwrap();
        let last = host_msgs(&rec).pop().expect("expected local notification");
        assert!(ws.token_input.read(cx).text().is_empty() && lc.url == DEFAULT_GATEWAY_URL);
        let cid = &last["payload"]["connectionId"];
        assert!(last["type"] == "host.connectionsChanged" && cid == "local");
    })
    .unwrap();
}
#[gpui::test]
fn open_route_enables_handles_host_ops_on_webview_host(cx: &mut TestAppContext) {
    let win = fixture_window(cx);
    win.update(cx, |ws, window, cx| {
        let rec = mount_recording(ws, cx);
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::default(),
            profile: "default",
            session_id: None,
            webapp_dir: None,
            gateway_display_url: None,
        };
        assert_eq!(ws.secondary.open_route(req, window, cx), Ok(true));
        let before = rec.calls().len();
        let cb = r#"{"type":"guest.clipboard","payload":{"id":"c1","op":"readText"}}"#;
        let up = ws.secondary.upstream_arc();
        let action = cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut().begin_bridge_dispatch_with_context(
                cb,
                &BridgeContext::default(),
                up.as_ref(),
            )
        });
        use {BridgeDispatchAction::Immediate as Imm, PortalBridgeFromWeb::Clipboard as Cb};
        assert!(matches!(action, Some(Imm(Cb { .. }))));
        assert_eq!(rec.calls().len(), before);
    })
    .unwrap();
}
fn test_runtime_handle() -> (CmdRx, Sender<Event>, Wake, RuntimeHandle) {
    let ((w_tx, w_rx), (e_tx, e_rx)) = (unbounded_channel(), std::sync::mpsc::channel());
    let ((d_tx, _d_rx), (_de_tx, de_rx)) = (unbounded_channel(), std::sync::mpsc::channel());
    let (_, _, broker) = wings_platform::services::Signal::default().wrap((d_tx, de_rx), || {});
    let (inbox, ready) = crate::runtime::Inbox::from_channel(e_rx);
    let wake = inbox.wake.clone();
    let rt = crate::runtime::RuntimeHandle::from_parts(w_tx, inbox, ready, broker);
    (w_rx, e_tx, wake, rt)
}
fn serve_one(ln: &std::net::TcpListener, st: &str, body: &str) -> String {
    use std::io::{Read, Write};
    let (mut s, _) = ln.accept().expect("accept");
    let (mut raw, mut buf, mut need) = (Vec::new(), [0u8; 2048], None);
    while let Ok(n) = s.read(&mut buf)
        && n > 0
    {
        raw.extend_from_slice(&buf[..n]);
        if need.is_none()
            && let Some(h) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let hdr = String::from_utf8_lossy(&raw[..h]).to_ascii_lowercase();
            let cl = hdr
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            need = Some(h + 4 + cl);
        }
        if need.is_some_and(|w| raw.len() >= w) {
            break;
        }
    }
    let n = body.len();
    let r = format!("HTTP/1.1 {st}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}");
    let _ = s.write_all(r.as_bytes());
    String::from_utf8_lossy(&raw).into_owned()
}
fn proxy_client_with(url: String, token: &str, oauth: bool) -> HttpProxyClient {
    let mut c = Connection::default();
    (c.url, c.token, c.oauth) = (url, token.into(), oauth);
    HttpProxyClient::new(c).expect("build proxy")
}
#[gpui::test]
fn live_client_refresh_models_and_toggle_status_bar_dispatch(cx: &mut gpui::TestAppContext) {
    use {wings_composer::model::ComposerAction, wings_shell::model::ShellAction};
    install_test_guards();
    let (mut w_rx, _e_tx, _wake, h) = test_runtime_handle();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        ws.handle_composer_action(ComposerAction::RefreshModels, cx);
        assert!(w_rx.try_recv().is_err());
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Online);
        ws.connection_mode = ConnectionMode::Connected;
        ws.handle_composer_action(ComposerAction::RefreshModels, cx);
        let is_ref = |c| matches!(c, Command::Rpc { method, params, .. } if method == "model.options" && params["refresh"] == json!(true));
        assert!(std::iter::from_fn(|| w_rx.try_recv().ok()).any(is_ref));
        (ws.live.last_status_bar_open, ws.live.server_version) = (None, Some("1.0.4".into()));
        let open = ws.shell.status_bar_open;
        ws.handle_shell_action(ShellAction::ToggleStatusBar, w, cx);
        let bv = ws.shell.status_bar.backend_version.as_deref();
        assert!(ws.shell.status_bar_open == !open && ws.live.last_status_bar_open == Some(!open));
        assert_eq!(bv, Some("1.0.4"));
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}
#[test]
fn live_rest_missing_snapshot_allows_delete_and_fails_rename_and_pin() {
    use crate::live_rest as lr;
    install_test_guards();
    let (gone, bad) = ("Session no longer exists", "invalid mutation snapshot JSON");
    let check = |st, body: &'static str, del_ok, msg: &str| {
        let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = proxy_client_with(format!("http://{}", ln.local_addr().unwrap()), "", false);
        let h = std::thread::spawn(move || (0..3).for_each(|_| drop(serve_one(&ln, st, body))));
        let err = Err(lr::SessionMutationError::Failed(msg.into()));
        let want_del = if del_ok { Ok(()) } else { err.clone() };
        assert_eq!(lr::delete_session(&c, "s", "p", false), want_del);
        assert_eq!(lr::rename_session(&c, "p", "s", "T"), err);
        assert_eq!(lr::toggle_pin_session(&c, "p", "s", true), Err(msg.into()));
        h.join().unwrap();
    };
    for (st, b, ok, m) in [
        ("200 OK", r#"{"exists":false}"#, true, gone),
        ("404 Not Found", "", true, gone),
        ("200 OK", "null", false, bad),
        ("200 OK", "[]", false, bad),
        ("200 OK", "{}", false, bad),
    ] {
        check(st, b, ok, m);
    }
    let b1 = r#"{"exists":true,"runtime_revision":-1}"#;
    let b2 = r#"{"runtime_revision":1,"runtime_generation":"x"}"#;
    check("200 OK", b1, false, bad);
    check("200 OK", b2, false, bad);
}
#[test]
fn live_rest_contract_scopes_default_profile_caps_limit_and_patches_archive() {
    use crate::live_rest::{self as lr, patch_session_field as patch};
    install_test_guards();
    let bad = proxy_client_with("http://127.0.0.1:1".into(), "", false);
    assert!(lr::toggle_routine(&bad, "default", "..", true).is_err());
    let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let c = proxy_client_with(format!("http://{}", ln.local_addr().unwrap()), "", false);
    let h = std::thread::spawn(move || {
        let ok = |b| serve_one(&ln, "200 OK", b);
        let y = r#"{"ok":true}"#;
        let s0 = r#"{"exists":true,"runtime_revision":0,"runtime_generation":null}"#;
        let pins = r#"{"sessions":[{"id":"s1","pinned":true}]}"#;
        let s2 = r#"{"exists":true,"runtime_revision":2}"#;
        [ok("[]"), ok(pins), ok(s2), ok(y), ok(s0), ok(y)]
    });
    let rt = lr::fetch_routines(&c, "default").unwrap();
    let ps = parse(&lr::fetch_sessions_snapshot(&c, "default").unwrap()).0;
    assert!(rt.is_empty() && ps.contains("s1"));
    assert!(patch(&c, "default", "s1", "archive", ("archived", json!(true))).is_ok());
    assert!(patch(&c, "default", "s1", "archive", ("archived", json!(false))).is_ok());
    let r = h.join().unwrap();
    assert!(r[0].starts_with("GET /api/cron/jobs?profile=default "));
    assert!(r[1].starts_with("GET /api/sessions?limit=100&profile=default "));
    assert!(r[2].starts_with("GET /api/sessions/s1/mutation-snapshot?profile=default "));
    assert!(r[3].starts_with("PATCH /api/sessions/s1 ") && r[3].contains("\"archived\":true"));
    assert!(r[3].contains("\"expected_revision\":2") && r[5].contains("\"archived\":false"));
    assert!(r[5].contains("\"expected_revision\":0"));
}
#[test]
fn live_rest_auth_headers_oauth_vs_session_token_version_and_appearances() {
    use crate::live_rest::{
        ProfileAppearance, fetch_profile_appearances, fetch_routines, fetch_server_version,
        fetch_sessions_snapshot, parse_profile_appearances, parse_server_version,
    };
    install_test_guards();
    let ln = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", ln.local_addr().unwrap());
    let oauth_c = proxy_client_with(base.clone(), "oauth-tok-42", true);
    let sess_c = proxy_client_with(base, "sess-tok-99", false);
    let profiles_body = r##"{"profiles":[{"name":"ops","ui_meta":{"hermes-bots":{"color":"amber","shape":"orb:3:inv","imageKind":"shape"}}},{"name":"plain","ui_meta":{}}]}"##;
    let h = std::thread::spawn(move || {
        let s = |b| serve_one(&ln, "200 OK", b);
        let b = (r#"{"sessions":[]}"#, "[]", r#"{"version":"1.0.4"}"#);
        (s(b.0), s(b.1), s(b.2), s(profiles_body))
    });
    let (mut ok, s) = (ProfileAppearance::default(), |x: &str| Some(x.to_owned()));
    (ok.color, ok.shape, ok.image_kind) = (s("amber"), s("orb:3:inv"), s("shape"));
    let p0 = parse(&fetch_sessions_snapshot(&oauth_c, "default").unwrap()).0;
    assert!(p0.is_empty() && fetch_routines(&sess_c, "default").unwrap().is_empty());
    let sv = fetch_server_version(&oauth_c).unwrap();
    assert_eq!(sv.as_deref(), Some("1.0.4"));
    let apps = fetch_profile_appearances(&oauth_c).unwrap();
    assert!(apps.len() == 1 && apps["ops"] == ok);
    let (r_oauth, r_sess, r_status, r_prof) = h.join().unwrap();
    let (lo, ls) = (r_oauth.to_ascii_lowercase(), r_sess.to_ascii_lowercase());
    assert!(
        lo.contains("authorization: bearer oauth-tok-42")
            && !lo.contains("x-hermes-session-token:")
    );
    assert!(ls.contains("x-hermes-session-token: sess-tok-99") && !ls.contains("authorization:"));
    assert!(r_status.starts_with("GET /api/status ") && r_prof.starts_with("GET /api/profiles "));
    let pv = parse_server_version(&json!({"display_version":"v1.0.5","version":"1.0.4"}));
    let pv_none = parse_server_version(&json!({"version":"  "})).is_none();
    let j = json!({"profiles":[{"name":"hermes","has_avatar":true}]});
    let ra = parse_profile_appearances(&j);
    let ok_pv = pv.as_deref() == Some("v1.0.5") && pv_none;
    assert!(ok_pv && ra["hermes"].has_avatar);
}
#[gpui::test]
fn live_client_poll_history_wakeup_and_error_surface_dedup(cx: &mut gpui::TestAppContext) {
    use crate::live_client::{format_history_log, should_log_phase_disconnected};
    install_test_guards();
    let f = should_log_phase_disconnected;
    let (lost, on, su) = (Phase::Lost, Some(Phase::Online), Phase::Setup);
    let msg = "History access denied";
    assert_eq!(format_history_log(msg), format!("[gateway] history: {msg}"));
    assert!(!f(true, lost, on) && f(false, lost, on) && f(true, su, on) && !f(true, su, None));
    let ln = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().unwrap());
    let srv = std::thread::spawn(move || serve_one(&ln, "403 Forbidden", "{}"));
    let (mut w_rx, e_tx, wake, h) = test_runtime_handle();
    let (ready, mut opts) = (h.ready().clone(), RuntimeOptions::default());
    opts.fixture_mode = true;
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        // Hold the pump stopped while the OS `history-read` thread fires `wake.signal()`
        // so GPUI's single-thread `TestScheduler` is never woken from a background thread.
        (ws.live.pump_started, ws.connection_mode) = (true, ConnectionMode::Disconnected); ws.connect_connection(Connection { url, token: "tok-1".into(), ..Default::default() }, w, cx);
        let _ = e_tx.send(Event::Connecting("dial".into())); let ready_p = json!({"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true}}); let _ = e_tx.send(Event::Notification { method: "event".into(), params: ready_p }); let _ = e_tx.send(Event::Connected);
        ws.receive_live_events(w, cx); while w_rx.try_recv().is_ok() {} while ready.try_recv().is_ok() {} cx.update_global::<Pcg, _>(|g, _| g.0.open_session_in_place("sess-1"));
        let pick = |c| match c { Command::Rpc { id, method, .. } if method == "session.resume" => Some(id), _ => None }; let resume_id = std::iter::from_fn(|| w_rx.try_recv().ok()).find_map(pick).unwrap();
        let body = json!({"session_id":"sess-1","profile":"default","messages":[],"messages_omitted":true,"message_count":1}); cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id: resume_id, result: Ok(body) })); ws.sync_from_client(w, cx);
    })
    .unwrap();
    let req = srv.join().expect("history GET dispatched immediately");
    assert!(req.contains("/api/sessions/sess-1/messages?") && ready.recv_blocking().is_ok());
    win.update(cx, |ws, w, cx| {
        ws.live.pump_started = false;
        ws.start_live_pump(w, cx);
        wake.signal();
    })
    .unwrap();
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        let m = Some("History access denied");
        let is_h = |t: &wings_shell::model::ToastItem| {
            t.title == "History unavailable" && t.message.as_deref() == m
        };
        let cnt = |ws: &Ws| ws.shell.toasts.iter().filter(|t| is_h(t)).count();
        assert_eq!(cnt(ws), 1, "expected single history error toast");
        ws.sync_from_client(w, cx);
        assert_eq!(cnt(ws), 1, "expected history error toast deduped");
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs.iter_mut().for_each(|t| t.history.error = None));
        ws.sync_from_client(w, cx);
        assert!(ws.live.last_history_errors.is_empty());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}
#[gpui::test]
fn live_bridge_reconnect_from_settings_navigates_to_chats_only_on_online(cx: &mut TestAppContext) {
    let (win, _wire_rx) = live_window(cx);
    win.update(cx, |ws, w, cx| {
        let apply_remote = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut WsCx<'_>| {
            let mut p = Pca::default();
            (p.url, p.token, p.oauth) = ("https://remote.example:8443".into(), "tok".into(), true);
            (p.mode, p.profile) = ("remote".into(), "default".into());
            ws.secondary.upstream().queue_connection_apply(p);
            ws.apply_pending_bridge_reconnect(w, cx);
        };
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        apply_remote(ws, w, cx);
        let nav_ok = ws.shell.active_nav == NavDestination::Settings;
        assert!(nav_ok && ws.live.navigate_to_chats_on_online);
        let push = |cx: &mut Context<WingsWorkspace>, ev: Event| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.event(Event::Connecting("dial".into()));
                g.0.event(ev);
            });
        };
        let chk = |ws: &WingsWorkspace, nav| {
            assert!(ws.shell.active_nav == nav && !ws.live.navigate_to_chats_on_online);
        };
        push(cx, Event::Disconnected("Gateway TLS error".into()));
        ws.sync_from_client(w, cx);
        chk(ws, NavDestination::Settings);
        apply_remote(ws, w, cx);
        ws.navigate_to(NavDestination::Agents, Instant::now(), w, cx);
        push(cx, Event::Connected);
        ws.sync_from_client(w, cx);
        chk(ws, NavDestination::Agents);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        apply_remote(ws, w, cx);
        push(cx, Event::Connected);
        ws.sync_from_client(w, cx);
        chk(ws, NavDestination::Chats);
    })
    .unwrap();
}
#[gpui::test]
fn w25_live_glue_workspace_sync_and_gateway_route(cx: &mut gpui::TestAppContext) {
    use wings_sidebar::model::HostConnectionState as Hcs;
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.tabs[0].chat.branch = Some("feat/live".into());
    client.tabs[0].chat.server_version = Some("2.1.0".into());
    let opts = RuntimeOptions::default();
    let win = cx.add_window(|w, cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
        WingsWorkspace::new_for_options(opts, w, cx)
    });
    win.update(cx, |ws, w, cx| {
        assert_eq!(ws.workspace.sidebar.host_status, Hcs::Disconnected);
        ws.open_machine_settings_connect(w, cx);
        let route = ws.secondary.status(cx).route;
        assert!(!ws.shell.show_tab_bar && ws.shell.active_nav == NavDestination::Settings);
        assert_eq!(route.as_deref(), Some("/settings?tab=gateway"));
        for (phase, want) in [
            (Phase::Connecting, Hcs::Connecting),
            (Phase::Online, Hcs::Connected),
        ] {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = phase);
            ws.sync_from_client(w, cx);
            assert_eq!(ws.workspace.sidebar.host_status, want);
        }
        let bv = |ws: &Ws| ws.shell.status_bar.backend_version.clone();
        let br = ws.shell.status_bar.branch.as_deref();
        assert!(ws.workspace.sidebar.agent_avatars.contains_key("default"));
        assert!(br == Some("feat/live") && bv(ws).as_deref() == Some("2.1.0"));
        ws.shell.status_bar.branch = Some("keep/me".into());
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.branch = None);
        ws.sync_status_bar(cx);
        ws.live.server_version = Some("2.2.0".into());
        assert_eq!(ws.shell.status_bar.branch.as_deref(), Some("keep/me"));
        ws.sync_from_client(w, cx);
        let mut saved = SavedConnection::default();
        (saved.id, saved.kind) = ("rem-9".into(), "remote".into());
        (saved.url, saved.is_primary) = ("https://r.example".into(), true);
        let up = ws.secondary.upstream();
        up.with_store(|s| s.save_all(vec![saved])).unwrap();
        let c = direct_conn("https://r.example/".into(), String::new());
        assert_eq!(bv(ws).as_deref(), Some("2.2.0"));
        ws.connect_connection(c, w, cx);
        assert_eq!(ws.workspace.connection_id, "rem-9");
    })
    .unwrap();
}
#[gpui::test]
fn ui_preferences_write_updates_accent_skin_and_autopredict(cx: &mut TestAppContext) {
    use crate::prefs::{PREFS_FILE_NAME, load_composer_autopredict_from, load_portal_accent_from};
    use wings_ui::ThemeSkin;
    let dir = tmp_dir("lb-prefs", false);
    let path = dir.join(PREFS_FILE_NAME);
    let win = fixture_window(cx);
    win.update(cx, |ws, w, cx| {
        let rec = mount_recording(ws, cx);
        let send = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut Context<WingsWorkspace>, v: Value| {
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &v.to_string(), w, cx);
        };
        let t_count = |n| host_msgs(&rec)[n..].iter().filter(|x| x["type"] == "host.themeChanged").count();
        let bc = |v: Value| json!({"type":"guest.bridge","payload":{"id":"u","method":"uiPreferences.write","args":[{"values":v}]}});
        send(ws, w, cx, json!({"type":"guest.ready","payload":{"bootMs":1,"route":"/settings"}})); send(ws, w, cx, bc(json!({"hermes.desktop.portalAccent.v1":"violet"}))); assert_eq!((ws.theme.accent, Theme::current(cx).accent, host_msgs(&rec).last().unwrap()["payload"]["accent"].as_str()), (PortalAccent::Violet, PortalAccent::Violet, Some("violet")));
        let n = host_msgs(&rec).len(); send(ws, w, cx, bc(json!({"hermes.desktop.portalAccent.v1":" VIOLET "}))); assert_eq!(t_count(n), 0);
        send(ws, w, cx, bc(json!({"hermes.desktop.portalAccent.v1":null}))); assert_eq!((ws.theme.accent, Theme::current(cx).accent), (PortalAccent::Blue, PortalAccent::Blue));
        assert!(ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes-desktop-mode-v1":" LIGHT ","hermes-desktop-theme-v2":" NOIR ","hermes.desktop.portalAccent.v1":"cyan","hermes.desktop.composerAutopredict.v1":"false"}})], w, cx, Some(&path))); assert_eq!((ws.theme.mode, ws.theme.skin(), ws.theme.accent, ws.skin.as_str(), load_portal_accent_from(&path), load_composer_autopredict_from(&path)), (ThemeMode::Light, ThemeSkin::Noir, PortalAccent::Cyan, "noir", Some(PortalAccent::Cyan), false));
        let n = host_msgs(&rec).len(); assert!(ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes.desktop.portalAccent.v1":"chartreuse","hermes.desktop.composerAutopredict.v1":"bogus","hermes-desktop-theme-v2":"sepia"}})], w, cx, Some(&path))); assert_eq!((t_count(n), load_portal_accent_from(&path), load_composer_autopredict_from(&path), ws.skin.as_str()), (1, Some(PortalAccent::Cyan), false, "portal"));
        for (raw, slug, skin) in [(json!("Mono"), "mono", ThemeSkin::Mono), (json!(" DEFAULT "), "portal", ThemeSkin::Portal), (json!(""), "portal", ThemeSkin::Portal)] { ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes-desktop-theme-v2":raw}})], w, cx, Some(&path)); assert_eq!((ws.skin.as_str(), Theme::current(cx).skin()), (slug, skin)); }
        assert!(!ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes.desktop.composerAutopredict.v1":null}})], w, cx, Some(&path))); assert!(load_composer_autopredict_from(&path));
        assert!(ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes.desktop.portalAccent.v1":null,"hermes.desktop.composerAutopredict.v1":false}})], w, cx, Some(&path))); assert_eq!((ws.theme.accent, load_portal_accent_from(&path), load_composer_autopredict_from(&path)), (PortalAccent::Blue, None, false));
        assert!(!ws.apply_guest_ui_preferences_at(&[json!({"seed":true,"values":{"hermes.desktop.portalAccent.v1":"red","hermes.desktop.composerAutopredict.v1":"true"}})], w, cx, Some(&path))); assert_eq!((ws.theme.accent, load_portal_accent_from(&path), load_composer_autopredict_from(&path)), (PortalAccent::Blue, None, false));
        ws.options.state_preset = Some("01-empty".into()); assert!(ws.apply_guest_ui_preferences_at(&[json!({"values":{"hermes.desktop.portalAccent.v1":"green","hermes.desktop.composerAutopredict.v1":"true"}})], w, cx, Some(&path))); assert_eq!((ws.theme.accent, load_portal_accent_from(&path), load_composer_autopredict_from(&path)), (PortalAccent::Green, None, false));
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
fn send_preview(win: Win, vcx: &mut Vcx, ep: (u64, u64, ConnectionMode), k: &str, r: PreviewReply) {
    let ((tx, rx), is_pr) = (async_channel::bounded(1), matches!(r, PreviewReply::Pr(_)));
    win.update(vcx, |ws, _, cx| {
        (ws.connection_mode, ws.live.connection_generation) = (ConnectionMode::Connected, ep.0);
        let t = &mut ws.workspace.transcript;
        let (f, ld) = if is_pr {
            t.active_hover = LinkHoverState::GitHubPr(k.into(), None);
            (&mut ws.live.in_flight_pr, &mut t.pr_loading)
        } else {
            t.active_hover = LinkHoverState::LinearIssue(k.into(), None);
            (&mut ws.live.in_flight_linear, &mut t.linear_loading)
        };
        let _ = (f.insert(k.into()), ld.insert(k.into()));
        ws.spawn_preview(k.into(), async move { rx.recv().await.unwrap() }, cx);
        (ws.live.connection_generation, ws.connection_mode) = (ep.1, ep.2);
    })
    .unwrap();
    tx.send_blocking(r).unwrap();
    vcx.run_until_parked();
}
fn preview_pair(u: &str) -> (GitHubPrPreview, LinearIssuePreview) {
    serde_json::from_value(json!([
        {"owner":"o","repo":"r","number":1,"state":"open","title":"P","updatedAt":u},
        {"identifier":"ENG-1","title":"L","stateType":"started","updatedAt":u}
    ]))
    .unwrap()
}
macro_rules! w63_block {
    ($($t:tt)*) => { $($t)* };
}
#[gpui::test]
fn stale_preview_replies_are_ignored(cx: &mut TestAppContext) {
    w63_block! {
        use {ConnectionMode as CM, LinkHoverState as LHS, PreviewReply as PR, std::{cell::Cell, rc::Rc}};
        let ((win, kp, kl), notifies) = ((fixture_window(cx), "o/r#1", "w/ENG-1"), Rc::new(Cell::new(0usize)));
        let (mut vcx, n_cb, (pr, lin)) = (Vcx::from_window(win.into(), cx), Rc::clone(&notifies), preview_pair(""));
        let _sub = win.update(&mut vcx, |_, _, cx| { let e = cx.entity(); cx.observe(&e, move |_, _, _| n_cb.set(n_cb.get() + 1)) }).unwrap();
        for (ep, keep, ok, wn) in [((2, 3, CM::Connected), true, false, 0), ((3, 3, CM::Disconnected), false, false, 2), ((3, 3, CM::Connected), false, true, 2)] {
            notifies.set(0);
            send_preview(win, &mut vcx, ep, kp, PR::Pr(Ok((kp.into(), pr.clone()))));
            send_preview(win, &mut vcx, ep, kl, PR::Linear(Ok((kl.into(), lin.clone()))));
            assert_eq!(notifies.get(), wn);
            win.read_with(&vcx, |ws, _| {
                let (l, t) = (&ws.live, &ws.workspace.transcript);
                assert!(l.in_flight_pr.contains(kp) == keep && t.pr_loading.contains(kp) == keep && l.in_flight_linear.contains(kl) == keep && t.linear_loading.contains(kl) == keep);
                assert!((t.pr_previews.get(kp) == Some(&pr)) == ok && (t.linear_previews.get(kl) == Some(&lin)) == ok);
                assert_eq!(t.active_hover, LHS::LinearIssue(kl.into(), ok.then(|| lin.clone())));
            }).unwrap();
        }
    }
}
#[gpui::test]
fn spawn_preview_formats_updated_at_relative(cx: &mut TestAppContext) {
    w63_block! {
        use {ConnectionMode as CM, LinkHoverState as H, PreviewReply as PR};
        let ((win, iso), ep) = ((fixture_window(cx), "2020-01-01T00:00:00Z"), (1, 1, CM::Connected));
        let mut vcx = Vcx::from_window(win.into(), cx);
        for (ts, kp, kl) in [("", "o/r#1", "w/ENG-1"), (iso, "o/r#2", "w/ENG-2")] {
            let (pr, lin) = preview_pair(ts);
            let ok = |u: &str| if ts.is_empty() { u.is_empty() } else { u.ends_with("days ago") && !u.contains('T') && !u.contains('Z') };
            send_preview(win, &mut vcx, ep, kp, PR::Pr(Ok((kp.into(), pr))));
            win.read_with(&vcx, |ws, _| { let t = &ws.workspace.transcript; let p = &t.pr_previews[kp]; assert!(ok(&p.updated_at) && t.active_hover == H::GitHubPr(kp.into(), Some(p.clone()))); }).unwrap();
            send_preview(win, &mut vcx, ep, kl, PR::Linear(Ok((kl.into(), lin))));
            win.read_with(&vcx, |ws, _| { let t = &ws.workspace.transcript; let l = &t.linear_previews[kl]; assert!(ok(&l.updated_at) && t.active_hover == H::LinearIssue(kl.into(), Some(l.clone()))); }).unwrap();
        }
    }
}
#[gpui::test]
fn save_text_file_bounds_atomic_0600_and_sanitizes_errors(cx: &mut gpui::TestAppContext) {
    let dir = tmp_dir("lb-save", true);
    let (wr, dest) = (write_saved_text, dir.join("note.txt"));
    install_test_guards();
    wr(&dest, b"v1").and_then(|()| wr(&dest, b"v2")).unwrap();
    let big = vec![b'a'; themes::MAX_SAVE_BYTES + 1];
    assert!(wr(&dest, &big).is_err() && std::fs::read(&dest).unwrap() == b"v2");
    let slash = PathBuf::from(format!("{}/sub/", dir.display()));
    assert!(wr(&slash, b"x").is_err() && wr(&dir, b"x").is_err());
    assert!(wr(Path::new("r"), b"x").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let md = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(md, 0o600);
        let p = |n| dir.join(n);
        let (tgt, lk, dlk, ld) = (p("t"), p("lk"), p("dlk"), p("ld"));
        std::fs::write(&tgt, b"keep").unwrap();
        for (a, b) in [(&tgt, &lk), (&p("miss"), &dlk), (&dir, &ld)] {
            symlink(a, b).unwrap();
        }
        assert!(wr(&lk, b"p").is_err() && std::fs::read(&tgt).unwrap() == b"keep");
        assert!(wr(&dlk, b"p").is_err() && wr(&ld.join("x"), b"p").is_err());
        assert!(wr(&ld.join(".").join("x"), b"p").is_err());
        let fifo = p("pipe");
        let mk = std::process::Command::new("mkfifo").arg(&fifo).status();
        if mk.is_ok_and(|s| s.success()) {
            assert!(wr(&fifo, b"x").is_err());
        }
    }
    let raw = ["fail Bearer ", "sec123 https://u:", "p@h/x?token=t1"].concat();
    let clean = sanitize_save_error(&raw);
    assert!(!clean.contains("sec123") && !clean.contains("t1") && !clean.contains("u:p"));
    assert_eq!(sanitize_save_error("   "), "Could not save file.");
    let win = fixture_window(cx);
    win.update(cx, |ws, w, cx| {
        let rec = mount_recording(ws, cx);
        let t = current_host_op_target(&ws.secondary, cx);
        let opts = json!({ "text": "x".repeat(themes::MAX_SAVE_BYTES + 1) });
        spawn_save_path(ws, "s1", true, &opts, t, w, cx);
        let last = host_msgs(&rec).pop().unwrap();
        let r = &last["payload"]["payload"];
        assert!(r["ok"] == false && r["saved"] == false && r["canceled"] == false);
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
#[gpui::test]
fn w61_cache_oauth_deferred_and_pick_starter_flush(cx: &mut TestAppContext) {
    use crate::live_project::live_project_glue::reset_offline_workspace as reset_off;
    use wings_transcript::model::TranscriptAction;
    use {LinkHoverState as H, std::sync::atomic::Ordering::Acquire};
    const A: &str = r#"{"type":"guest.bridge","payload":{"id":"a1","method":"applyConnectionConfig","args":[{"mode":"local"}]}}"#;
    let ((win, mut rx), dir, (pr, lin)) = (live_window(cx), tmp_dir("w61", true), preview_pair(""));
    let mut vcx = Vcx::from_window(win.into(), cx);
    let seed = |ws: &mut Ws| {
        let (l, t) = (&mut ws.live, &mut ws.workspace.transcript);
        let _ = (
            l.in_flight_pr.insert("p".into()),
            t.pr_loading.insert("p".into()),
        );
        let (fl, ll) = (&mut l.in_flight_linear, &mut t.linear_loading);
        let _ = (fl.insert("l".into()), ll.insert("l".into()));
        t.pr_previews.insert("p".into(), pr.clone());
        t.linear_previews.insert("l".into(), lin.clone());
        t.active_hover = H::GitHubPr("p".into(), Some(pr.clone()));
    };
    let clr = |ws: &Ws, all: bool| {
        let (l, t) = (&ws.live, &ws.workspace.transcript);
        let a = t.pr_previews.is_empty() && t.linear_previews.is_empty();
        let b = t.pr_loading.is_empty() && t.linear_loading.is_empty() && t.active_hover == H::None;
        a && b && (!all || (l.in_flight_pr.is_empty() && l.in_flight_linear.is_empty()))
    };
    let arm = |ws: &Ws| {
        let u = ws.secondary.upstream();
        u.queue_connection_apply(pca("local"));
        u.begin_oauth_attempt()
    };
    win.update(&mut vcx, |ws, w, cx| {
        let u = ws.secondary.upstream();
        u.set_connection_store_dir(dir.clone());
        seed(ws);
        reset_off(&mut ws.workspace, false);
        assert!(clr(ws, false));
        ws.connection_mode = ConnectionMode::Fixture;
        seed(ws);
        ws.cancel_connect(cx);
        let t = &ws.workspace.transcript;
        let fix_ok = t.pr_loading.is_empty() && t.linear_loading.is_empty();
        assert!(fix_ok && !t.pr_previews.is_empty());
        for i in 0..4 {
            let ph = [Phase::Connecting, Phase::Online][usize::from(i == 3)];
            (ws.connection_mode, ws.live.connect_busy) = (ConnectionMode::Connected, i == 3);
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = ph);
            seed(ws);
            let (st, c) = (arm(ws), direct_conn("https://b.test".into(), "".into()));
            match i {
                0 => ws.connect_connection(c, w, cx),
                1 => ws.disconnect(cx),
                _ => ws.cancel_connect(cx),
            }
            assert!(clr(ws, true) && st.load(Acquire) && no_pend(ws), "step {i}");
        }
        let (st, g0) = (arm(ws), ws.live.connection_generation);
        ws.cancel_connect(cx);
        assert!(st.load(Acquire) && no_pend(ws) && ws.live.connection_generation == g0);
        let st = arm(ws);
        ws.secondary.upstream().cancel_pending_connect();
        assert!(st.load(Acquire) && no_pend(ws));
        ws.handle_transcript_action(TranscriptAction::PickStarter("hi".into()), cx);
        let tab = &cx.global::<Pcg>().0.tabs[0];
        let want = Some((ws.live.connection_generation, tab.view_id, "hi".into()));
        assert!(tab.draft == "hi" && ws.live_draft == want);
        let _ = last_conn(&mut rx);
    })
    .unwrap();
    for mode in 0..3 {
        win.update(&mut vcx, |ws, w, cx| {
            if mode != 1 {
                mount_surface(ws, SS::Settings, cx);
                cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
            }
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, A, w, cx);
            if mode == 0 {
                ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
            } else if mode == 1 {
                mount_surface(ws, SS::Library, cx);
            }
        })
        .unwrap();
        vcx.run_until_parked();
        assert_eq!(last_conn(&mut rx).is_some(), mode == 2);
        assert!(win.read_with(&vcx, |ws, _| no_pend(ws)).unwrap());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
#[gpui::test]
fn w63_7_stale_defer_preserves_newer_pending_apply(cx: &mut TestAppContext) {
    w63_block! {
        use {crate::live_project::live_project_glue::bump_connection_generation as bump, crate::upstream::current_pending_apply_tag as cur_tag};
        const H: &str = PORTAL_BRIDGE_HANDLER; const U: &str = "https://new.example";
        const V: &str = r#"{"type":"guest.bridge","payload":{"id":"v1","method":"getVersion","args":[]}}"#;
        const A: &str = r#"{"type":"guest.bridge","payload":{"id":"a1","method":"applyConnectionConfig","args":[{"mode":"local"}]}}"#;
        const A2: &str = r#"{"type":"guest.bridge","payload":{"id":"a2","method":"applyConnectionConfig","args":[{"mode":"remote","remoteUrl":"https://new.example"}]}}"#;
        let ((win, mut rx), dir) = (live_window(cx), tmp_dir("w63-7", true)); let mut vcx = Vcx::from_window(win.into(), cx);
        let rem = || { let mut p = pca("remote"); p.url = U.into(); p };
        let rdy = |ws: &mut Ws, cx: &mut WsCx<'_>, rm: bool| { let _ = rm.then(|| mount_surface(ws, SS::Settings, cx)); cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready()); };
        let trip = |ws: &mut Ws, cx: &mut WsCx<'_>, c| match c { 0 => drop(mount_surface(ws, SS::Library, cx)), 1 => drop(bump(ws)), _ => cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().backend_mut().unwrap().reload()) };
        let run = |v: &mut Vcx, f: &dyn Fn(&mut Ws, &mut Window, &mut WsCx<'_>)| { win.update(v, |ws, w, cx| f(ws, w, cx)).unwrap(); v.run_until_parked(); };
        let tp = |v: &mut Vcx| win.read_with(v, |ws, _| ws.secondary.upstream().take_pending_connection_apply()).unwrap();
        run(&mut vcx, &|ws, _, _| ws.secondary.upstream().set_connection_store_dir(dir.clone()));
        for c in 0..3 {
            for (m, a) in [(V, false), (A, true)] { run(&mut vcx, &|ws, w, cx| { rdy(ws, cx, true); ws.process_bridge_message(H, m, w, cx); trip(ws, cx, c); ws.secondary.upstream().queue_connection_apply(rem()); }); assert!(last_conn(&mut rx).is_none() && tp(&mut vcx).is_some_and(|x| x.url == U), "k {c} {a}"); }
            run(&mut vcx, &|ws, w, cx| { rdy(ws, cx, true); ws.process_bridge_message(H, A, w, cx); trip(ws, cx, c); }); assert!(last_conn(&mut rx).is_none() && tp(&mut vcx).is_none(), "drop {c}");
            run(&mut vcx, &|ws, w, cx| { rdy(ws, cx, true); ws.process_bridge_message(H, A, w, cx); trip(ws, cx, c); rdy(ws, cx, c == 0); ws.process_bridge_message(H, A2, w, cx); }); assert!(last_conn(&mut rx).is_some_and(|x| x.url == U) && tp(&mut vcx).is_none(), "a2 {c}");
        };
        for stale in [false, true] { run(&mut vcx, &|ws, w, cx| { rdy(ws, cx, true); ws.secondary.upstream().queue_connection_apply(rem()); ws.process_bridge_message(H, V, w, cx); let _ = stale.then(|| trip(ws, cx, 0)); }); assert!(last_conn(&mut rx).is_none() && tp(&mut vcx).is_some_and(|x| x.url == U)); };
        use crate::upstream::with_pending_apply_tag as wt;
        let (up, nt) = (Up::offline(), next_pending_apply_tag); let (t1, t2, t3, t4, t5, uc) = (nt(), nt(), nt(), nt(), nt(), up.clone());
        let _ = (wt(t2, || up.queue_connection_apply(rem())), wt(t1, || up.queue_connection_apply(pca("local"))));
        let n1 = up.take_pending_connection_apply_for(t1, true).is_none(); assert!(n1 && up.take_pending_connection_apply_for(t2, true).unwrap().url == U);
        wt(t3, || up.queue_connection_apply(pca("local"))); std::thread::spawn(move || wt(t4, || (assert_eq!(cur_tag(), t4), uc.queue_connection_apply(rem())))).join().unwrap();
        let n3 = up.take_pending_connection_apply_for(t3, true).is_none(); assert!(n3 && up.take_pending_connection_apply_for(t4, false).unwrap().url == U);
        up.cancel_pending_connect(); wt(t5, || up.queue_connection_apply(rem())); assert!(up.take_pending_connection_apply().is_none());
        wt(t3, || assert!(std::panic::catch_unwind(|| wt(t4, || panic!("x"))).is_err() && cur_tag() == t3)); assert_eq!(cur_tag(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
#[gpui::test]
fn w63_7_sync_from_client_preserves_oauth_mcp_and_pending(cx: &mut TestAppContext) {
    w63_block! {
        use {crate::upstream::bridge_ops::{test_has_mcp_listener as has_m, test_lock_mcp, test_open_mcp_listener as open_m}, std::sync::atomic::Ordering::Acquire};
        let (_lk, (win, _rx), mid) = (test_lock_mcp(), live_window(cx), open_m());
        win.update(cx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.connect(direct_conn("https://gw.example".into(), "tok".into()))); ws.sync_from_client(w, cx);
            let st = ws.secondary.upstream().begin_oauth_attempt();
            let chk = |ws: &mut Ws, w: &mut Window, cx: &mut WsCx<'_>, m: &str, c: bool, tag: &str| { ws.secondary.upstream().queue_connection_apply(pca(m)); ws.sync_from_client(w, cx); let u = ws.secondary.upstream(); let p = u.take_pending_connection_apply(); assert!(u.is_connected() == c && !st.load(Acquire) && has_m(&mid) && p.is_some_and(|a| a.mode == m), "{tag}"); };
            assert!(!ws.secondary.upstream().is_connected()); cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost); chk(ws, w, cx, "local", false, "2A");
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online); chk(ws, w, cx, "remote", true, "2B");
            ws.workspace.active_profile = "other".into(); chk(ws, w, cx, "local", true, "2C"); assert_eq!(ws.workspace.active_profile, "default");
            ws.secondary.upstream().queue_connection_apply(pca("local")); ws.secondary.upstream().cancel_pending_connect(); assert!(st.load(Acquire) && !has_m(&mid) && no_pend(ws));
        }).unwrap();
    }
}
#[gpui::test]
fn w68_9_live_bridge_host_op_fail_closed_and_live_client_sidecar_retry(cx: &mut TestAppContext) {
    w63_block! {
        use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue as fsb;
        let ((win, mut rx), bh) = (live_window(cx), BrowserHost::recording(Default::default(), Default::default(), None)); let (mut vcx, rec) = (Vcx::from_window(win.into(), cx), RecordingWebView::new(&WebViewConfig::default(), bh)); let cl = rec.clone();
        win.update(&mut vcx, |ws, w, cx| {
            let h = cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().ensure_surface_with(SS::Settings, || Ok((Box::new(cl), None)))).unwrap(); let (n0, g_id) = (rec.calls().len(), h.generation());
            assert!(!deliver_host_op_reply(&ws.secondary, None, "a", json!({}), cx) && !deliver_host_op_reply(&ws.secondary, Some((SS::Settings, None)), "b", json!({}), cx) && rec.calls().len() == n0); ws.secondary.slot_handle = None; assert_eq!(current_host_op_target(&ws.secondary, cx), Some((SS::Settings, Some(g_id))));
            assert!(deliver_host_op_reply(&ws.secondary, Some((SS::Settings, Some(g_id))), "c", json!({"ok":1}), cx) && !deliver_host_op_reply(&ws.secondary, Some((SS::Settings, Some(g_id + 5))), "d", json!({}), cx) && rec.calls().len() == n0 + 1);
            let g0 = ws.live.connection_generation; assert!(ws.live.need_appearances()); ws.live.appearances_in_flight = true; assert!(!ws.live.need_appearances()); ws.live.finish_appearances(g0, false); ws.live.finish_appearances(g0 + 1, true); assert!(ws.live.appearances_in_flight); ws.live.finish_appearances(g0, true); assert!(!ws.live.appearances_in_flight && ws.live.need_appearances());
            ws.live.fetched_appearances = true; assert!(!ws.live.need_appearances()); ws.live.appearances_in_flight = true; ws.live.reset_for_offline(); assert!(!ws.live.appearances_in_flight && ws.live.need_appearances());
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online); (ws.connection_mode, ws.live.last_phase) = (ConnectionMode::Connected, Some(Phase::Online)); fsb::on_online(ws, "default", w, cx); assert!(ws.live.fetched_profiles.contains("default"));
        }).unwrap();
        let next_tree = |rx: &mut CmdRx| std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c { Command::Rpc { id, method, .. } if method == "projects.tree" => Some(id), _ => None }).unwrap(); let id1 = next_tree(&mut rx);
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id: id1, result: Err("boom".into()) }))); vcx.run_until_parked(); win.update(&mut vcx, |ws, w, cx| { assert!(!ws.live.fetched_profiles.contains("default")); crate::live_client::sync::clear_shared(cx); fsb::on_online(ws, "default", w, cx); assert!(ws.live.fetched_profiles.contains("default")); ws.live.connection_generation += 1; }).unwrap();
        let id2 = next_tree(&mut rx); vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id: id2, result: Err("late".into()) }))); vcx.run_until_parked(); assert!(win.read_with(&vcx, |ws, _| ws.live.fetched_profiles.contains("default")).unwrap());
        win.update(&mut vcx, |ws, w, cx| { fsb::on_online(ws, "alpha", w, cx); ws.refresh_profile_sidecars("alpha", w, cx); }).unwrap(); let id3 = next_tree(&mut rx); vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| { g.0.event(Event::Result { id: id3, result: Ok(json!({"projects":[]})) }); })); vcx.run_until_parked(); let id4 = next_tree(&mut rx); vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| { g.0.event(Event::Result { id: id4, result: Ok(json!({"projects":[]})) }); })); vcx.run_until_parked(); assert!(win.read_with(&vcx, |ws, _| ws.live.fetched_profiles.contains("alpha")).unwrap());
        win.update(&mut vcx, |ws, w, cx| { use wings_webview::embed::PortalUpstream; let _ = mount_recording(ws, cx); cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready()); assert!(ws.secondary.upstream().open_external("https://ex.test\n").is_err()); let msg = r#"{"type":"guest.openExternal","payload":{"id":"e1","url":"javascript:alert(1)"}}"#; ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, msg, w, cx); let t = ws.shell.toasts.last().unwrap(); let m = t.message.as_deref().unwrap_or(""); assert!(t.title == "Blocked link" && m.contains("rejected by policy") && !m.contains("control characters")); assert!(ws.secondary.upstream().take_last_open_external_error().is_none()); }).unwrap();
    }
}
