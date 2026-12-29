//! An Inbox RPC follows the agent socket, not necessarily the home sidebar socket.
//!
//! The rail counts like the Inbox page: the unread results of all agents of this machine, whichever
//! chat is in front. Each agent keeps its own count, read once, again when its chats change, and
//! once a minute like the page.
use gpui::{App, BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use wings_protocol::core::Client;
use wings_protocol::core::mail::SessionsDelta;
use wings_protocol::http_proxy::connection_identity_digest;
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};

use super::repair::Lost;
use super::{
    ConnKey, Pcg, Phase, SharedSidecarGlobal, SyncKey, WingsWorkspace, conn_key, fan_out_siblings,
    live_pump, norm_profile, with_shared,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Home,
    Remote {
        slot: u64,
        epoch: [u8; 16],
        identity: [u8; 32],
    },
}

pub(super) struct Entry {
    owner: Owner,
    badge: Option<InboxBadge>,
}

#[derive(Default)]
struct InboxBadge {
    request: u64,
    unread: Option<usize>,
    newest: Option<String>,
}

impl InboxBadge {
    fn count(&self, client: &Client, profile: &str) -> Option<usize> {
        // A gap repair or a newly discovered run already reads the full Inbox.
        // Compare request ids, not completion order, so neither read can undo a newer one.
        match client.agent_mail(profile) {
            Some((version, unread)) if version > self.request => Some(unread),
            _ => self.unread,
        }
    }
}

#[cfg(test)]
pub(crate) fn seed_home<const N: usize>(
    key: ConnKey,
    counts: [(&str, Option<usize>); N],
    cx: &mut App,
) {
    with_shared(cx, |g| {
        g.reset_for(key);
        for (p, unread) in counts {
            g.inbox.insert(
                p.to_owned(),
                Entry {
                    owner: Owner::Home,
                    badge: Some(InboxBadge {
                        unread,
                        ..Default::default()
                    }),
                },
            );
        }
    });
}

fn owner(profile: &str, cx: &mut App) -> Option<Owner> {
    if !remote_owner::is_remote(profile) {
        return Some(Owner::Home);
    }
    let client = &cx.try_global::<Pcg>()?.0;
    let slot = client.workspace_slot(profile)?;
    let account = client.rest_account_for_profile(profile)?;
    let identity = connection_identity_digest(&account);
    let registered = remote_owner::account(profile)?;
    if account.url.trim_end_matches('/') != registered.url.trim_end_matches('/')
        || connection_identity_digest(&registered) != identity
    {
        return None;
    }
    // The named RPC epoch accessor accepts only wire names, not fleet keys. A parked
    // socket is still the owner. Read it without selecting a tab or waking the agent.
    let epoch = if client.agent_slot() == slot {
        client.sidebar_epoch
    } else {
        cx.update_global::<Pcg, _>(|g, _| {
            let front = g.0.agent_slot();
            g.0.focus_slot(slot);
            let epoch = g.0.sidebar_epoch;
            g.0.focus_slot(front);
            epoch
        })
    };
    Some(Owner::Remote {
        slot,
        epoch: *epoch.as_bytes(),
        identity,
    })
}

fn badge_for<'a>(
    key: &ConnKey,
    profile: &str,
    source: Owner,
    cx: &'a App,
) -> Option<&'a InboxBadge> {
    let shared = cx
        .try_global::<SharedSidecarGlobal>()
        .filter(|g| g.matches(key))?;
    shared
        .inbox
        .get(profile)
        .filter(|e| e.owner == source)?
        .badge
        .as_ref()
}

/// What the socket of one agent said last, whether or not the rail counts it.
#[cfg(test)]
pub(crate) fn unread_of(key: &ConnKey, profile: &str, cx: &mut App) -> Option<usize> {
    let source = owner(profile, cx)?;
    badge_for(key, profile, source, cx)?.count(&cx.global::<Pcg>().0, profile)
}

/// The unread results of all agents of this machine; `None` when none of them has an Inbox.
pub(crate) fn unread(key: &ConnKey, cx: &App) -> Option<usize> {
    let shared = cx
        .try_global::<SharedSidecarGlobal>()
        .filter(|g| g.matches(key))?;
    let client = &cx.try_global::<Pcg>()?.0;
    let agents = client.home_agents();
    let home = norm_profile(client.home_profile());
    // Without a list of agents, those read so far. A removed agent no longer counts.
    let counts = shared.inbox.iter().filter(|(profile, entry)| {
        entry.owner == Owner::Home
            && (agents.is_empty() || *profile == home || agents.iter().any(|a| a == *profile))
    });
    counts
        .filter_map(|(profile, entry)| entry.badge.as_ref()?.count(client, profile))
        .reduce(|sum, count| sum + count)
}

/// How many agents are asked for their count at the same time.
const MAX_FIRST_READS: usize = 4;

/// Reads the count of each agent that has none yet, a few at a time. Asks nobody twice: after a
/// failure the next change there, or a new connection, asks again.
pub(crate) fn read_missing(
    ws: &mut WingsWorkspace,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    if client.home_agents().len() < 2 || client.home_phase() != Phase::Online {
        return;
    }
    let Some(key) = conn_key(ws, cx) else { return };
    let Some(shared) = cx.try_global::<SharedSidecarGlobal>() else {
        return;
    };
    // The agent in front is read with its other lists, before all others.
    let agents = cx.global::<Pcg>().0.home_agents();
    if !shared.matches(&key) || shared.inbox.is_empty() {
        return;
    }
    let is_open = |p: &&String| shared.slot_in_flight(&key, &SyncKey::Inbox((*p).clone()));
    let missing = agents.iter().filter(|a| !shared.inbox.contains_key(*a));
    let room = MAX_FIRST_READS.saturating_sub(agents.iter().filter(is_open).count());
    let next: Vec<String> = missing.take(room).cloned().collect();
    for profile in next {
        refresh_inbox(ws, &profile, false, w, cx);
    }
}

/// Whether `profile` is read again here. One without an Inbox is left alone, and `read_missing`
/// asks one that was never read.
fn has_count(profile: &str, cx: &App) -> bool {
    let shared = cx.try_global::<SharedSidecarGlobal>();
    let entry = shared.and_then(|g| g.inbox.get(profile));
    let has_inbox = |e: &Entry| e.badge.as_ref().is_none_or(|b| b.unread.is_some());
    entry.is_some_and(has_inbox)
}

/// The gateway tells of changes only at agents it has served before, and reading an Inbox does not
/// count as that: a finished job of any other agent may come with no notice. The Inbox page reads
/// again as often.
const OTHERS_POLL: Duration = Duration::from_secs(60);

/// The agents still to be read in this round, once for all windows.
#[derive(Default)]
pub(super) struct OthersPoll {
    since: Option<Instant>,
    waiting: Vec<String>,
}

pub(super) fn poll_others(
    ws: &mut WingsWorkspace,
    now: Instant,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let agents = cx.global::<Pcg>().0.home_agents().to_vec();
    let Some(key) = conn_key(ws, cx).filter(|_| agents.len() > 1) else {
        return;
    };
    let next = with_shared(cx, |g| {
        let since = *g.others_poll.since.get_or_insert(now);
        if now.saturating_duration_since(since) >= OTHERS_POLL {
            g.others_poll.since = Some(now);
            g.others_poll.waiting.clone_from(&agents);
        }
        let is_open = |p: &&String| g.slot_in_flight(&key, &SyncKey::Inbox((*p).clone()));
        let open = agents.iter().filter(is_open).count();
        let waiting = &mut g.others_poll.waiting;
        let room = MAX_FIRST_READS.saturating_sub(open).min(waiting.len());
        waiting.drain(..room).collect::<Vec<_>>()
    });
    for profile in next {
        if has_count(&profile, cx) {
            refresh_inbox(ws, &profile, true, w, cx);
        }
    }
}

/// Reads the count of every agent whose change another agent's socket told of and may be about its
/// Inbox. `front_heard`: the agent in front heard of a change itself, a more exact path.
pub(super) fn read_changed(
    ws: &mut WingsWorkspace,
    changes: HashMap<String, SessionsDelta>,
    front_heard: bool,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    for (profile, delta) in changes {
        let is_front = norm_profile(cx.global::<Pcg>().0.profile()) == profile;
        if (is_front && front_heard) || !has_count(&profile, cx) {
            continue;
        }
        let rows = ws.live.dirty_refresh.session_meta.for_profile(&profile);
        let is_chat = |id: &String| {
            let source = rows.iter().find(|r| r.id == *id).map(|r| r.source.trim());
            source.is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("cron"))
        };
        let mut ids = delta.session_ids.iter().chain(&delta.deleted_ids);
        if delta.full_refresh || ids.any(|id| !is_chat(id)) {
            refresh_inbox(ws, &profile, true, w, cx);
        }
    }
}

pub(crate) fn unread_from(reply: &Value) -> Option<usize> {
    usize::try_from(reply["unread_count"].as_u64()?).ok()
}

/// One entry and one gate per profile. Retire both together on replacement; a late
/// success or failure cannot mark a replacement fetched, cool it down or rerun it.
pub(crate) fn refresh_inbox(
    ws: &mut WingsWorkspace,
    profile: &str,
    force: bool,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let profile = norm_profile(profile).to_owned();
    let Some(key) = conn_key(ws, cx) else { return };
    let Some(source) = owner(&profile, cx) else {
        return;
    };
    let sk = SyncKey::Inbox(profile.clone());
    let Some(token) = with_shared(cx, |g| {
        g.reset_for(key.clone());
        if g.inbox
            .get(&profile)
            .is_none_or(|entry| entry.owner != source)
        {
            g.flights.remove(&sk);
            g.inbox.insert(
                profile.clone(),
                Entry {
                    owner: source,
                    badge: None,
                },
            );
        }
        g.begin(&key, sk.clone(), force)
    }) else {
        return;
    };
    let lost = Lost::new(&key, &sk, token);
    let (rx, request) = cx.update_global::<Pcg, _>(|g, _| {
        // agent_rpc checks the front socket before routing. The tab selected now
        // might still be connecting when a parked owner's trailing read is due.
        let front = g.0.agent_slot();
        match source {
            // Only the machine's main socket may ask for another agent than its own.
            Owner::Home if norm_profile(g.0.profile()) != profile => g.0.focus_slot(0),
            Owner::Home => {}
            Owner::Remote { slot, .. } => g.0.focus_slot(slot),
        }
        let rx =
            g.0.agent_rpc(Some(&profile), "inbox.list", json!({"limit": 1}));
        g.0.focus_slot(front);
        (rx, g.0.last_request_id())
    });
    let generation = ws.live.connection_generation;
    cx.spawn_in(w, async move |weak, cx| {
        let reply = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let applied = weak.update_in(cx, |ws, w, cx| {
            let valid = !ws.is_stale_conn(generation)
                && conn_key(ws, cx).as_ref() == Some(&key)
                && owner(&profile, cx) == Some(source);
            let answered = reply.is_ok()
                || matches!(&reply, Err(e) if PortalProject::is_rpc_method_not_found(e));
            let (published, rerun) = with_shared(cx, |g| {
                let (current, rerun) = g.finish(&key, &sk, token, valid && answered);
                if !current {
                    return (false, false);
                }
                if !valid {
                    g.flights.remove(&sk);
                    return (false, false);
                }
                if answered && let Some(entry) = g.inbox.get_mut(&profile) {
                    let body = reply.as_ref().ok();
                    entry.badge = Some(InboxBadge {
                        request,
                        unread: body.and_then(unread_from),
                        newest: body
                            .and_then(|v| v["items"][0]["session_id"].as_str())
                            .map(str::to_owned),
                    });
                }
                (answered, rerun)
            });
            if published {
                // A parked window may show a newer full mail page even when the
                // two one-item replies agree. Compare with the displayed rail.
                let count = unread(&key, cx);
                let changed = |view: &mut WingsWorkspace| {
                    view.shell.show_inbox.then_some(view.shell.inbox_unread) != count
                };
                if changed(ws) {
                    live_pump::sync_for_window(ws, w, cx, false);
                }
                fan_out_siblings(w.window_handle(), &key, cx, changed);
                if let Ok(body) = &reply {
                    let home_url = cx
                        .try_global::<Pcg>()
                        .and_then(|g| g.0.gateway_url().map(str::to_owned))
                        .unwrap_or_default();
                    let scope = match source {
                        Owner::Home => home_url.trim_end_matches('/').to_owned(),
                        Owner::Remote { slot, .. } => remote_owner::account(&profile)
                            .map(|a| a.url.trim_end_matches('/').to_owned())
                            .filter(|u| !u.is_empty())
                            .unwrap_or_else(|| format!("{home_url}:remote:{slot}")),
                    };
                    crate::live_bridge::native_notify::events::notify_inbox_reply(
                        ws, &scope, &profile, body, w, cx,
                    );
                }
            }
            if rerun {
                refresh_inbox(ws, &profile, true, w, cx);
            }
            read_missing(ws, w, cx);
        });
        lost.settle(applied, cx);
    })
    .detach();
}

/// Index only the delta, not the sidebar. Check membership before source:
/// a continued run can look like a regular chat. Walk each bounded page once.
pub(crate) fn touches_inbox<'a>(
    ids: impl Iterator<Item = &'a String>,
    client: &Client,
    rows: &[SidebarSession],
    newest: Option<&str>,
    check_unknown: bool,
) -> bool {
    let mut ids: HashSet<&str> = ids.map(String::as_str).collect();
    if ids.is_empty() {
        return false;
    }
    if newest.is_some_and(|id| ids.contains(id))
        || client
            .mail
            .items
            .iter()
            .take(200)
            .any(|run| ids.contains(run.session_id.as_str()))
    {
        return true;
    }
    let possible =
        |source: &str| source.trim().is_empty() || source.trim().eq_ignore_ascii_case("cron");
    for row in rows {
        if ids.remove(row.id.as_str()) && possible(&row.source) {
            return true;
        }
        if ids.is_empty() {
            return false;
        }
    }
    ids.into_iter()
        .any(|id| match client.session_extras.get(id) {
            Some(row) => possible(&row.source),
            None => check_unknown || id.starts_with("cron_"),
        })
}

pub(super) fn delta_touches_inbox(
    ws: &WingsWorkspace,
    key: &ConnKey,
    profile: &str,
    changed: &[String],
    deleted: &[String],
    tree_changed: bool,
    cx: &mut App,
) -> bool {
    let Some(source) = owner(profile, cx) else {
        return false;
    };
    let client = &cx.global::<Pcg>().0;
    if norm_profile(client.profile()) != profile || client.mail.unsupported {
        return false;
    }
    let badge = badge_for(key, profile, source, cx);
    let newest = badge.and_then(|b| b.newest.as_deref());
    let rows = ws.live.dirty_refresh.session_meta.for_profile(profile);
    // With an empty Inbox and no membership change, let the scheduled detail
    // read identify new workers. If it finds a run it already refreshes mail.
    // A deletion has no such read, so always check an unknown deleted id.
    let check_unknown = !deleted.is_empty()
        || tree_changed
        || newest.is_some()
        || !client.mail.items.is_empty()
        || badge.is_none_or(|b| b.count(client, profile) != Some(0));
    touches_inbox(
        changed.iter().chain(deleted),
        client,
        rows,
        newest,
        check_unknown,
    )
}

#[cfg(test)]
#[path = "inbox_all_agents_tests.rs"]
mod all_agents_tests;
#[cfg(test)]
#[path = "inbox_real_socket_tests.rs"]
mod real_socket_tests;
