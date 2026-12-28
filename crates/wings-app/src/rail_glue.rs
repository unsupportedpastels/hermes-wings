//! The left rail's part of the app: a drag that loses the window, and the update entry.
//!
//! An update is asked about once per connection and then daily, as in `store/updates.ts`; the
//! gateway answers from its own daily check. Another machine is asked only while it is listed
//! open and online, at most once a day. The question waits until the chats have loaded.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Global, Window};
use serde_json::Value;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::{NavDestination, RailAction, ShellAction, UpdatePhase};
use wings_sidebar::model::HostConnectionState;

use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::live_client::sync::{
    ConnKey, begin_shared_flight, conn_key, fan_out_siblings, finish_shared_flight,
};
use crate::live_rest_ext::{RestTarget, check_hermes_update};
use crate::secondary::GATEWAY_SETTINGS_ROUTE;
use crate::workspace::WingsWorkspace;

type C<'a> = Context<'a, WingsWorkspace>;

const FLIGHT: &str = "update-check";
/// Long enough for the first screen to be done with the connection.
const WAIT: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What every window knows about waiting updates.
#[derive(Default)]
struct Updates {
    /// The connected gateway's answer, and when it came.
    own: Option<(ConnKey, Instant, bool)>,
    /// Other machines by address; `None` while asking or without an answer.
    machines: HashMap<String, (Instant, Option<bool>)>,
    /// When a window last set out to ask. It may have closed before it did.
    pending: Option<Instant>,
}
impl Global for Updates {}

/// Whether `reply` says an update waits that can be installed from here (`mapBackendCheck`).
/// `other` machines leave out a step back to an older release, as main's list does.
fn waits(reply: &Value, other: bool) -> bool {
    let behind = &reply["behind"];
    reply["can_apply"] == true
        && !behind.is_null()
        && (behind.as_i64().is_some_and(|n| n > 0) || reply["update_available"] == true)
        && !(other && (reply["rollback_to"].is_string() || reply["held"].is_string()))
}

fn ask(client: HttpProxyClient) -> Result<Value, String> {
    let target = RestTarget::for_client(client);
    check_hermes_update(&target, false).map_err(|_| String::new())
}

/// Ends a drag of the rail when the window loses the keyboard, as main does on blur.
pub(crate) fn on_deactivate(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    if ws.shell.rail.drag.is_some() {
        ws.handle_shell_action(ShellAction::Rail(RailAction::Release), w, cx);
    }
}

/// Shows what is known, and asks for what is not.
pub(crate) fn sync(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    if !ws.is_live_mode() || ws.options.state_preset.is_some() {
        return;
    }
    // Folded, offline or gone: asked again when it is back, it may have updated meanwhile.
    let listed: HashSet<String> = open_machine_list(ws).into_iter().map(|(_, a)| a).collect();
    if cx
        .try_global::<Updates>()
        .is_some_and(|g| g.machines.keys().any(|a| !listed.contains(a)))
    {
        cx.update_global::<Updates, _>(|g, _| g.machines.retain(|a, _| listed.contains(a)));
    }
    show(ws, cx);
    if !is_due(ws, cx) {
        return;
    }
    cx.update_default_global::<Updates, _>(|g, _| g.pending = Some(Instant::now()));
    cx.spawn_in(w, async move |weak, cx| {
        cx.background_executor().timer(WAIT).await;
        let _ = weak.update_in(cx, |ws, w, cx| {
            cx.update_default_global::<Updates, _>(|g, _| g.pending = None);
            if ws.is_live_mode() {
                ask_own(ws, w, cx);
                ask_machines(ws, w, cx);
            }
        });
    })
    .detach();
}

/// Whether something is unanswered and no window is about to ask.
fn is_due(ws: &WingsWorkspace, cx: &App) -> bool {
    let known = cx.try_global::<Updates>();
    let asking = known
        .and_then(|g| g.pending)
        .is_some_and(|at| at.elapsed() < WAIT * 2);
    if asking {
        return false;
    }
    let key = conn_key(ws, cx);
    let own = known
        .and_then(|g| g.own.as_ref())
        .is_some_and(|(of, at, _)| Some(of) == key.as_ref() && at.elapsed() < DAY);
    let machine = |(_, address): &(String, String)| {
        known
            .and_then(|g| g.machines.get(address))
            .is_some_and(|(at, _)| at.elapsed() < DAY)
    };
    (!own && asks_own(ws)) || !open_machine_list(ws).iter().all(machine)
}

/// Hermes Cloud updates its own agents.
fn asks_own(ws: &WingsWorkspace) -> bool {
    let id = &ws.workspace.connection_id;
    !ws.workspace.sidebar.is_cloud_connection(id) && ws.secondary.upstream().http_client().is_some()
}

fn show(ws: &mut WingsWorkspace, cx: &App) {
    let key = conn_key(ws, cx);
    let known = cx.try_global::<Updates>();
    let own = known
        .and_then(|g| g.own.as_ref())
        .is_some_and(|(of, _, waits)| *waits && Some(of) == key.as_ref());
    let mut machines = Vec::new();
    if let Some(known) = known.filter(|_| !own) {
        for (label, address) in open_machine_list(ws) {
            let answer = known.machines.get(&address).and_then(|(_, answer)| *answer);
            if answer == Some(true) {
                machines.push(label);
            }
        }
    }
    let any = own || !machines.is_empty();
    ws.shell.update_phase = any.then_some(UpdatePhase::Available);
    ws.shell.update_machines = machines;
}

/// `(name, address)` of the other machines that are open, online and update themselves.
fn open_machine_list(ws: &WingsWorkspace) -> Vec<(String, String)> {
    let sidebar = &ws.workspace.sidebar;
    let active = ws.workspace.connection_id.trim();
    sidebar
        .fleet_groups
        .iter()
        .filter(|g| {
            g.connection_id != active
                && g.status == HostConnectionState::Connected
                && !g.deferred
                && sidebar.fleet.is_open(&g.connection_id)
                && !sidebar.is_cloud_connection(&g.connection_id)
        })
        .filter_map(|g| {
            let store = ws.secondary.upstream();
            let entry = store.with_store(|s| s.get(&g.connection_id))?;
            Some((g.label.clone(), format!("{} {}", entry.id, entry.url)))
        })
        .collect()
}

fn ask_own(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    let client = ws.secondary.upstream().http_client();
    let Some(client) = client.filter(|_| asks_own(ws)) else {
        return;
    };
    let old = cx
        .try_global::<Updates>()
        .and_then(|g| g.own.as_ref())
        .is_some_and(|(_, at, _)| at.elapsed() >= DAY);
    let Some((key, token)) = begin_shared_flight(ws, FLIGHT, old, cx) else {
        return;
    };
    let read = cx.background_executor().spawn(async move { ask(client) });
    cx.spawn_in(w, async move |weak, cx| {
        let reply = read.await;
        let _ = weak.update_in(cx, |ws, w, cx| {
            // A check that failed is asked again on the next connection.
            let done = finish_shared_flight(&key, FLIGHT, token, true, cx);
            if done.current {
                let waits = reply.is_ok_and(|r| waits(&r, false));
                cx.update_default_global::<Updates, _>(|g, _| {
                    g.own = Some((key.clone(), Instant::now(), waits));
                });
                publish(ws, w, cx);
            }
        });
    })
    .detach();
}

fn ask_machines(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    let listed: HashSet<String> = open_machine_list(ws).into_iter().map(|(_, a)| a).collect();
    let due: Vec<String> = cx.update_default_global::<Updates, _>(|g, _| {
        let due = |a: &&String| g.machines.get(*a).is_none_or(|(at, _)| at.elapsed() >= DAY);
        let due: Vec<String> = listed.iter().filter(due).cloned().collect();
        for address in &due {
            let known = g.machines.get(address).and_then(|(_, answer)| *answer);
            g.machines.insert(address.clone(), (Instant::now(), known));
        }
        due
    });
    for address in due {
        let id = address.split(' ').next().unwrap_or_default().to_owned();
        let store = ws.secondary.upstream();
        let (dir, entry) =
            store.with_store(|s| (s.dir().map(std::path::PathBuf::from), s.get(&id)));
        let Some(entry) = entry else {
            continue;
        };
        let read = cx.background_executor().spawn(async move {
            let profile = entry.profile.clone();
            fleet_machines::client_for(&entry, &profile, dir.as_deref()).and_then(ask)
        });
        cx.spawn_in(w, async move |weak, cx| {
            let reply = read.await;
            let _ = weak.update_in(cx, |ws, w, cx| {
                let answer = reply.ok().map(|r| waits(&r, true));
                cx.update_default_global::<Updates, _>(|g, _| {
                    if let Some(known) = g.machines.get_mut(&address) {
                        known.1 = answer.or(known.1);
                    }
                });
                publish(ws, w, cx);
            });
        })
        .detach();
    }
}

fn publish(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    show(ws, cx);
    cx.notify();
    if let Some(key) = conn_key(ws, cx) {
        fan_out_siblings(w.window_handle(), &key, cx, |_| true);
    }
}

/// Opens the list of machines when the waiting update is another machine's.
/// `false` when `to` is anything else.
pub(crate) fn open_machines(
    ws: &mut WingsWorkspace,
    to: NavDestination,
    w: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    if to != NavDestination::Updates || ws.shell.update_machines.is_empty() {
        return false;
    }
    ws.open_settings_route(GATEWAY_SETTINGS_ROUTE, w, cx);
    true
}

#[cfg(test)]
#[path = "rail_glue_tests.rs"]
mod tests;
