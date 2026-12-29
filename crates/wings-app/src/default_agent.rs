//! "Make default agent": where Wings connects at launch and where a plain New chat starts.
//!
//! Follows Desktop's `store/default-profile.ts` and `new-session-route.ts`: once this window picked
//! an agent itself, New chat stays with that agent until another default is chosen.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Window};
use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_protocol::ssh_remote::is_ssh;
use wings_sidebar::state::encode_fleet_agent_target;
use wings_webview::bridge::PortalBridgeToWeb;

use crate::globals::ProtocolClientGlobal;
use crate::live_bridge_helpers::post_bridge_if_mounted;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::prepare_fleet_connection;
use crate::prefs::default_agent::{self as saved, AgentRoute};
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

/// The machine Wings runs on, as the page names it.
const LOCAL: &str = "local";
const SAVE_ERR: &str = "Could not save the default agent.";

/// The default each window's own pick replaced.
#[derive(Default)]
struct Picks(HashMap<EntityId, Option<AgentRoute>>);

impl Global for Picks {}

fn machine(id: Option<&str>) -> &str {
    id.map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(LOCAL)
}

/// Remembers that the window chose an agent.
pub(crate) fn note_pick(window: EntityId, cx: &mut App) {
    note_pick_over(window, saved::load(), cx);
}

fn note_pick_over(window: EntityId, route: Option<AgentRoute>, cx: &mut App) {
    if !cx.has_global::<Picks>() {
        cx.set_global(Picks::default());
        cx.on_window_closed(|cx, _| {
            if !cx.has_global::<Picks>() {
                return;
            }
            let live: std::collections::HashSet<EntityId> = cx
                .windows()
                .into_iter()
                .filter_map(|w| w.downcast::<Ws>()?.entity(cx).ok())
                .map(|e| e.entity_id())
                .collect();
            cx.update_global::<Picks, _>(|picks, _| picks.0.retain(|id, _| live.contains(id)));
        })
        .detach();
    }
    cx.update_global::<Picks, _>(|picks, _| picks.0.insert(window, route));
}

/// Forgets the window's pick: a plain New chat took the default.
pub(crate) fn clear_pick(window: EntityId, cx: &mut App) {
    if cx.has_global::<Picks>() {
        cx.update_global::<Picks, _>(|picks, _| picks.0.remove(&window));
    }
}

/// Opens the default agent for a plain New chat; `false` when the current agent is right.
pub(crate) fn open_for_new_chat(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) -> bool {
    let id = cx.entity_id();
    let machine = ws.workspace.connection_id.clone();
    let profile = cx.global::<ProtocolClientGlobal>().0.profile().to_owned();
    let Some(target) = target_for(saved::load(), id, (&machine, &profile), cx) else {
        return false;
    };
    ws.open_agent(target, true, window, cx);
    clear_pick(id, cx);
    true
}

/// The connection to open at launch: the one used last, pointed at the default agent.
pub(crate) fn startup_connection(
    ws: &mut Ws,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> Option<Connection> {
    let restored = crate::first_run::try_restore_or_start_local(ws, window, cx);
    let route = saved::load();
    // A starting local gateway connects by itself, to `local_profile`.
    if route.is_none() || ws.first_run.local_autostart {
        return restored;
    }
    launch(ws, route, restored)
}

/// The default agent when it lives on another machine: no local gateway has to start for it.
pub(crate) fn on_other_machine(ws: &mut Ws) -> Option<Connection> {
    let route = saved::load()?;
    if machine(route.connection_id.as_deref()) == LOCAL {
        return None;
    }
    launch(ws, Some(route), None)
}

/// The agent to open on the gateway of this computer.
pub(crate) fn local_profile() -> String {
    profile_here(saved::load())
}

fn profile_here(route: Option<AgentRoute>) -> String {
    route
        .filter(|route| machine(route.connection_id.as_deref()) == LOCAL)
        .map_or_else(|| "default".to_owned(), |route| route.profile)
}

fn launch(
    ws: &mut Ws,
    route: Option<AgentRoute>,
    restored: Option<Connection>,
) -> Option<Connection> {
    let (list, dir) = ws.secondary.upstream().with_store(|store| {
        let list = store.list().to_vec();
        (list, store.dir().map(Path::to_path_buf))
    });
    let mut opened = None;
    let upstream = ws.secondary.upstream();
    let conn = route_launch(route, restored, &list, |entry, profile| {
        let (saved, _) = crate::ssh_machine::saved(upstream, &entry.id);
        let entry = saved.as_ref().unwrap_or(entry);
        let token = |url: &str, oauth| load_token_in(dir.as_deref(), url, oauth);
        let made = prepare_fleet_connection(Some(entry), &entry.id, profile, |url, oauth| {
            token(url, oauth).unwrap_or_default()
        });
        let (conn, _) = made.ok()?;
        opened = Some(entry.id.clone());
        Some(conn)
    });
    if let Some(id) = opened {
        ws.workspace.connection_id = id.clone();
        ws.workspace.overview.active_connection_id = Some(id);
    }
    conn
}

/// The agent a plain New chat should open, or `None` to stay with the current one.
fn target_for(
    route: Option<AgentRoute>,
    window: EntityId,
    (connection, profile): (&str, &str),
    cx: &mut App,
) -> Option<String> {
    let picked = cx.update_default_global::<Picks, _>(|picks, _| picks.0.get(&window).cloned());
    if picked.is_some_and(|over| over == route) {
        return None;
    }
    let route = route?;
    let there = machine(route.connection_id.as_deref());
    if there != machine(Some(connection)) {
        return Some(encode_fleet_agent_target(there, &route.profile));
    }
    (route.profile != profile).then_some(route.profile)
}

/// Points the connection restored at launch at the default agent. `other` builds a connection to
/// another saved machine; when it cannot, the restored one stays as it is.
fn route_launch(
    route: Option<AgentRoute>,
    restored: Option<Connection>,
    list: &[SavedConnection],
    other: impl FnOnce(&SavedConnection, &str) -> Option<Connection>,
) -> Option<Connection> {
    let Some(route) = route else {
        return restored;
    };
    let there = machine(route.connection_id.as_deref());
    let entry = list.iter().find(|entry| entry.id == there);
    match (entry, restored) {
        (Some(entry), Some(mut conn)) if entry.url == conn.url => {
            conn.profile = route.profile;
            Some(conn)
        }
        (Some(entry), restored) => other(entry, &route.profile).or(restored),
        // "This computer" has no saved entry of its own; a removed machine has none any more.
        (None, Some(mut conn))
            if there == LOCAL && is_loopback(&conn.url) && !is_ssh(&conn.url) =>
        {
            conn.profile = route.profile;
            Some(conn)
        }
        (None, restored) => restored,
    }
}

fn is_loopback(url: &str) -> bool {
    let host = url.split_once("://").map_or(url, |(_, rest)| rest);
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|name| {
        host.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
    })
}

/// A default saved off the UI thread that open pages have not heard about yet.
fn chosen() -> MutexGuard<'static, Option<AgentRoute>> {
    static CHOSEN: Mutex<Option<AgentRoute>> = Mutex::new(None);
    CHOSEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells the open page about a new default, whichever window shows it.
pub(crate) fn announce(cx: &mut App) {
    if let Some(route) = chosen().take() {
        announce_route(&route, cx);
    }
}

fn announce_route(route: &AgentRoute, cx: &mut App) -> bool {
    post_bridge_if_mounted(
        cx,
        PortalBridgeToWeb::DefaultProfileChanged {
            route: route.to_json(),
            change: "chosen".to_owned(),
        },
    )
}

/// Answers `profile.getDefault` and `profile.setDefault`.
pub(crate) fn handle(method: &str, args: &[Value]) -> Option<Value> {
    match method {
        "profile.getDefault" => Some(saved::load().map_or(Value::Null, |r| r.to_json())),
        "profile.setDefault" => Some(set(args, |route| {
            let saved = saved::save(None, route);
            if saved {
                *chosen() = Some(route.clone());
            }
            saved
        })),
        _ => None,
    }
}

fn set(args: &[Value], save: impl FnOnce(&AgentRoute) -> bool) -> Value {
    let route = AgentRoute::parse(args.first().unwrap_or(&Value::Null));
    match route {
        Ok(route) if save(&route) => route.to_json(),
        Ok(_) => json!({ "ok": false, "error": SAVE_ERR }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, TestAppContext};

    use super::*;
    use crate::install_test_guards;
    use crate::prefs::{PREFS_FILE_NAME, UiPrefs, save_to};

    fn route(connection_id: Option<&str>, profile: &str) -> AgentRoute {
        AgentRoute {
            connection_id: connection_id.map(str::to_owned),
            profile: profile.to_owned(),
        }
    }

    fn conn(url: &str, profile: &str) -> Connection {
        Connection {
            url: url.to_owned(),
            token: String::new(),
            oauth: false,
            profile: profile.to_owned(),
        }
    }

    #[test]
    fn agents_page_asks_the_saved_preference_not_the_chat_in_front() {
        use crate::upstream::GatewayPortalUpstream;
        use wings_webview::{
            BridgeContext, BridgeDispatchAction, BrowserHost, RecordingWebView, SecondarySurface,
            WebViewConfig, WebViewHost, bridge_ok_response, execute_deferred_bridge_op,
        };

        install_test_guards();
        let mut host = WebViewHost::new();
        let browser = BrowserHost::recording(Default::default(), Default::default(), None);
        let view = RecordingWebView::new(&WebViewConfig::default(), browser);
        host.ensure_surface_with(SecondarySurface::Settings, || {
            Ok((Box::new(view.clone()), None))
        })
        .expect("mount");
        let ctx = BridgeContext {
            profile: "ops-agent".into(),
            connection_id: "local".into(),
            ..Default::default()
        };
        let up = GatewayPortalUpstream::offline();
        // The pin answers null when nothing is saved. A broken write must not look successful.
        for method in ["profile.getDefault", "profile.setDefault"] {
            let request =
                json!({"type":"guest.bridge", "payload":{"id":"d", "method":method, "args":[]}});
            let action = host.begin_bridge_dispatch_with_context(&request.to_string(), &ctx, &up);
            let Some(BridgeDispatchAction::Defer { op, .. }) = action else {
                panic!("{method} bypassed the saved default: {:?}", view.calls());
            };
            let expected = handle(method, &[]).expect("default preference");
            assert_eq!(
                execute_deferred_bridge_op(&op, &ctx, &up),
                bridge_ok_response("d", expected)
            );
        }
    }

    #[test]
    fn default_agent_is_checked_saved_and_kept_by_other_saves() {
        install_test_guards();
        let dir = std::env::temp_dir().join(format!("wings-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let write = |arg: Value| set(&[arg], |route| saved::save(Some(&path), route));
        for bad in [
            json!(null),
            json!({"profile": "ops"}),
            json!({"connectionId": null, "profile": "Ops"}),
            json!({"connectionId": null, "profile": ""}),
            json!({"connectionId": null, "profile": "-ops"}),
            json!({"connectionId": " m1", "profile": "ops"}),
            json!({"connectionId": 4, "profile": "ops"}),
        ] {
            assert!(write(bad.clone())["error"].is_string(), "{bad}");
            assert_eq!(saved::load_from(&path), None);
        }
        let ok = json!({"connectionId": "m1", "profile": "ops"});
        assert_eq!(write(ok.clone()), ok);
        save_to(&path, &UiPrefs::default()).expect("other save");
        assert_eq!(saved::load_from(&path), Some(route(Some("m1"), "ops")));
        let broken = json!({"default_agent": {"connectionId": null, "profile": "../x"}});
        std::fs::write(&path, broken.to_string()).expect("write");
        assert_eq!(saved::load_from(&path), None);
        let refused = set(&[ok], |_| false);
        assert_eq!(refused["error"], SAVE_ERR);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The page may be shown by another window than the one that saved, so it goes to the page
    /// itself, once.
    #[gpui::test]
    fn new_default_reaches_the_open_page_once(cx: &mut TestAppContext) {
        use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};
        install_test_guards();
        cx.update(|cx| {
            crate::globals::register_globals(cx, Default::default(), None);
            *chosen() = Some(route(None, "early"));
            announce(cx);
            assert_eq!(*chosen(), None, "no page, nothing kept for a later one");
            let host = BrowserHost::recording(Default::default(), Default::default(), None);
            let view = RecordingWebView::new(&WebViewConfig::default(), host);
            let shown = view.clone();
            cx.update_global::<crate::globals::WebViewHostGlobal, _>(|g, _| {
                let made = || Ok((Box::new(shown) as Box<_>, None));
                let settings = SecondarySurface::Settings;
                g.test_host_mut()
                    .ensure_surface_with(settings, made)
                    .expect("mount");
                g.test_host_mut().mark_ready();
            });
            *chosen() = Some(route(Some("m1"), "ops"));
            announce(cx);
            announce(cx);
            let calls = view.calls();
            let told: Vec<_> = calls
                .iter()
                .filter(|call| call.contains("host.defaultProfileChanged"))
                .collect();
            assert_eq!(told.len(), 1);
            for part in [
                "\"connectionId\":\"m1\"",
                "\"profile\":\"ops\"",
                "\"chosen\"",
            ] {
                assert!(told[0].contains(part), "{part} in {}", told[0]);
            }
        });
    }

    #[gpui::test]
    fn plain_new_chat_follows_the_default_until_the_window_picks(cx: &mut TestAppContext) {
        install_test_guards();
        cx.update(|cx| {
            let one = cx.new(|_| ()).entity_id();
            let two = cx.new(|_| ()).entity_id();
            let ops = || Some(route(None, "ops"));
            let here = ("local", "default");
            assert_eq!(target_for(None, one, here, cx), None);
            assert_eq!(target_for(ops(), one, here, cx).as_deref(), Some("ops"));
            assert_eq!(target_for(ops(), one, ("", "ops"), cx), None);
            // This window picked an agent; the other one still uses the default.
            note_pick_over(one, ops(), cx);
            assert_eq!(target_for(ops(), one, here, cx), None);
            assert_eq!(target_for(ops(), two, here, cx).as_deref(), Some("ops"));
            // A newer default is the newest choice.
            let remote = || Some(route(Some("m1"), "ops"));
            let want = encode_fleet_agent_target("m1", "ops");
            assert_eq!(target_for(remote(), one, here, cx), Some(want));
            assert_eq!(target_for(remote(), one, ("m1", "ops"), cx), None);
            clear_pick(one, cx);
            assert_eq!(target_for(ops(), one, here, cx).as_deref(), Some("ops"));
        });
    }

    #[test]
    fn launch_opens_the_default_agent() {
        let entry = |id: &str, url: &str| SavedConnection {
            id: id.to_owned(),
            url: url.to_owned(),
            ..Default::default()
        };
        let (here, away) = ("http://127.0.0.1:9119", "https://away.example");
        let list = [entry("m1", away)];
        let to = |entry: &SavedConnection, profile: &str| Some(conn(&entry.url, profile));
        let launch = |saved: Option<AgentRoute>, restored: Option<Connection>| {
            route_launch(saved, restored, &list, to).map(|c| (c.url, c.profile))
        };
        let at = |url: &str, profile: &str| Some((url.to_owned(), profile.to_owned()));
        let old = |url| Some(conn(url, "default"));
        assert_eq!(launch(None, old(here)), at(here, "default"));
        assert_eq!(launch(Some(route(None, "ops")), old(here)), at(here, "ops"));
        assert_eq!(
            launch(Some(route(None, "ops")), old(away)),
            at(away, "default")
        );
        let remote = || Some(route(Some("m1"), "ops"));
        assert_eq!(launch(remote(), old(away)), at(away, "ops"));
        assert_eq!(launch(remote(), old(here)), at(away, "ops"));
        assert_eq!(launch(remote(), None), at(away, "ops"));
        let gone = Some(route(Some("gone"), "ops"));
        assert_eq!(launch(gone, old(here)), at(here, "default"));
        assert_eq!(profile_here(Some(route(None, "ops"))), "ops");
        assert_eq!(
            profile_here(remote()),
            "default",
            "not an agent of this computer"
        );
        assert_eq!(profile_here(None), "default");
        let locked = route_launch(remote(), old(here), &list, |_, _| None);
        assert_eq!(locked.map(|c| c.url).as_deref(), Some(here));
        for (url, want) in [
            (here, true),
            ("http://localhost/", true),
            ("https://localhost.example", false),
        ] {
            assert_eq!(is_loopback(url), want, "{url}");
        }
    }

    #[gpui::test]
    fn closed_workspaces_are_removed_from_default_agent_picks(cx: &mut TestAppContext) {
        install_test_guards();
        let opts = crate::RuntimeOptions::default();
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let main = cx.add_window(|_, cx| {
            Ws::from_loaded(
                crate::fixture_loader::LoadedWorkspace::empty(None),
                crate::workspace::ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });
        let main_id = main.entity(cx).unwrap().entity_id();
        cx.update(|cx| note_pick_over(main_id, Some(route(None, "ops")), cx));
        for _ in 0..15 {
            let win = cx.add_window(|_, cx| {
                Ws::from_loaded(
                    crate::fixture_loader::LoadedWorkspace::empty(None),
                    crate::workspace::ConnectionMode::Connected,
                    opts.clone(),
                    cx,
                )
            });
            let wid = win.entity(cx).unwrap().entity_id();
            cx.update(|cx| note_pick_over(wid, Some(route(None, "ops")), cx));
            let _ = win.update(cx, |_, w, _| w.remove_window());
            cx.run_until_parked();
        }
        let count = cx.read(|cx| cx.try_global::<Picks>().map_or(0, |p| p.0.len()));
        assert_eq!(
            count, 1,
            "closed windows must be evicted from default_agent Picks"
        );
    }
}
