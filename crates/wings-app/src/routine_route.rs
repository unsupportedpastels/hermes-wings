//! A fleet key names a saved machine, not a permanent address. Bind a routine list
//! to the endpoint that actually answered it and send only wire profiles there.
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{App, AsyncApp, BorrowAppContext, Context, Global, Window};
use tokio::sync::oneshot;
use wings_overview::model::{PendingRoutine, RoutineRowModel, RoutineSource};
use wings_protocol::api::Connection;
use wings_protocol::core::Client;
use wings_protocol::credentials::normalize_base_url;
use wings_protocol::http_proxy::{HttpProxyClient, connection_identity_digest};
use wings_protocol::remote_owner;

use super::repair::Lost;
use super::{Pcg, SyncKey, WingsWorkspace, conn_key, fan_out_siblings, with_shared};
use crate::live_client::live_pump;
use crate::live_rest::cond::{RoutinePage, fetch_routines_conditional};
use crate::upstream::GatewayPortalUpstream;
use crate::workspace_actions::routine_toggle::{
    install_pending, job_profiles, pending_for, record_routine_profiles,
};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Owner {
    address: String,
    identity: [u8; 32],
}

impl Owner {
    pub(crate) fn of(account: &Connection) -> Self {
        Self {
            address: normalize_base_url(&account.url),
            identity: connection_identity_digest(account),
        }
    }

    pub(crate) fn owns(&self, source: &RoutineSource) -> bool {
        source.address == self.address && source.identity == self.identity
    }

    /// Settings can replace a saved address before the next fleet reload registers it.
    /// Inspect only the in-memory entry, never open a tunnel or load a credential.
    pub(crate) fn current(&self, upstream: &GatewayPortalUpstream, profile: &str) -> bool {
        let Some((id, _)) = remote_owner::decode(profile) else {
            return false;
        };
        remote_owner::account(profile).is_some_and(|c| Self::of(&c) == *self)
            && upstream.with_cached_connections(|entries| {
                entries.iter().find(|e| e.id == id).is_some_and(|e| {
                    if e.kind == "ssh" {
                        wings_protocol::ssh_remote::machine_at(&self.address)
                            .is_some_and(|(machine, _)| machine == id)
                    } else {
                        normalize_base_url(&e.url) == self.address
                    }
                })
            })
    }
}

/// Reads may finish while a different window has selected the home tab. Writes must
/// additionally resolve the specific displayed view, not just an online profile.
fn remote(
    ws: &WingsWorkspace,
    profile: &str,
    view: Option<u64>,
    cx: &App,
) -> Option<(Owner, HttpProxyClient)> {
    let client = &cx.try_global::<Pcg>()?.0;
    let account = match view {
        Some(id) => client.rest_account_for_view(Some(id)),
        None => client.rest_account_for_profile(profile),
    }
    .filter(|c| c.profile == profile)?;
    let owner = Owner::of(&account);
    if !owner.current(ws.secondary.upstream(), profile) {
        return None;
    }
    Some((owner, HttpProxyClient::new(account).ok()?))
}

/// A slot rebind must not relabel an older cached list as coming from the new address.
pub(crate) fn displayed(client: &Client, profile: &str, source: &RoutineSource) -> bool {
    let slot = client
        .tabs
        .get(client.selected)
        .and_then(|t| client.gateway_url_for(t));
    slot.is_some_and(|url| normalize_base_url(url) == source.address)
        && remote_owner::account(profile)
            .is_some_and(|c| normalize_base_url(&c.url) == source.address)
}

/// The same job may be returned both in its own list and as a profile override.
pub(crate) fn targets(source: &RoutineSource, profile: &str, id: &str, target: &str) -> bool {
    let job = source.profiles.get(id).map(String::as_str);
    if let Some((machine, wire)) = remote_owner::decode(profile) {
        remote_owner::decode(target) == Some((machine, job.unwrap_or(wire)))
    } else {
        target == job.unwrap_or(profile)
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    rows: Vec<RoutineRowModel>,
    source: Arc<RoutineSource>,
    // Request order and painted identity are different: a single row can be
    // newer than the rest of the list. Keep only switches in this snapshot.
    read: u64,
    switches: HashMap<String, ConfirmedSwitch>,
    can_skip: bool,
    pending: Arc<[PendingRoutine]>,
}

#[derive(Clone)]
struct ConfirmedSwitch {
    target: String,
    token: u64,
    enabled: bool,
}

/// A newly opened window hydrates directly from the shared list, possibly while
/// another window is waiting on a write. Share that projection, not guessed rows.
pub(crate) fn share_pending(key: &super::ConnKey, pending: &Arc<[PendingRoutine]>, cx: &mut App) {
    with_shared(cx, |g| {
        if g.matches(key) {
            for snapshot in g.routines.values_mut() {
                Arc::make_mut(snapshot).pending = pending.clone();
            }
        }
    });
}

pub(crate) fn listed(key: Option<&super::ConnKey>, profile: &str, cx: &App) -> bool {
    cx.try_global::<super::SharedSidecarGlobal>()
        .is_some_and(|g| key.is_some_and(|key| g.matches(key)) && g.routines.contains_key(profile))
}

impl Snapshot {
    fn accepted(
        page: RoutinePage,
        list: &ListClient,
        token: u64,
        pending: Arc<[PendingRoutine]>,
    ) -> Self {
        let owner = list.owner.clone().unwrap_or_else(|| {
            record_routine_profiles(&list.http.connection().url, &list.profile, page.jobs());
            Owner::of(list.http.connection())
        });
        Self {
            source: Arc::new(RoutineSource {
                revision: token,
                address: owner.address,
                identity: owner.identity,
                profiles: job_profiles(page.jobs()).collect(),
            }),
            rows: page.rows,
            read: token,
            switches: HashMap::new(),
            can_skip: true,
            pending,
        }
    }

    fn same_endpoint(&self, other: &Self) -> bool {
        self.source.address == other.source.address && self.source.identity == other.source.identity
    }

    fn revise(&mut self, token: u64) {
        self.source = Arc::new(RoutineSource {
            revision: token,
            address: self.source.address.clone(),
            identity: self.source.identity,
            profiles: self.source.profiles.clone(),
        });
    }

    /// Share only the checked bit. Each list owns its metadata, ordering,
    /// profile overrides and HTTP validator. A later read of that same job
    /// can supersede a confirmation, but a late reply to an older read cannot.
    fn merge(&mut self, profile: &str, other: &Self) -> bool {
        if other.switches.is_empty() || !self.same_endpoint(other) {
            return false;
        }
        let mut changed = false;
        for row in &mut self.rows {
            let Some(incoming) = other.switches.get(&row.id) else {
                continue;
            };
            if self
                .switches
                .get(&row.id)
                .is_some_and(|s| s.token >= incoming.token)
                || !targets(&self.source, profile, &row.id, &incoming.target)
            {
                continue;
            }
            let stamp = if incoming.token > self.read {
                changed |= row.enabled != incoming.enabled;
                row.enabled = incoming.enabled;
                incoming.clone()
            } else {
                ConfirmedSwitch {
                    target: incoming.target.clone(),
                    token: self.read,
                    enabled: row.enabled,
                }
            };
            self.switches.insert(row.id.clone(), stamp);
        }
        // A merged display is not this list's cached response. If its next
        // validation is a 304, consult the original body, not the patched bit.
        self.can_skip &= !changed;
        changed
    }

    pub(super) fn install(&self, ws: &mut WingsWorkspace, profile: &str) -> bool {
        let sources = &mut ws.workspace.overview.routine_sources;
        let mut changed = false;
        if sources.get(profile) != Some(&self.source) {
            sources.insert(profile.to_owned(), self.source.clone());
            install_pending(ws, &self.pending);
            changed = true;
        }
        if ws.live.cached_routines.get(profile) != Some(&self.rows) {
            ws.live
                .cached_routines
                .insert(profile.to_owned(), self.rows.clone());
            changed = true;
        }
        changed
    }
}

/// A forced refresh may join a read owned by another window. Follow that read's
/// trailing pass, but never a replacement flight, even if the profile is reused.
#[derive(Default)]
struct Confirmations(HashMap<String, Confirmation>);
impl Global for Confirmations {}

struct Confirmation {
    token: u64,
    newer_write: bool,
    waiting: Vec<(String, String, oneshot::Sender<()>)>,
}

#[cfg(test)]
pub(crate) fn waiting(profile: &str, cx: &App) -> usize {
    cx.try_global::<Confirmations>()
        .and_then(|reads| reads.0.get(profile))
        .map_or(0, |r| r.waiting.len())
}

#[cfg(test)]
pub(crate) fn reading(profile: &str, cx: &App) -> bool {
    cx.try_global::<Confirmations>()
        .is_some_and(|reads| reads.0.contains_key(profile))
}

impl Confirmation {
    /// A later peer read might already have landed before this first confirmation
    /// made the job shared. It owns the bit even if its own rows did not change.
    fn confirm(&self, list: &str, snapshot: &mut Snapshot, shared: &super::SharedSidecarGlobal) {
        for (target, id, _) in &self.waiting {
            if !targets(&snapshot.source, list, id, target) {
                continue;
            }
            let newer = shared
                .routines
                .iter()
                .filter(|(_, peer)| peer.read > self.token && peer.same_endpoint(snapshot))
                .filter(|(profile, peer)| targets(&peer.source, profile, id, target))
                .filter_map(|(_, peer)| {
                    let row = peer.rows.iter().find(|row| row.id == *id)?;
                    Some((peer.read, row.enabled))
                })
                .max_by_key(|&(token, _)| token);
            if let Some(row) = snapshot.rows.iter_mut().find(|row| row.id == *id) {
                let (token, enabled) = newer.unwrap_or((self.token, row.enabled));
                snapshot.can_skip &= row.enabled == enabled;
                row.enabled = enabled;
                snapshot.switches.insert(
                    id.clone(),
                    ConfirmedSwitch {
                        target: target.clone(),
                        token,
                        enabled,
                    },
                );
            }
        }
    }

    fn reconcile(
        &self,
        list: &str,
        mut snapshot: Snapshot,
        shared: &mut super::SharedSidecarGlobal,
    ) -> Vec<(String, Arc<Snapshot>)> {
        self.confirm(list, &mut snapshot, shared);
        // Even the first load of this list may have started before a peer
        // confirmed a switch, when we had no matching row to patch yet.
        for other in shared.routines.values() {
            snapshot.merge(list, other);
        }
        // Keep a retained press only for the same projected rows and owners.
        if let Some(old) = shared.routines.get(list) {
            if old.rows == snapshot.rows
                && old.same_endpoint(&snapshot)
                && old.source.profiles == snapshot.source.profiles
            {
                snapshot.source = old.source.clone();
            } else if snapshot.source.revision == old.source.revision {
                snapshot.revise(self.token);
            }
        }
        let mut changed = Vec::new();
        if !snapshot.switches.is_empty() {
            for (profile, peer) in &mut shared.routines {
                if profile == list || !peer.same_endpoint(&snapshot) {
                    continue;
                }
                let alias = Arc::make_mut(peer);
                if alias.merge(profile, &snapshot) {
                    alias.revise(self.token);
                    changed.push((profile.clone(), peer.clone()));
                }
            }
        }
        shared.routines.insert(list.to_owned(), Arc::new(snapshot));
        changed
    }
}

impl Confirmations {
    fn take(profile: &str, token: u64, cx: &mut App) -> Option<Confirmation> {
        cx.update_global::<Self, _>(|reads, _| {
            if reads.0.get(profile)?.token != token {
                return None;
            }
            reads.0.remove(profile)
        })
    }
}

/// Already pinned for the list's machine. A switch keeps this exact client for
/// confirmation; it must not look up a new destination after the POST.
#[derive(Clone)]
pub(crate) struct ListClient {
    profile: String,
    pub(crate) owner: Option<Owner>,
    pub(crate) http: HttpProxyClient,
}

impl ListClient {
    pub(crate) fn resolve(
        ws: &WingsWorkspace,
        home: &HttpProxyClient,
        profile: &str,
        view: Option<u64>,
        cx: &App,
    ) -> Option<Self> {
        if !remote_owner::is_remote(profile) {
            return Some(Self {
                profile: profile.to_owned(),
                owner: None,
                http: home.clone(),
            });
        }
        let (owner, http) = remote(ws, profile, view, cx)?;
        Some(Self {
            profile: profile.to_owned(),
            owner: Some(owner),
            http,
        })
    }

    pub(crate) fn current(&self, ws: &WingsWorkspace, cx: &App) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|o| remote(ws, &self.profile, None, cx).is_some_and(|(now, _)| now == *o))
    }

    /// A list belongs to the connection, not to the window that started its read.
    /// Only a missing window can hand off work. A stale but still open origin must
    /// continue to reject the result, even when another window has the same URL.
    pub(crate) fn deliver(
        &self,
        origin: &gpui::WeakEntity<WingsWorkspace>,
        generation: u64,
        key: Option<&super::ConnKey>,
        cx: &mut gpui::AsyncWindowContext,
        receive: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>, bool),
    ) -> Result<(), ()> {
        let matches = |ws: &WingsWorkspace, cx: &App| {
            conn_key(ws, cx).as_ref() == key && self.current(ws, cx)
        };
        let mut receive = Some(receive);
        if origin
            .update_in(cx, |ws, w, cx| {
                let valid = !ws.is_stale_conn(generation) && matches(ws, cx);
                if let Some(receive) = receive.take() {
                    receive(ws, w, cx, valid);
                }
            })
            .is_ok()
        {
            return Ok(());
        }
        AsyncApp::update(cx, |cx| {
            let survivor = cx
                .windows()
                .into_iter()
                .filter_map(|w| w.downcast::<WingsWorkspace>())
                .find(|w| {
                    w.read_with(cx, |ws, cx| {
                        key.is_some()
                            && ws.connection_mode == crate::workspace::ConnectionMode::Connected
                            && matches(ws, cx)
                    })
                    .unwrap_or(false)
                })
                .ok_or(())?;
            let receive = receive.ok_or(())?;
            survivor
                .update(cx, |ws, w, cx| receive(ws, w, cx, true))
                .map_err(|_| ())
        })
    }

    /// A write joining an older list still needs one post-write pass, even if
    /// that list fails. Ordinary force requests retain the normal error backoff.
    pub(crate) fn confirm_after_write(
        &self,
        target: &str,
        id: &str,
        ws: &mut WingsWorkspace,
        window: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) -> Option<oneshot::Receiver<()>> {
        self.confirm_after_write_with(
            (target, id),
            ws,
            window,
            cx,
            WingsWorkspace::refresh_profile_sidecars,
        )
    }

    pub(crate) fn confirm_after_write_with(
        &self,
        (target, id): (&str, &str),
        ws: &mut WingsWorkspace,
        window: &mut Window,
        cx: &mut Context<WingsWorkspace>,
        mut refresh_sidecars: impl FnMut(
            &mut WingsWorkspace,
            &str,
            &mut Window,
            &mut Context<WingsWorkspace>,
        ),
    ) -> Option<oneshot::Receiver<()>> {
        let previous = cx
            .try_global::<Confirmations>()
            .and_then(|reads| reads.0.get(&self.profile))
            .map(|read| read.token);
        if self.owner.is_some() {
            self.refresh(ws, true, window, cx);
        } else {
            refresh_sidecars(ws, &self.profile, window, cx);
        }
        // Register the waiter before refreshing a cached Home target so its
        // overlapping read keeps the cached body on the first 304.
        let receipt = cx.update_default_global::<Confirmations, _>(|reads, _| {
            let read = reads.0.get_mut(&self.profile)?;
            let (tx, rx) = oneshot::channel();
            read.newer_write |= previous == Some(read.token);
            read.waiting.push((target.to_owned(), id.to_owned(), tx));
            Some(rx)
        });
        if self.owner.is_none()
            && target != self.profile
            && ws.live.cached_routines.contains_key(target)
        {
            refresh_sidecars(ws, target, window, cx);
        }
        receipt
    }

    pub(crate) fn refresh(
        &self,
        ws: &mut WingsWorkspace,
        force: bool,
        window: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) {
        if let Some(task) = self.start(ws, force, window, cx) {
            task.detach();
        }
    }

    pub(crate) fn start(
        &self,
        ws: &mut WingsWorkspace,
        force: bool,
        window: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) -> Option<gpui::Task<()>> {
        let key = conn_key(ws, cx)?;
        let prof = self.profile.clone();
        let sk = SyncKey::Routines(prof.clone());
        let generation = ws.live.connection_generation;
        let origin_id = cx.entity_id();
        let (tok, local) = with_shared(cx, |g| {
            g.reset_for(key.clone());
            if let Some(owner) = &self.owner {
                let changed = g.routine_owners.get(&prof).is_none_or(|(old, id, gen_id)| {
                    old != owner || (*id == origin_id && *gen_id != generation)
                });
                if changed {
                    g.flights.remove(&sk);
                    g.routines.remove(&prof);
                }
            }
            let token = g.begin(&key, sk.clone(), force)?;
            if let Some(owner) = &self.owner {
                g.routine_owners
                    .insert(prof.clone(), (owner.clone(), origin_id, generation));
            }
            // A 304 can skip parsing only if these are still the authoritative rows.
            // A superseded response may already have replaced the cached body.
            let local = g.routines.get(&prof).filter(|s| {
                s.can_skip
                    && ws.live.cached_routines.get(&prof) == Some(&s.rows)
                    && ws.workspace.overview.routine_sources.get(&prof) == Some(&s.source)
            });
            Some((token, local.map(|s| !s.switches.is_empty())))
        })?;
        let lost = Lost::new(&key, &sk, tok);
        let wire = remote_owner::wire_profile(&prof).to_owned();
        let (tx, rx) = async_channel::bounded(1);
        let http = self.http.clone();
        let has_local = cx.update_default_global::<Confirmations, _>(|reads, _| {
            // A concurrent read for the same machine can patch our display
            // before this 304 arrives. Keep the validated body in that case.
            let machine = remote_owner::decode(&prof).map(|(m, _)| m);
            let skip = local.is_some_and(|shared_jobs| {
                !reads.0.iter().any(|(profile, read)| {
                    (shared_jobs || !read.waiting.is_empty())
                        && profile != &prof
                        && remote_owner::decode(profile).map(|(m, _)| m) == machine
                })
            });
            reads.0.insert(
                prof.clone(),
                Confirmation {
                    token: tok,
                    newer_write: false,
                    waiting: Vec::new(),
                },
            );
            skip
        });
        let b = std::thread::Builder::new().name("wings-routines".into());
        if b.spawn(move || {
            _ = tx.send_blocking(fetch_routines_conditional(&http, &wire, has_local))
        })
        .is_err()
        {
            with_shared(cx, |g| g.finish(&key, &sk, tok, false));
            Confirmations::take(&prof, tok, cx);
            return None;
        }
        let list = self.clone();
        Some(cx.spawn_in(window, async move |weak, cx| {
            let res = rx.recv().await.ok().unwrap_or(Err(String::new()));
            let has_body = matches!(res, Ok(Some(_)));
            let applied =
                list.deliver(&weak, generation, Some(&key), cx, |this, win, cx, valid| {
                    let origin = win.window_handle();
                    let (current, rerun) =
                        with_shared(cx, |g| g.finish(&key, &sk, tok, valid && res.is_ok()));
                    let confirmation = Confirmations::take(&prof, tok, cx);
                    if !current {
                        return;
                    }
                    // The transport may have cached a superseded body. The next 304
                    // must then read that body, not leave the older displayed rows.
                    if has_body && (rerun || !valid) {
                        with_shared(cx, |g| {
                            if let Some(snapshot) = g.routines.get_mut(&prof) {
                                Arc::make_mut(snapshot).can_skip = false;
                            }
                        });
                    }
                    if !valid {
                        return;
                    }
                    let missed_write =
                        res.is_err() && confirmation.as_ref().is_some_and(|c| c.newer_write);
                    if rerun || missed_write {
                        list.refresh(this, true, win, cx);
                        cx.update_global::<Confirmations, _>(|reads, _| {
                            if let (Some(previous), Some(next)) =
                                (confirmation, reads.0.get_mut(&prof))
                            {
                                // Transfer the waiters, not the trigger. Another failure
                                // cannot spin unless there is another successful write.
                                next.waiting = previous.waiting;
                            }
                        });
                    } else if let Ok(page) = res
                        && let Some(confirmation) = confirmation
                        && (page.is_some() || !confirmation.waiting.is_empty())
                    {
                        let pending = pending_for(&key, cx);
                        let Some((snapshot, peers)) = with_shared(cx, |g| {
                            let snapshot = match page {
                                Some(page) => Snapshot::accepted(page, &list, tok, pending),
                                None => g.routines.get(&prof)?.as_ref().clone(),
                            };
                            let peers = confirmation.reconcile(&prof, snapshot, g);
                            Some((g.routines.get(&prof)?.clone(), peers))
                        }) else {
                            return;
                        };
                        let install = |ws: &mut WingsWorkspace| {
                            let mut changed = snapshot.install(ws, &prof);
                            for (profile, peer) in &peers {
                                if ws.live.cached_routines.contains_key(profile) {
                                    changed |= peer.install(ws, profile);
                                }
                            }
                            changed
                        };
                        if install(this) {
                            live_pump::sync_for_window(this, win, cx, false);
                        }
                        fan_out_siblings(origin, &key, cx, install);
                    }
                });
            if applied.is_err() {
                AsyncApp::update(cx, |cx| {
                    if Confirmations::take(&prof, tok, cx).is_some() && has_body {
                        with_shared(cx, |g| {
                            if g.matches(&key) {
                                g.routines.remove(&prof);
                            }
                        });
                    }
                });
            }
            lost.settle(applied, cx);
        }))
    }
}
