//! Bot Mode settings of agents on other machines, read and written on each machine's own connection.
//!
//! A machine is read when it first shows as open and online, then again only when its agents are
//! listed anew and five minutes have passed. One over SSH is read once the user has opened one of
//! its agents. A change shows at once, goes to that machine, and is taken back if it is not kept.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::{Duration, Instant};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_protocol::core::bot_meta::{BotMeta, BotMetaPatch};
use wings_protocol::remote_rpc::{read_bot_metas, save_bot_meta};
use wings_protocol::ssh_remote::is_ssh;
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::model::{
    HostConnectionState, decode_fleet_agent_target, encode_fleet_agent_target,
};

use super::project;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::remote_chats;
use crate::upstream::connection_store::SavedConnection;
use crate::workspace::WingsWorkspace;

type C<'a> = Context<'a, WingsWorkspace>;
type Answer = Pin<Box<dyn Future<Output = Result<Value, String>>>>;

const FRESH: Duration = Duration::from_secs(300);

/// What other machines said about their agents, by card key. Outlives a switch of machine.
#[derive(Default)]
pub(crate) struct RemoteMetas {
    /// As shown, with changes still on their way.
    shown: HashMap<String, BotMeta>,
    /// As the machine last said, for agents with a change on its way.
    confirmed: HashMap<String, BotMeta>,
    queued: HashMap<String, BotMetaPatch>,
    read_at: HashMap<String, Instant>,
    reading: HashSet<String>,
}

impl RemoteMetas {
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &BotMeta)> {
        self.shown.iter()
    }

    pub(crate) fn recent_chat(&self, key: &str) -> Option<String> {
        self.shown.get(key)?.recent_chat.clone()
    }
}

/// Machines whose settings are due.
fn due(ws: &WingsWorkspace, now: Instant) -> Vec<String> {
    let remote = &ws.live.agent_meta.remote;
    let sidebar = &ws.workspace.sidebar;
    let listed = ws.live.fleet_roster_fetched_at;
    let stale = |id: &String| match remote.read_at.get(id) {
        None => true,
        Some(at) => now.saturating_duration_since(*at) >= FRESH && listed.is_some_and(|l| l > *at),
    };
    let opened = |id: &str| {
        let keys = sidebar.fleet.loaded_at.keys();
        let mut machines = keys.filter_map(|key| decode_fleet_agent_target(key));
        machines.any(|(machine, _)| machine == id)
    };
    let groups = sidebar.fleet_groups.iter();
    let ready = groups.filter(|g| {
        g.status == HostConnectionState::Connected
            && !g.deferred
            && !g.agents.is_empty()
            && g.connection_id != ws.workspace.connection_id
            && sidebar.fleet.is_open(&g.connection_id)
    });
    let ids = ready.map(|g| g.connection_id.clone());
    ids.filter(|id| !remote.reading.contains(id) && stale(id))
        .filter(|id| {
            let store = ws.secondary.upstream();
            let entry = store.with_store(|s| s.get(id));
            entry.is_some_and(|e| !is_ssh(&e.url) || opened(id))
        })
        .collect()
}

fn gone() -> String {
    s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.to_owned()
}

/// Makes the machine of `entry` reachable under its own agent's key, and returns that key. Reads
/// its token; never call it while drawing.
fn name_machine(entry: &SavedConnection, dir: Option<&Path>) -> Result<String, String> {
    fleet_machines::account_for(entry, &entry.profile, dir)?;
    Ok(encode_fleet_agent_target(entry.id.trim(), &entry.profile))
}

/// Sends calls to the machine of `key` over the connection its open chats use, or a short one.
fn asker(
    weak: &WeakEntity<WingsWorkspace>,
    key: &str,
    cx: &mut AsyncApp,
) -> impl FnMut(&'static str, Value) -> Answer {
    move |method, params| {
        let sent = weak.update(cx, |_, cx| {
            remote_chats::project_call(key, method, params, cx)
        });
        Box::pin(async move {
            let reply = sent.map_err(|_| gone())?;
            reply.recv().await.unwrap_or_else(|_| Err(gone()))
        })
    }
}

/// Reads what is due. Costs a look at the listed machines otherwise.
pub(crate) fn tick(ws: &mut WingsWorkspace, now: Instant, cx: &mut C<'_>) {
    if !ws.is_live_mode() || ws.options.state_preset.is_some() {
        return;
    }
    for machine in due(ws, now) {
        let key = encode_fleet_agent_target(&machine, "default");
        let route = fleet_machines::route(ws, &key);
        let remote = &mut ws.live.agent_meta.remote;
        remote.read_at.insert(machine.clone(), now);
        let Some((entry, _, dir)) = route else {
            continue;
        };
        remote.reading.insert(machine.clone());
        let named = cx
            .background_executor()
            .spawn(async move { name_machine(&entry, dir.as_deref()) });
        cx.spawn(async move |weak, cx| {
            let read = match named.await {
                Ok(own) => read_bot_metas(asker(&weak, &own, cx)).await,
                Err(error) => Err(error),
            };
            let _ = weak.update(cx, |ws, cx| {
                remote_chats::release(cx);
                let remote = &mut ws.live.agent_meta.remote;
                remote.reading.remove(&machine);
                // What was shown before stays when the machine cannot say.
                if let Ok(metas) = read {
                    adopt(remote, &machine, metas);
                    project(ws, cx);
                }
            });
        })
        .detach();
    }
}

fn adopt(remote: &mut RemoteMetas, machine: &str, metas: HashMap<String, BotMeta>) {
    let of = |key: &String| decode_fleet_agent_target(key).is_some_and(|(m, _)| m == machine);
    let RemoteMetas {
        shown, confirmed, ..
    } = remote;
    // An agent with a change on its way settles with that change.
    shown.retain(|key, _| !of(key) || confirmed.contains_key(key));
    for (profile, meta) in metas {
        let key = encode_fleet_agent_target(machine, &profile);
        shown.entry(key).or_insert(meta);
    }
}

/// Shows `patch` on agent `key` and sends it to that agent's machine.
pub(crate) fn save(ws: &mut WingsWorkspace, key: &str, patch: BotMetaPatch, cx: &mut C<'_>) {
    let remote = &mut ws.live.agent_meta.remote;
    let Some(current) = remote.shown.get(key).cloned() else {
        return;
    };
    let idle = !remote.confirmed.contains_key(key);
    let mut next = current.clone();
    patch.apply(&mut next);
    remote.shown.insert(key.to_owned(), next);
    remote
        .queued
        .entry(key.to_owned())
        .or_default()
        .merge(patch);
    if idle {
        remote.confirmed.insert(key.to_owned(), current);
    }
    project(ws, cx);
    if idle {
        send(ws, key.to_owned(), cx);
    }
}

/// Sends what waits for `key`, one write at a time.
fn send(ws: &mut WingsWorkspace, key: String, cx: &mut C<'_>) {
    let route = fleet_machines::route(ws, &key);
    let remote = &mut ws.live.agent_meta.remote;
    let Some(patch) = remote.queued.remove(&key) else {
        remote.confirmed.remove(&key);
        return;
    };
    let named = cx.background_executor().spawn(async move {
        let (entry, profile, dir) = route.ok_or_else(gone)?;
        Ok((name_machine(&entry, dir.as_deref())?, profile))
    });
    cx.spawn(async move |weak, cx| {
        let wrote = match named.await {
            Ok((own, profile)) => save_bot_meta(asker(&weak, &own, cx), &profile, &patch).await,
            Err(error) => Err(error),
        };
        let _ = weak.update(cx, |ws, cx| {
            remote_chats::release(cx);
            let remote = &mut ws.live.agent_meta.remote;
            let Some(confirmed) = remote.confirmed.get_mut(&key) else {
                return;
            };
            let failed = match wrote {
                Ok(held) => {
                    let recent_chat = confirmed.recent_chat.take();
                    *confirmed = BotMeta {
                        recent_chat,
                        ..held
                    };
                    None
                }
                Err(error) => Some(error),
            };
            let mut next = confirmed.clone();
            if let Some(queued) = remote.queued.get(&key) {
                queued.apply(&mut next);
            }
            remote.shown.insert(key.clone(), next);
            project(ws, cx);
            if let Some(error) = failed {
                let why = ws.sanitize_toast_err(&error, cx);
                ws.toast(s::BOTS_BOT_METADATA_LOAD_FAILED, why, Tone::Warning, cx);
            }
            send(ws, key, cx);
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "remote_meta_glue_tests.rs"]
pub(crate) mod tests;
