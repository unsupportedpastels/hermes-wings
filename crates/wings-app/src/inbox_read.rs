//! An Inbox RPC follows the agent socket, not necessarily the home sidebar socket.
use gpui::{App, BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use std::collections::HashSet;
use wings_protocol::core::Client;
use wings_protocol::http_proxy::connection_identity_digest;
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};

use super::repair::Lost;
use super::{
    ConnKey, Pcg, SharedSidecarGlobal, SyncKey, WingsWorkspace, conn_key, fan_out_siblings,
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
        if norm_profile(client.profile()) == profile && client.mail.version > self.request {
            Some(client.mail.unread)
        } else {
            self.unread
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

pub(crate) fn unread(key: &ConnKey, profile: &str, cx: &mut App) -> Option<usize> {
    let source = owner(profile, cx)?;
    badge_for(key, profile, source, cx)?.count(&cx.global::<Pcg>().0, profile)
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
            Owner::Home => {
                g.0.focus_home();
            }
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
                let count = badge_for(&key, &profile, source, cx)
                    .and_then(|b| b.count(&cx.global::<Pcg>().0, &profile));
                let changed = |view: &mut WingsWorkspace| {
                    norm_profile(&view.workspace.active_profile) == profile
                        && view.shell.show_inbox.then_some(view.shell.inbox_unread) != count
                };
                // The sender may have switched tabs before its new rail was projected.
                if norm_profile(&ws.workspace.active_profile) != profile || changed(ws) {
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
