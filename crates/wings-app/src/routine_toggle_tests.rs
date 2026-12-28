//! Routine title normalization, per-job profile tracking, and pending-toggle
//! deduplication for [`WingsWorkspace`] Overview routine switches.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{App, AsyncApp, BorrowAppContext, Context, Global, Window};
use serde_json::Value;
use wings_overview::model::{PendingRoutine, RoutineScope};
use wings_protocol::core::Client;
use wings_protocol::credentials::normalize_base_url;
use wings_protocol::remote_owner;
use wings_shell::model::ToastTone;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_client::sync::{self, routine};
use crate::live_rest::toggle_routine;
use crate::workspace::{ConnectionMode, WingsWorkspace};

const MAX_RECORDED_PROFILES: usize = 2048;
const MAX_PENDING_TOGGLES: usize = 256;

type ProfileKey = (String, String, String);

/// Strips a leading `[bot:<name>]` namespace prefix (`routine-model.ts:171-177`),
/// matching `/^\[bot:[a-z0-9][a-z0-9_-]*\]\s*/i` and falling back to `raw` when
/// stripping would leave an empty title.
pub(crate) fn strip_bot_namespace(raw: &str) -> &str {
    let Some(rest) = raw
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("[bot:"))
        .map(|_| &raw[5..])
    else {
        return raw;
    };
    let Some(close) = rest.find(']') else {
        return raw;
    };
    let tag = &rest[..close];
    let valid = tag
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if !valid {
        return raw;
    }
    let after = rest[close + 1..].trim();
    if after.is_empty() { raw } else { after }
}

fn routine_profiles() -> &'static Mutex<HashMap<ProfileKey, String>> {
    static MAP: OnceLock<Mutex<HashMap<ProfileKey, String>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Records per-job `profile` fields from a `GET /api/cron/jobs` response for
/// `(conn_url, list_profile)`, replacing any earlier snapshot for that slice.
pub(crate) fn record_routine_profiles(conn_url: &str, list_profile: &str, jobs: &[Value]) {
    let base = normalize_base_url(conn_url);
    let scope = list_profile.trim().to_owned();
    let entries = job_profiles(jobs)
        .take(MAX_RECORDED_PROFILES)
        .collect::<Vec<_>>();
    let mut guard = routine_profiles().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(u, p, _), _| !(u == &base && p == &scope));
    if guard.len().saturating_add(entries.len()) > MAX_RECORDED_PROFILES {
        guard.clear();
    }
    for (id, prof) in entries {
        guard.insert((base.clone(), scope.clone(), id), prof);
    }
}

pub(crate) fn job_profiles(jobs: &[Value]) -> impl Iterator<Item = (String, String)> {
    jobs.iter().filter_map(|e| {
        let id = e["id"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
        let prof = e["profile"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some((id.to_owned(), prof.to_owned()))
    })
}

/// Resolves a routine's owning `job.profile`, falling back to `active_profile`.
pub(crate) fn resolve_routine_profile(
    conn_url: &str,
    list_profile: &str,
    job_id: &str,
    active_profile: &str,
) -> String {
    let key = (
        normalize_base_url(conn_url),
        list_profile.trim().to_owned(),
        job_id.to_owned(),
    );
    routine_profiles()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_else(|| active_profile.to_owned())
}

#[derive(Default)]
struct PendingRoutineToggles(HashMap<PendingKey, PendingRoutine>);
impl Global for PendingRoutineToggles {}

// The entity and generation identify the *receipt*, not the shared job. Two
// windows viewing the same list may have unrelated local generation counters.
#[derive(Clone, PartialEq, Eq, Hash)]
struct PendingKey {
    origin: gpui::EntityId,
    generation: u64,
    home: Option<sync::ConnKey>,
    owner: Option<routine::Owner>,
    target: String,
    id: String,
}

fn acquire_pending(key: &PendingKey, row: PendingRoutine, cx: &mut App) -> bool {
    cx.update_default_global::<PendingRoutineToggles, _>(|pending, _| {
        pending
            .0
            .retain(|p, _| p.origin != key.origin || p.generation == key.generation);
        if pending.0.len() >= MAX_PENDING_TOGGLES
            || pending.0.keys().any(|p| {
                p.home == key.home
                    && p.owner == key.owner
                    && p.target == key.target
                    && p.id == key.id
            })
        {
            return false;
        }
        pending.0.insert(key.clone(), row);
        true
    })
}

pub(crate) fn pending_for(home: &sync::ConnKey, cx: &App) -> Arc<[PendingRoutine]> {
    cx.try_global::<PendingRoutineToggles>()
        .into_iter()
        .flat_map(|pending| pending.0.iter())
        .filter(|(key, _)| key.home.as_ref() == Some(home))
        .map(|(_, row)| row.clone())
        .collect()
}

fn publish_pending(home: &sync::ConnKey, origin: gpui::AnyWindowHandle, cx: &mut App) {
    let rows = pending_for(home, cx);
    routine::share_pending(home, &rows, cx);
    for h in cx.windows() {
        if h == origin {
            continue;
        }
        let Some(win) = h.downcast::<WingsWorkspace>() else {
            continue;
        };
        let _ = win.update(cx, |ws, _, cx| {
            if !ws.is_live_mode() || sync::conn_key(ws, cx).as_ref() != Some(home) {
                return;
            }
            install_pending(ws, &rows);
            bind_pending(
                &cx.global::<ProtocolClientGlobal>().0,
                &ws.live,
                &mut ws.workspace,
            );
            cx.notify();
        });
    }
}

pub(crate) fn install_pending(ws: &mut WingsWorkspace, rows: &[PendingRoutine]) {
    let local = &mut ws.workspace.overview.pending_routines;
    local.clear();
    local.extend(rows.iter().cloned().map(|mut row| {
        row.generation = ws.live.connection_generation;
        row
    }));
}

fn release_pending(key: &PendingKey, cx: &mut App) -> bool {
    cx.update_global::<PendingRoutineToggles, _>(|pending, _| pending.0.remove(key).is_some())
}

fn revision(ws: &WingsWorkspace, profile: &str) -> Option<u64> {
    ws.workspace
        .overview
        .routine_sources
        .get(profile)
        .map(|s| s.revision)
}

fn same_source(ws: &WingsWorkspace, profile: &str, owner: Option<&routine::Owner>) -> bool {
    owner.is_none_or(|o| {
        ws.workspace
            .overview
            .routine_sources
            .get(profile)
            .is_some_and(|s| o.owns(s))
    })
}

fn apply_routine_enabled(
    ws: &mut WingsWorkspace,
    list_prof: &str,
    target_prof: &str,
    id: &str,
    enabled: bool,
    owner: Option<&routine::Owner>,
) {
    ws.set_routine_enabled(list_prof, id, enabled);
    if target_prof != list_prof && same_source(ws, target_prof, owner) {
        ws.set_routine_enabled(target_prof, id, enabled);
    }
}

fn bind_pending(client: &Client, live: &LiveState, ws: &mut LoadedWorkspace) {
    let profile = &ws.active_profile;
    let source = ws.overview.routine_sources.get(profile);
    for pending in &mut ws.overview.pending_routines {
        pending.visible = pending.generation == live.connection_generation
            && match (&pending.source, source) {
                (Some(old), Some(now))
                    if old.address == now.address && old.identity == now.identity =>
                {
                    routine::targets(now, profile, &pending.id, &pending.target)
                }
                (None, None) if !remote_owner::is_remote(profile) => {
                    resolve_routine_profile(
                        client.gateway_url().unwrap_or_default(),
                        profile,
                        &pending.id,
                        profile,
                    ) == pending.target
                }
                _ => false,
            };
    }
}

/// Bind after the home sidebar pass has restored the displayed slot, even on cache hits.
pub(crate) fn bind_scope(client: &Client, live: &LiveState, ws: &mut LoadedWorkspace) {
    let tab = client
        .tabs
        .get(client.selected)
        .map(|t| (t.view_id, t.binding));
    let source = ws.overview.routine_sources.get(&ws.active_profile);
    if remote_owner::is_remote(&ws.active_profile)
        && !ws.overview.routines.is_empty()
        && source.is_none_or(|s| !routine::displayed(client, &ws.active_profile, s))
    {
        ws.overview.routines.clear();
    }
    let revision = source.map_or(0, |s| s.revision);
    bind_pending(client, live, ws);
    let scope = &mut ws.overview.routine_scope;
    if scope.as_ref().is_some_and(|s| {
        s.connection == ws.connection_id
            && s.profile == ws.active_profile
            && s.generation == live.connection_generation
            && s.revision == revision
            && s.tab == tab
    }) {
        return;
    }
    *scope = Some(
        RoutineScope {
            connection: ws.connection_id.clone(),
            profile: ws.active_profile.clone(),
            generation: live.connection_generation,
            revision,
            tab,
        }
        .into(),
    );
}

pub(super) fn current(
    ws: &WingsWorkspace,
    scope: &RoutineScope,
    id: &str,
    enabled: bool,
    cx: &App,
) -> bool {
    let pane = &ws.workspace.overview;
    if pane.routine_scope.as_deref() != Some(scope)
        || scope.generation != ws.live.connection_generation
        || scope.connection != ws.workspace.connection_id
        || scope.profile != ws.workspace.active_profile
        || ws.group_chats.active_room.is_some()
        || !pane
            .routines
            .iter()
            .any(|r| r.id == id && r.enabled == enabled)
    {
        return false;
    }
    // A second window can own the globally selected tab. Check this window's displayed view.
    let Some(g) = cx.try_global::<ProtocolClientGlobal>() else {
        return false;
    };
    let client = &g.0;
    let tab = if ws.live.multi_window_pinned {
        client
            .tabs
            .iter()
            .find(|t| Some(t.view_id) == scope.tab.map(|v| v.0))
    } else {
        client.tabs.get(client.selected)
    };
    tab.map(|t| (t.view_id, t.binding)) == scope.tab
        && tab.is_none_or(|t| crate::workspace_mutations::norm_profile(&t.profile) == scope.profile)
}

pub(super) fn toggle_overview_routine(
    ws: &mut WingsWorkspace,
    id: String,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let rs = &ws.workspace.overview.routines;
    let Some(cur) = rs.iter().find(|r| r.id == id).map(|r| r.enabled) else {
        return;
    };
    let (enable, list_prof) = (!cur, ws.workspace.active_profile.clone());
    let title = "Routine update failed";
    if !ws.is_live_mode() {
        ws.set_routine_enabled(&list_prof, &id, enable);
        return cx.notify();
    }
    let online = ws.connection_mode == ConnectionMode::Connected;
    let http = online.then(|| ws.secondary.upstream().http_client());
    let Some(Some(http)) = http else {
        let m = [
            "Connect to a gateway to update routines.",
            "Gateway HTTP client is not ready.",
        ][usize::from(online)];
        ws.push_toast(title, Some(m.into()), ToastTone::Warning);
        return cx.notify();
    };
    // A job's profile is a wire name, never a machine selector. Pin the HTTP client to
    // the displayed slot before spawning the worker, and keep the cache key qualified.
    if ws.workspace.overview.routine_scope.is_some()
        && let Some(url) = cx
            .try_global::<ProtocolClientGlobal>()
            .and_then(|g| g.0.gateway_url())
        && normalize_base_url(url) != normalize_base_url(&http.connection().url)
    {
        return;
    }
    let pane = &ws.workspace.overview;
    let scope = pane.routine_scope.as_deref();
    let view = scope.and_then(|s| s.tab).map(|(view, _)| view);
    let Some(list) = routine::ListClient::resolve(ws, &http, &list_prof, view, cx) else {
        return;
    };
    let owner = list.owner.clone();
    let (target, target_prof) = if let Some((machine, wire)) = remote_owner::decode(&list_prof) {
        let Some(source) = pane.routine_sources.get(&list_prof).filter(|s| {
            view.is_some()
                && scope.is_some_and(|scope| scope.revision == s.revision)
                && owner.as_ref().is_some_and(|o| o.owns(s))
        }) else {
            return;
        };
        let target = source.profiles.get(&id).map_or(wire, String::as_str);
        (target.to_owned(), remote_owner::encode(machine, target))
    } else if let Some(source) = pane.routine_sources.get(&list_prof) {
        if !routine::Owner::of(http.connection()).owns(source)
            || scope.is_none_or(|s| s.revision != source.revision)
        {
            return;
        }
        let target = source.profiles.get(&id).unwrap_or(&list_prof).clone();
        (target.clone(), target)
    } else {
        let target = resolve_routine_profile(&http.connection().url, &list_prof, &id, &list_prof);
        (target.clone(), target)
    };
    if remote_owner::is_remote(&target) {
        return;
    }
    let gen_id = ws.live.connection_generation;
    let home = sync::conn_key(ws, cx);
    let list_revision = revision(ws, &list_prof);
    let target_revision = revision(ws, &target_prof);
    let key = PendingKey {
        origin: cx.entity_id(),
        generation: gen_id,
        home: home.clone(),
        owner: owner.clone(),
        target: target_prof.clone(),
        id: id.clone(),
    };
    let row = PendingRoutine {
        generation: gen_id,
        target: target_prof.clone(),
        id: id.clone(),
        source: pane.routine_sources.get(&list_prof).cloned(),
        visible: true,
    };
    if !acquire_pending(&key, row.clone(), cx) {
        return;
    }
    // A shared list is authoritative, even during a POST or a failed refresh.
    // Preserve the immediate local toggle for stand-alone rows without a list.
    let listed = routine::listed(home.as_ref(), &list_prof, cx);
    if !listed {
        apply_routine_enabled(ws, &list_prof, &target_prof, &id, enable, owner.as_ref());
    }
    let (bp, bid) = (target, id.clone());
    let (tx, rx) = async_channel::bounded(1);
    let http = list.http.clone();
    let remote = owner
        .clone()
        .map(|o| (o, ws.secondary.upstream().clone(), list_prof.clone()));
    let job = move || {
        if let Some((owner, upstream, profile)) = remote
            && !owner.current(&upstream, &profile)
        {
            return;
        }
        _ = tx.send_blocking(toggle_routine(&http, &bp, &bid, enable));
    };
    let b = std::thread::Builder::new().name("wings-routine-toggle".into());
    if b.spawn(job).is_err() {
        release_pending(&key, cx);
        if !listed {
            apply_routine_enabled(ws, &list_prof, &target_prof, &id, cur, owner.as_ref());
        }
        let m = Some("Could not start routine update worker.".into());
        ws.push_toast(title, m, ToastTone::Warning);
        return cx.notify();
    }
    let key_source = row.source.clone();
    let local = &mut ws.workspace.overview.pending_routines;
    local.retain(|p| p.generation == gen_id);
    local.push(row);
    let origin = w.window_handle();
    if let Some(home) = home.as_ref() {
        publish_pending(home, origin, cx);
    }
    cx.spawn_in(w, async move |weak, cx| {
        let outcome = rx.recv().await;
        let mut confirmation = None;
        let _ = list.deliver(&weak, gen_id, home.as_ref(), cx, |ws, w, cx, valid| {
            if !valid || (cx.entity_id() != key.origin && !matches!(outcome, Ok(Ok(())))) {
                return;
            }
            let err = match outcome {
                Ok(Ok(())) => {
                    confirmation = list.confirm_after_write(&target_prof, &id, ws, w, cx);
                    return;
                }
                Ok(Err(err)) => err,
                Err(_) => "Routine update worker exited unexpectedly.".to_owned(),
            };
            // A newer authoritative list can have the same id with a different job owner.
            if !listed
                && target_prof != list_prof
                && same_source(ws, &target_prof, owner.as_ref())
                && target_revision == revision(ws, &target_prof)
            {
                ws.set_routine_enabled(&target_prof, &id, cur);
            }
            if list_revision == revision(ws, &list_prof) {
                ws.finish_routine_err(gen_id, (&list_prof, &id, cur), &err, cx);
            }
        });
        if let Some(done) = confirmation {
            let _ = done.await;
        }
        // Release the app-wide slot even if the originating window closed.
        AsyncApp::update(cx, |app| {
            if !release_pending(&key, app) {
                return;
            }
            if let Some(home) = home.as_ref() {
                publish_pending(home, origin, app);
            }
            let _ = weak.update(app, |ws, cx| {
                ws.workspace.overview.pending_routines.retain(|p| {
                    p.generation != gen_id
                        || p.target != target_prof
                        || p.id != id
                        || p.source != key_source
                });
                cx.notify();
            });
        });
    })
    .detach();
    cx.notify();
}

#[cfg(test)]
#[path = "routine_owner_tests.rs"]
mod routine_owner;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{ProtocolClientGlobal, register_globals};
    use crate::live_rest::{fetch_routines, parse_routines};
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::VisualTestContext;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_overview::model::OverviewAction;
    use wings_protocol::api::Connection;
    use wings_protocol::core::{Client, Phase};
    use wings_protocol::credentials::{
        CredentialStore, NativeTokenSet, StoredRecord, runtime_oauth, sync_runtime_record,
    };
    use wings_protocol::http_proxy::HttpProxyClient;
    use wings_webview::embed::CHROME_HIDING_CSS;

    pub(super) fn wait_until(
        vcx: &mut VisualTestContext,
        mut pred: impl FnMut(&mut VisualTestContext) -> bool,
    ) {
        for _ in 0..3_000 {
            vcx.run_until_parked();
            if pred(vcx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for routine toggle outcome");
    }

    pub(super) fn write_http(stream: &mut impl Write, status: &str, body: &str) {
        let reply = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).expect("write response");
    }

    #[test]
    fn strip_bot_namespace_matches_desktop_contract() {
        install_test_guards();
        for (raw, want) in [
            ("[bot:Hermes] Daily check", "Daily check"),
            ("[BOT:ops-bot_2]   Sync inbox  ", "Sync inbox"),
            ("[bot:a1]Compact", "Compact"),
            ("[bot:] x", "[bot:] x"),
            ("[bot:-bad] x", "[bot:-bad] x"),
            ("[bot:a b] x", "[bot:a b] x"),
            ("[bot:Hermes]", "[bot:Hermes]"),
            ("[bot:Hermes]   ", "[bot:Hermes]   "),
            ("plain", "plain"),
            ("keep [bot:Hermes] mid", "keep [bot:Hermes] mid"),
            ("[bot:unclosed", "[bot:unclosed"),
        ] {
            assert_eq!(strip_bot_namespace(raw), want, "raw={raw:?}");
        }
        let rows = parse_routines(&json!({
            "jobs": [
                {"id": "r1", "name": "[bot:Hermes] Daily check"},
                {"id": "r2", "name": "[bot:] x"},
                {"id": "r3", "name": "plain"},
                {"id": "r4", "name": "[bot:Hermes]"}
            ]
        }));
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Daily check", "[bot:] x", "plain", "[bot:Hermes]"]);
    }

    #[gpui::test]
    fn toggle_routine_uses_job_profile_dedupes_inflight_and_refreshes(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("local addr"));
        let (first_seen_tx, first_seen_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let list_body = json!({
            "jobs": [
                {"id": "r-owned", "name": "[bot:Atlas] Check", "profile": "atlas", "enabled": false},
                {"id": "r-fallback", "name": "Local check", "profile": "  ", "enabled": false}
            ]
        })
        .to_string();
        let server = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for step in 0..3 {
                let (mut stream, mut buf) = (listener.accept().expect("accept").0, [0u8; 1024]);
                let n = stream.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                lines.push(line);
                if step == 0 {
                    write_http(&mut stream, "200 OK", &list_body);
                } else if step == 1 {
                    first_seen_tx.send(()).expect("signal first toggle");
                    release_rx.recv().expect("wait release");
                    write_http(&mut stream, "200 OK", "{}");
                } else {
                    write_http(&mut stream, "200 OK", "{}");
                }
            }
            lines
        });

        let client_http = HttpProxyClient::new(Connection {
            url: url.clone(),
            ..Default::default()
        })
        .expect("proxy client");
        let fetched = fetch_routines(&client_http, "default").expect("fetch routines");
        assert_eq!(fetched[0].name, "Check");
        assert_eq!(fetched[1].name, "Local check");

        let (wire_tx, _wire_rx) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(wire_tx);
            client.phase = Phase::Online;
            cx.set_global(ProtocolClientGlobal(client));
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
        vcx.background_executor.allow_parking();

        win.update(&mut vcx, |ws, w, cx| {
            ws.secondary.upstream().set_connection(Some(Connection {
                url,
                ..Default::default()
            }));
            ws.workspace.active_profile = "default".into();
            ws.workspace.overview.routines = fetched.clone();
            ws.live.cached_routines.insert("default".into(), fetched);
            ws.handle_overview_action(OverviewAction::ToggleRoutine("r-owned".into()), w, cx);
            // Duplicate click while first request is still in flight must be ignored.
            ws.handle_overview_action(OverviewAction::ToggleRoutine("r-owned".into()), w, cx);
            assert!(ws.workspace.overview.routines[0].enabled);
            assert_eq!(cx.global::<PendingRoutineToggles>().0.len(), 1);
        })
        .expect("dispatch toggle");

        first_seen_rx.recv().expect("first toggle reached server");
        release_tx.send(()).expect("release first toggle");
        wait_until(&mut vcx, |vcx| {
            win.read_with(vcx, |ws, cx| {
                ws.live.projects_fetch_seq.get("default").copied() == Some(1)
                    && cx.global::<PendingRoutineToggles>().0.is_empty()
            })
            .expect("read seq")
        });

        vcx.update(|_, cx| crate::live_client::sync::clear_flights(cx));
        // After completion, toggling the fallback routine hits `active_profile`.
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_overview_action(OverviewAction::ToggleRoutine("r-fallback".into()), w, cx);
        })
        .expect("dispatch fallback toggle");
        wait_until(&mut vcx, |vcx| {
            win.read_with(vcx, |ws, _| {
                ws.live.projects_fetch_seq.get("default").copied() == Some(2)
            })
            .expect("read seq 2")
        });

        let reqs = server.join().expect("join server");
        assert!(reqs[0].starts_with("GET /api/cron/jobs?profile=default "));
        assert_eq!(
            reqs[1],
            "POST /api/cron/jobs/r-owned/resume?profile=atlas HTTP/1.1"
        );
        assert_eq!(
            reqs[2],
            "POST /api/cron/jobs/r-fallback/resume?profile=default HTTP/1.1"
        );
    }

    #[test]
    fn chrome_hiding_css_hides_portal_compact_nav_toggle() {
        install_test_guards();
        let hide = CHROME_HIDING_CSS
            .split("{display:none!important;}")
            .next()
            .and_then(|h| h.rsplit('}').next())
            .expect("display:none rule");
        let selectors: Vec<&str> = hide.split(',').collect();
        assert!(selectors.contains(&"[data-slot=\"portal-compact-nav-toggle\"]"));
    }

    #[test]
    fn ephemeral_clear_url_removes_runtime_oauth_without_disk_dir() {
        install_test_guards();
        let base = "https://routine-clear-check.example.test";
        sync_runtime_record(
            base,
            &StoredRecord {
                oauth: Some(NativeTokenSet {
                    access_token: "acc-temp-check".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        assert!(runtime_oauth(base).is_some());
        CredentialStore::ephemeral()
            .clear_url(base)
            .expect("clear runtime record via ephemeral store");
        assert!(runtime_oauth(base).is_none());
    }
}
