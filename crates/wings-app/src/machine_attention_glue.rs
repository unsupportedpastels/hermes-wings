//! Listens to the machines this window is not connected to for agents that wait for the user.
//!
//! Every machine that is listed as online gets one socket for the whole app, opened once and kept;
//! see `wings_protocol::remote_watch`. One over SSH is listened to after the user opened one of
//! its agents. While a machine is not heard nothing is known about its agents, and what it said
//! before is not shown any more.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, AppContext, BorrowAppContext, Context, Global, Task, Window};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use wings_protocol::core::elsewhere::Elsewhere;
use wings_protocol::remote_watch::{Heard, Tempo, Traffic, listen};
use wings_protocol::ssh_remote::is_ssh;
use wings_sidebar::fleet_state::FleetAction;
use wings_sidebar::model::{
    HostConnectionState, SidebarAction, decode_fleet_agent_target, encode_fleet_agent_target,
};

use super::{GAP, NO_PUSH_ROUND, refresh_windows, rooms};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge::native_notify::NativeNotifyRequest;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::live_client::sync::repair::REMOTE_BUSY_RECHECK;
use crate::workspace::WingsWorkspace;

type C<'a> = Context<'a, WingsWorkspace>;

const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_secs(300);

struct Watch {
    /// The agents last named to the listener.
    agents: Vec<String>,
    names: Option<UnboundedSender<Vec<String>>>,
    /// Kept between connections, so that a waiting time goes on.
    known: Elsewhere,
    failures: u32,
    retry_at: Instant,
    traffic: Traffic,
    _task: Option<Task<()>>,
}

/// One listener per machine, whatever the number of windows.
#[derive(Default)]
struct Watches(HashMap<String, Watch>);

impl Global for Watches {}

/// The machines to listen to, with their agents.
fn wanted(ws: &WingsWorkspace) -> HashMap<String, Vec<String>> {
    let sidebar = &ws.workspace.sidebar;
    let keys = sidebar.fleet.loaded_at.keys();
    let opened: HashSet<&str> = keys
        .filter_map(|key| Some(decode_fleet_agent_target(key)?.0))
        .collect();
    let groups = sidebar.fleet_groups.iter().filter(|g| {
        let store = ws.secondary.upstream();
        let entry = store.with_store(|s| s.get(&g.connection_id));
        g.status == HostConnectionState::Connected
            && !g.deferred
            && !g.agents.is_empty()
            && g.connection_id != ws.workspace.connection_id
            && entry.is_some_and(|e| !is_ssh(&e.url) || opened.contains(g.connection_id.as_str()))
    });
    groups
        .map(|g| {
            let agents = g.agents.iter().map(|a| {
                let target = a.target_profile.trim();
                if target.is_empty() {
                    &a.profile
                } else {
                    target
                }
                .to_owned()
            });
            (g.connection_id.clone(), agents.collect())
        })
        .collect()
}

/// Seconds until the next try: twice as long each time, a little different for every machine.
fn retry_after(machine: &str, failures: u32) -> Duration {
    let base = FIRST_RETRY
        .saturating_mul(1 << failures.min(5))
        .min(LAST_RETRY);
    let spread: u32 = machine.bytes().map(u32::from).sum::<u32>() + failures * 7;
    base + base / 4 * (spread % 16) / 16
}

/// Starts, feeds and ends the listeners. Costs a look at the listed machines otherwise.
pub(crate) fn tick(ws: &WingsWorkspace, now: Instant, cx: &mut C<'_>) {
    if ws.options.state_preset.is_some() {
        return;
    }
    let wanted = wanted(ws);
    cx.default_global::<Watches>();
    let gone: Vec<String> = cx.update_global::<Watches, _>(|all, _| {
        let gone = all.0.keys().filter(|id| !wanted.contains_key(*id));
        let gone: Vec<String> = gone.cloned().collect();
        for id in &gone {
            all.0.remove(id);
        }
        gone
    });
    for id in gone {
        hear(&id, None, cx);
    }
    for (machine, agents) in wanted {
        let due = cx.update_global::<Watches, _>(|all, _| {
            let Some(watch) = all.0.get_mut(&machine) else {
                return true;
            };
            if let Some(names) = &watch.names {
                if watch.agents != agents {
                    watch.agents.clone_from(&agents);
                    let _ = names.send(agents.clone());
                }
                return false;
            }
            now >= watch.retry_at
        });
        if due {
            start(ws, machine, agents, now, cx);
        }
    }
}

fn start(ws: &WingsWorkspace, machine: String, agents: Vec<String>, now: Instant, cx: &mut C<'_>) {
    let Some((entry, _, dir)) =
        fleet_machines::route(ws, &encode_fleet_agent_target(&machine, "default"))
    else {
        return;
    };
    let (names, named) = unbounded_channel();
    let _ = names.send(agents.clone());
    let (tell, mut told) = unbounded_channel::<Heard>();
    let id = machine.clone();
    let (known, failures) = cx.update_global::<Watches, _>(|all, _| {
        let old = all.0.remove(&machine);
        old.map_or((Elsewhere::default(), 0), |w| (w.known, w.failures))
    });
    let account = cx.background_executor().spawn(async move {
        let own = entry.profile.clone();
        fleet_machines::account_for(&entry, &own, dir.as_deref())
    });
    let task = App::spawn(cx, async move |cx| {
        let tempo = Tempo {
            gap: GAP,
            recheck: REMOTE_BUSY_RECHECK,
            round: NO_PUSH_ROUND,
        };
        let known = match account.await {
            Ok(conn) => {
                let listening = cx.background_spawn(listen(conn, known, named, tempo, move |h| {
                    let _ = tell.send(h);
                }));
                while let Some(heard) = told.recv().await {
                    cx.update(|cx| {
                        cx.update_global::<Watches, _>(|all, _| {
                            if let Some(watch) = all.0.get_mut(&id) {
                                (watch.failures, watch.traffic) = (0, heard.traffic);
                            }
                        });
                        hear(&id, Some(heard), cx);
                    });
                }
                listening.await.0
            }
            Err(_) => known,
        };
        cx.update(|cx| {
            let started = Instant::now();
            cx.update_global::<Watches, _>(|all, _| {
                if let Some(watch) = all.0.get_mut(&id) {
                    watch.names = None;
                    watch.known = known;
                    watch.retry_at = started + retry_after(&id, watch.failures);
                    watch.failures += 1;
                }
            });
            hear(&id, None, cx);
        });
    });
    let watch = Watch {
        agents,
        names: Some(names),
        known: Elsewhere::default(),
        failures,
        retry_at: now,
        traffic: Traffic::default(),
        _task: Some(task),
    };
    cx.update_global::<Watches, _>(|all, _| all.0.insert(machine, watch));
}

fn hear(machine: &str, heard: Option<Heard>, cx: &mut App) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let said = heard.map(|h| h.signals);
    if cx.update_global::<Pcg, _>(|g, _| g.0.hear_machine(machine, said)) {
        refresh_windows(cx);
    }
}

/// The agent on another machine that a notification of Wings itself names. Its key holds a
/// control character, which a name from a web page may not.
pub(crate) fn own_key(req: &NativeNotifyRequest) -> Option<String> {
    let key = req.profile.as_deref().filter(|_| !req.from_webview)?;
    decode_fleet_agent_target(key).map(|_| key.to_owned())
}

/// Opens what a notification of Wings itself is about: a chat of an agent on another machine, or
/// a group chat. Returns `false` for any other chat.
pub(crate) fn open_own(
    ws: &mut WingsWorkspace,
    agent: Option<&str>,
    id: Option<&str>,
    w: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    let Some(id) = id else {
        return false;
    };
    if let Some(room) = id.strip_prefix(rooms::ID_PREFIX) {
        rooms::open(ws, room, w, cx);
        return true;
    }
    let Some(agent) = agent.filter(|a| decode_fleet_agent_target(a).is_some()) else {
        return false;
    };
    let open = FleetAction::OpenChat {
        agent: agent.to_owned(),
        session: id.to_owned(),
    };
    ws.handle_sidebar_action(SidebarAction::Fleet(open), w, cx);
    true
}

/// Requests and bytes of the listener on `machine`, on its present connection.
#[cfg(test)]
fn traffic(machine: &str, cx: &App) -> Traffic {
    cx.global::<Watches>().0[machine].traffic
}

#[cfg(test)]
#[path = "machine_attention_glue_tests.rs"]
mod tests;
