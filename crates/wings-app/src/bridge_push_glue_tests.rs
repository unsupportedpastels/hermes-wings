use super::*;
use crate::globals::{ProtocolClientGlobal, WebViewHostGlobal, register_globals};
use crate::prefs::{
    ALLOWED_SHARED_UI_PREF_KEYS, PREFS_FILE_NAME, load_shared_ui_prefs_from,
    sidebar_hide_messaging, sidebar_show_archived, sidebar_sort_key,
};
use crate::secondary::SecondaryRouteRequest;
use crate::upstream::connection_store::SavedConnection;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, TestAppContext};
use std::{fs, path::PathBuf, time::Instant};
use wings_protocol::{api::Connection, api::Event, core::Client};
use wings_shell::model::NavDestination;
use wings_sidebar::{filter::SidebarOrdering as So, model::SidebarAction as Sa};
use wings_ui::Theme;
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .collect()
}

fn mount_ready(cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    cx.update_global::<WebViewHostGlobal, _>(|g, _| {
        g.test_host_mut()
            .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
            .expect("mount");
        g.test_host_mut().mark_ready();
    });
    rec
}

fn msgs_of(rec: &RecordingWebView, kind: &str) -> Vec<Value> {
    host_msgs(rec)
        .into_iter()
        .filter(|m| m["type"] == kind)
        .collect()
}
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-bpg-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

#[gpui::test]
fn scope_changed_dedups_and_fires_on_tuple_or_slot_change(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let host = SecondarySurfaceHost::default();
    cx.update(|cx| {
        // Unmounted slot emits nothing.
        assert!(!host.sync_scope("local", "default", Some("s1"), "", cx));
        let rec = mount_ready(cx);
        let url = "https://u:pw@gw.example.test:8443/p?token=secret#frag";
        assert!(host.sync_scope("local", "default", Some("s1"), url, cx));
        assert!(!host.sync_scope("local", "default", Some("s1"), url, cx));
        assert!(!host.sync_scope(" local ", " default ", Some(" s1 "), url, cx));
        assert!(host.sync_scope("local", "work", Some("s1"), url, cx));
        assert!(host.sync_scope("local", "work", Some("s2"), url, cx));
        assert!(host.sync_scope("local", "work", None, url, cx));
        assert!(!host.sync_scope("local", "work", Some(""), url, cx));
        assert!(host.sync_scope("rem-1", "work", None, url, cx));

        let scopes = msgs_of(&rec, "host.scopeChanged");
        let p0 = &scopes[0]["payload"];
        assert!(scopes.len() == 5 && p0["connectionId"] == "local" && p0["profile"] == "default");
        assert!(p0["activeSessionId"] == "s1" && p0["authGeneration"] == 0);
        assert_eq!(p0["gatewayDisplayUrl"], "https://gw.example.test:8443/p");
        assert!(scopes[1]["payload"]["profile"] == "work");
        assert!(scopes[2]["payload"]["activeSessionId"] == "s2");
        assert!(scopes[3]["payload"]["activeSessionId"].is_null());
        assert!(scopes[4]["payload"]["connectionId"] == "rem-1");
        // Evict + remount resets dedup so the same scope is pushed to the fresh slot.
        cx.update_global::<WebViewHostGlobal, _>(|g, _| assert!(g.test_host_mut().force_evict()));
        assert!(!host.sync_scope("rem-1", "work", None, url, cx));
        let rec2 = mount_ready(cx);
        assert!(host.sync_scope("rem-1", "work", None, url, cx));
        assert_eq!(msgs_of(&rec2, "host.scopeChanged").len(), 1);
    });
}

#[gpui::test]
fn auth_rotated_emits_before_connections_changed_and_marks_signed_out(cx: &mut TestAppContext) {
    install_test_guards();
    let (dir, (tx, _rx)) = (temp_dir("auth"), tokio::sync::mpsc::unbounded_channel());
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(Client::new(tx)));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(Default::default(), w, cx));
    win.update(cx, |ws, window, cx| {
        ws.secondary
            .upstream()
            .set_connection_store_dir(dir.clone());
        let rec = mount_ready(cx);
        let conn = Connection {
            url: "http://127.0.0.1:18771".into(),
            token: "tok-live".into(),
            ..Default::default()
        };
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.connect(conn);
            g.0.event(Event::Connecting("dialing".into()));
        });
        ws.sync_from_client(window, cx);
        assert!(msgs_of(&rec, "host.authRotated").is_empty());
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.event(Event::Connected));
        ws.sync_from_client(window, cx);
        let msgs = host_msgs(&rec);
        let pos = |k| msgs.iter().position(|m| m["type"] == k).expect(k);
        let (auth_i, conn_i) = (pos("host.authRotated"), pos("host.connectionsChanged"));
        let ap = &msgs[auth_i]["payload"];
        assert!(auth_i < conn_i && ap["connectionId"] == "local" && ap["authGeneration"] == 1);
        assert!(ap.get("signedOut").is_none());
        assert_eq!(msgs_of(&rec, "host.scopeChanged").len(), 1);
        ws.sync_from_client(window, cx);
        assert_eq!(msgs_of(&rec, "host.scopeChanged").len(), 1);

        // Simulate signed-out primary OAuth entry.
        ws.secondary.upstream().set_connection(None);
        ws.secondary
            .upstream()
            .with_store(|s| {
                let row = SavedConnection {
                    id: "rem-oauth".into(),
                    kind: "remote".into(),
                    url: "https://gw.example.test".into(),
                    auth_mode: "oauth".into(),
                    oauth_connected: false,
                    is_primary: true,
                    ..Default::default()
                };
                s.save_all(vec![row])
            })
            .expect("save");
        let mark = host_msgs(&rec).len();
        ws.secondary.notify_connection_changed(cx);
        let tail = &host_msgs(&rec)[mark..];
        assert!(tail.len() == 2 && tail[0]["type"] == "host.authRotated");
        assert_eq!(tail[0]["payload"]["connectionId"], "rem-oauth");
        assert!(tail[0]["payload"]["authGeneration"] == 2);
        assert!(tail[0]["payload"]["signedOut"] == true);
        assert_eq!(tail[1]["type"], "host.connectionsChanged");
    })
    .expect("authRotated test");
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn open_route_and_inline_get_profile_routes_dispatch(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = temp_dir("open");
    fs::write(webapp.join("index.html"), b"<!doctype html><html></html>").expect("index");
    win.update(cx, |_, window, cx| {
        let rec = mount_ready(cx);
        let mut host = SecondarySurfaceHost::default();
        let t0 = Instant::now();
        let mk = |profile: &'static str, session_id: Option<&'static str>| {
            SecondaryRouteRequest {
                destination: NavDestination::Settings,
                theme: Theme::dark(),
                profile,
                session_id,
                webapp_dir: Some(&webapp),
                gateway_display_url: None,
            }
        };
        assert_eq!(host.open_route_with_now(mk("alpha", Some("s1")), t0, window, cx), Ok(true));
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let m0 = host_msgs(&rec).len();
        assert_eq!(host.open_route_with_now(mk("alpha", Some("s1")), t0, window, cx), Ok(true));
        assert!(host_msgs(&rec)[m0..].iter().all(|m| m["type"] != "host.scopeChanged"));
        assert_eq!(host.open_route_with_now(mk("beta", Some("s2")), t0, window, cx), Ok(true));
        let sc: Vec<Value> = host_msgs(&rec)[m0..]
            .iter()
            .filter(|m| m["type"] == "host.scopeChanged")
            .cloned()
            .collect();
        assert_eq!(sc.len(), 1);
        assert_eq!(sc[0]["payload"]["profile"], "beta");
        assert_eq!(sc[0]["payload"]["activeSessionId"], "s2");

        // Inline guest.bridge getProfileRoutes routes through upstream snapshot.
        let snap = (
            json!([
                { "connectionId": "local", "connectionKind": "local", "profile": "default", "targetProfile": "ignored" },
                { "connectionId": "cloud-1", "connectionKind": "cloud", "profile": "ops", "targetProfile": "root-ops" },
                { "connectionId": "local", "connectionKind": "local", "profile": "default" }
            ]),
            json!([
                { "connectionId": "local", "kind": "local", "reachable": true },
                { "connectionId": "cloud-1", "kind": "cloud", "reachable": true }
            ]),
        );
        host.publish_roster(&snap, cx);
        assert_eq!(msgs_of(&rec, "host.nativeEvent").len(), 1);
        let call = json!({
            "type": "guest.bridge",
            "payload": { "id": "pr-1", "method": "getProfileRoutes", "args": [[], null] }
        })
        .to_string();
        assert!(host.begin_dispatch_bridge_payload(PORTAL_BRIDGE_HANDLER, &call, cx).is_some());
        let reply = host_msgs(&rec).pop().expect("bridgeResponse");
        assert_eq!(reply["type"], "host.bridgeResponse");
        assert_eq!(reply["payload"]["id"], "pr-1");
        assert_eq!(reply["payload"]["ok"], true);
        assert_eq!(
            reply["payload"]["payload"],
            json!([
                { "connectionId": "local", "mode": "local", "primary": true, "profile": "default", "targetProfile": "default" },
                { "connectionId": "cloud-1", "mode": "remote", "profile": "ops", "targetProfile": "root-ops" }
            ])
        );
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let _ = g.test_host_mut().force_evict();
        });
    })
    .expect("open_route and getProfileRoutes");
    let _ = fs::remove_dir_all(&webapp);
}

#[test]
fn get_profile_routes_handles_empty_filter_and_failed_local_fallback() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    assert_eq!(
        up.handle_bridge_call("getProfileRoutes", &[]),
        Some(json!([]))
    );
    up.set_roster_snapshot(
        json!([
            { "connectionId": "local", "profile": "default" },
            { "connectionId": "ssh-1", "profile": "worker", "targetProfile": "remote-worker" }
        ]),
        json!([
            { "connectionId": "local", "kind": "local", "reachable": false, "error": "boom" },
            { "connectionId": "ssh-1", "kind": "ssh", "reachable": true }
        ]),
    );
    let all = up
        .handle_bridge_call(
            "getProfileRoutes",
            &[json!(["default", "cached"]), Value::Null],
        )
        .expect("handled");
    assert_eq!(
        all,
        json!([
            { "connectionId": "local", "mode": "local", "primary": true, "profile": "default", "targetProfile": "default" },
            { "connectionId": "ssh-1", "mode": "remote", "profile": "worker", "targetProfile": "remote-worker" },
            { "connectionId": "local", "mode": "local", "primary": true, "profile": "cached", "targetProfile": "cached" }
        ])
    );
    assert_eq!(
        up.handle_bridge_call("getProfileRoutes", &[json!(["cached"]), json!("ssh-1")]),
        Some(json!([
            { "connectionId": "ssh-1", "mode": "remote", "profile": "worker", "targetProfile": "remote-worker" }
        ]))
    );
    assert_eq!(
        up.handle_bridge_call("getProfileRoutes", &[json!([]), json!("missing")]),
        Some(json!([]))
    );
    // Deferred connect-on-demand local source does not synthesize fallback rows.
    up.set_roster_snapshot(
        json!([]),
        json!([{ "connectionId": "local", "kind": "local", "reachable": false, "error": "connect-on-demand" }]),
    );
    assert_eq!(
        up.handle_bridge_call("getProfileRoutes", &[json!(["cached"]), Value::Null]),
        Some(json!([]))
    );
}

#[gpui::test]
fn sidebar_filter_persistence_round_trips_and_skips_state_preset(cx: &mut TestAppContext) {
    install_test_guards();
    let (keys, dir) = (
        [
            SIDEBAR_HIDE_MESSAGING_KEY,
            SIDEBAR_SHOW_ARCHIVED_KEY,
            SIDEBAR_SORT_KEY,
        ],
        temp_dir("prefs"),
    );
    assert!(keys.iter().all(|k| ALLOWED_SHARED_UI_PREF_KEYS.contains(k)));
    let path = dir.join(PREFS_FILE_NAME);
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, window, cx| {
        let prev = snapshot_filter(ws);
        assert!(sidebar_filter_pref_updates(prev, prev).is_empty());
        ws.apply_sidebar_filter(Sa::ToggleHideMessaging, window, cx);
        ws.apply_sidebar_filter(Sa::ToggleShowArchived, window, cx);
        ws.apply_sidebar_filter(Sa::SetSidebarOrdering(So::Tokens), window, cx);
        assert!(!persist_filter_at(ws, prev, true, Some(&path), cx));
        ws.options.state_preset = Some("landing".into());
        assert!(!persist_filter_at(ws, prev, false, Some(&path), cx) && !path.exists());

        ws.options.state_preset = None;
        assert!(persist_filter_at(ws, prev, false, Some(&path), cx));
        let loaded = load_shared_ui_prefs_from(&path);
        let get = |k| loaded.get(k).map(String::as_str);
        assert_eq!(get(SIDEBAR_HIDE_MESSAGING_KEY), Some("true"));
        assert_eq!(get(SIDEBAR_SHOW_ARCHIVED_KEY), Some("true"));
        assert_eq!(get(SIDEBAR_SORT_KEY), Some("tokens"));
        assert!(sidebar_hide_messaging(&loaded) && sidebar_show_archived(&loaded));
        assert_eq!(sidebar_sort_key(&loaded), So::Tokens);

        let before_reset = snapshot_filter(ws);
        ws.apply_sidebar_filter(Sa::ResetSidebarFilters, window, cx);
        assert!(persist_filter_at(ws, before_reset, false, Some(&path), cx));
        let reset = load_shared_ui_prefs_from(&path);
        assert!(!sidebar_hide_messaging(&reset) && !sidebar_show_archived(&reset));
        assert_eq!(sidebar_sort_key(&reset), So::Updated);

        for ord in [So::Updated, So::Created, So::Status, So::Tokens, So::Cost] {
            let upd = sidebar_filter_pref_updates((false, false, So::Updated), (false, false, ord));
            if ord == So::Updated {
                assert!(upd.is_empty());
            } else {
                let map: BTreeMap<_, _> =
                    upd.into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
                assert_eq!(sidebar_sort_key(&map), ord);
            }
        }
    })
    .expect("sidebar filter persistence");
    let _ = fs::remove_dir_all(&dir);
}

/// A page belongs to this machine: a chat of another machine in front must not become its agent.
#[gpui::test]
fn a_chat_of_another_machine_leaves_the_page_with_its_agent(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(Client::new(tx)));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(Default::default(), w, cx));
    win.update(cx, |ws, _, cx| {
        let rec = mount_ready(cx);
        ws.workspace.active_profile = "ops".into();
        let far = wings_protocol::remote_owner::encode("far-machine", "default");
        crate::remote_tabs::enter(&mut ws.workspace, &mut ws.live, &far, "Far".into());
        assert_eq!(ws.workspace.active_profile, far);

        sync_workspace_scope(ws, cx);
        ws.sync_secondary_context();
        let told = msgs_of(&rec, "host.scopeChanged").pop().expect("told");
        assert_eq!(told["payload"]["profile"], "ops");
        assert_eq!(ws.secondary.bridge_context(None).profile, "ops");
    })
    .unwrap();
}
