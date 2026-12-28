//! Coalesced auto-dismiss timers for gateway `notification.show` toasts.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Subscription, Task, WeakEntity};
use wings_protocol::core::{NotificationEvent, Phase};
use wings_shell::model::ToastItem;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;

const HELD_RETRY: Duration = Duration::from_secs(1);
const GW_TOAST_PREFIX: &str = "gw:";

/// Maximum auto-dismiss delay in milliseconds (32-bit signed timer ceiling,
/// ~24.8 days) to prevent `Instant` / timer overflow on extreme `ttl_ms` values.
pub(crate) const MAX_TOAST_TTL_MS: u64 = 2_147_483_647;

struct ScheduledWake {
    id: u64,
    deadline: Instant,
    _task: Task<()>,
}

struct WatchedEntity {
    weak: WeakEntity<WingsWorkspace>,
    _release: Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NoticeOwner {
    key: String,
    /// Empty string for sessionless notices so `dismiss_notification_owner`
    /// releases only `NO_SESSION_OWNER` (`Some("")`) instead of all owners (`None`).
    session_id: String,
    slot: u64,
    profile: String,
    connection_generation: u64,
}

struct ActiveToast {
    deadline: Instant,
    owner: Option<NoticeOwner>,
}

struct DueToast {
    entity: EntityId,
    toast_id: String,
    owner: Option<NoticeOwner>,
    weak: WeakEntity<WingsWorkspace>,
}

enum PendingUpdate {
    Accepted {
        toast_id: String,
        deadline: Option<Instant>,
        is_show: bool,
        owner: Option<NoticeOwner>,
    },
    RejectedShow {
        toast_id: String,
        owner: NoticeOwner,
    },
}

#[derive(Default)]
struct ToastTtlState {
    next_wake_id: u64,
    active: HashMap<(EntityId, String), ActiveToast>,
    entities: HashMap<EntityId, WatchedEntity>,
    next_wake: Option<ScheduledWake>,
}

impl Global for ToastTtlState {}

impl ToastTtlState {
    fn arm(
        &mut self,
        entity: EntityId,
        toast_id: String,
        deadline: Instant,
        owner: Option<NoticeOwner>,
    ) -> Option<NoticeOwner> {
        self.active
            .insert((entity, toast_id), ActiveToast { deadline, owner })
            .and_then(|prev| prev.owner)
    }

    fn cancel(&mut self, entity: EntityId, toast_id: &str) -> (bool, Option<NoticeOwner>) {
        match self.active.remove(&(entity, toast_id.to_owned())) {
            Some(prev) => (true, prev.owner),
            None => (false, None),
        }
    }

    fn clear_stale_owners(&mut self, entity: EntityId, connection_generation: u64) {
        for ((eid, _), entry) in &mut self.active {
            if *eid == entity
                && entry
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.connection_generation != connection_generation)
            {
                entry.owner = None;
            }
        }
    }

    fn prune_missing(
        &mut self,
        entity: EntityId,
        toasts: &[ToastItem],
    ) -> (bool, Vec<NoticeOwner>) {
        let before = self.active.len();
        let mut evicted = Vec::new();
        self.active.retain(|(eid, id), entry| {
            let keep = *eid != entity || toasts.iter().any(|t| t.id == *id);
            if !keep && let Some(owner) = entry.owner.take() {
                evicted.push(owner);
            }
            keep
        });
        (self.active.len() != before, evicted)
    }

    fn remove_entity(&mut self, entity: EntityId) {
        self.active.retain(|(eid, _), _| *eid != entity);
        self.entities.remove(&entity);
    }

    fn take_due(&mut self, now: Instant) -> Vec<DueToast> {
        let mut due = Vec::new();
        self.active.retain(|(entity, id), entry| {
            let keep = entry.deadline > now;
            if !keep && let Some(w) = self.entities.get(entity) {
                due.push(DueToast {
                    entity: *entity,
                    toast_id: id.clone(),
                    owner: entry.owner.take(),
                    weak: w.weak.clone(),
                });
            }
            keep
        });
        due
    }
}

/// Converts a raw `ttl_ms` value into a clamped [`Duration`], returning `None`
/// for `0` (persistent notice).
pub(crate) fn clamp_ttl_duration(ms: u64) -> Option<Duration> {
    (ms > 0).then(|| Duration::from_millis(ms.min(MAX_TOAST_TTL_MS)))
}

/// Applies gateway notification events via `apply_one` and updates the single
/// coalesced auto-dismiss timer for accepted `gw:` toasts.
pub(crate) fn apply<F>(
    ws: &mut WingsWorkspace,
    events: Vec<NotificationEvent>,
    tab_ids: &[String],
    cx: &mut Context<WingsWorkspace>,
    mut apply_one: F,
) where
    F: FnMut(
        &mut WingsWorkspace,
        Vec<NotificationEvent>,
        &[String],
        &mut Context<WingsWorkspace>,
    ) -> bool,
{
    let entity = cx.entity_id();
    let conn_gen = ws.live.connection_generation;
    let live_mode = ws.is_live_mode();
    crate::lost_steer_glue::show_lost_steers(ws, cx);
    crate::notice_actions::sync_notices(ws, cx);
    if events.is_empty() {
        let mut evicted = Vec::new();
        update_existing(cx, |s| {
            s.clear_stale_owners(entity, conn_gen);
            let (pruned, owners) = s.prune_missing(entity, &ws.shell.toasts);
            evicted = owners;
            pruned
        });
        dismiss_owners(&evicted, Some(conn_gen), live_mode, cx);
        return;
    }
    let client_scope = (live_mode && cx.has_global::<ProtocolClientGlobal>()).then(|| {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        (c.agent_slot(), c.profile().to_owned())
    });
    let now = cx.background_executor().now();
    let mut changed = false;
    let mut updates = Vec::new();
    for event in events {
        let before_seq = ws.next_toast_id;
        let (is_show, raw_id, duration_ms, session_id) = match &event {
            NotificationEvent::Show {
                id,
                duration_ms,
                session_id,
                ..
            } => (true, id.clone(), *duration_ms, session_id.clone()),
            NotificationEvent::Clear { id, .. } => (false, Some(id.clone()), None, None),
        };
        let owner = is_show
            .then(|| {
                raw_id
                    .as_ref()
                    .zip(client_scope.as_ref())
                    .map(|(key, (slot, profile))| NoticeOwner {
                        key: key.clone(),
                        session_id: session_id.unwrap_or_default(),
                        slot: *slot,
                        profile: profile.clone(),
                        connection_generation: conn_gen,
                    })
            })
            .flatten();
        if !apply_one(ws, vec![event], tab_ids, cx) {
            if is_show
                && let Some(raw) = raw_id
                && let Some(owner) = owner
            {
                updates.push(PendingUpdate::RejectedShow {
                    toast_id: format!("{GW_TOAST_PREFIX}{raw}"),
                    owner,
                });
            }
            continue;
        }
        changed = true;
        let toast_id = match raw_id {
            Some(raw) => {
                let id = format!("{GW_TOAST_PREFIX}{raw}");
                crate::notice_actions::link_plugin_review(ws, &id, &raw);
                id
            }
            None => format!("{GW_TOAST_PREFIX}anon-{before_seq}"),
        };
        let deadline = duration_ms
            .and_then(clamp_ttl_duration)
            .and_then(|delay| now.checked_add(delay));
        updates.push(PendingUpdate::Accepted {
            toast_id,
            deadline,
            is_show,
            owner,
        });
    }
    let has_deadline = updates.iter().any(|u| {
        matches!(
            u,
            PendingUpdate::Accepted {
                deadline: Some(_),
                ..
            }
        )
    });
    if !has_deadline && !cx.has_global::<ToastTtlState>() {
        if changed {
            cx.notify();
        }
        return;
    }
    let toasts = &ws.shell.toasts;
    let (needs_watch, to_dismiss) = cx.update_default_global::<ToastTtlState, _>(|state, _| {
        state.clear_stale_owners(entity, conn_gen);
        let mut dismissed = Vec::new();
        for update in updates {
            match update {
                PendingUpdate::Accepted {
                    toast_id,
                    deadline,
                    is_show,
                    owner,
                } => {
                    if is_show && let Some(ref current) = owner {
                        dismissed.retain(|o| o != current);
                    }
                    let prev = if let Some(at) = deadline {
                        state.arm(entity, toast_id, at, owner.clone())
                    } else {
                        state.cancel(entity, &toast_id).1
                    };
                    if is_show
                        && let Some(prev_owner) = prev
                        && Some(&prev_owner) != owner.as_ref()
                    {
                        dismissed.push(prev_owner);
                    }
                }
                PendingUpdate::RejectedShow { toast_id, owner } => {
                    dismissed.retain(|o| o != &owner);
                    if let Some(entry) = state.active.get_mut(&(entity, toast_id))
                        && entry.owner.as_ref() == Some(&owner)
                    {
                        entry.owner = None;
                    }
                }
            }
        }
        let (_, evicted) = state.prune_missing(entity, toasts);
        dismissed.extend(evicted);
        let watch = state.active.keys().any(|(eid, _)| *eid == entity)
            && !state.entities.contains_key(&entity);
        (watch, dismissed)
    });
    dismiss_owners(&to_dismiss, Some(conn_gen), live_mode, cx);
    if needs_watch {
        let weak = cx.weak_entity();
        let _release = cx.on_release(move |_, app| release_entity(entity, app));
        cx.update_default_global::<ToastTtlState, _>(|state, _| {
            state
                .entities
                .entry(entity)
                .or_insert(WatchedEntity { weak, _release });
        });
    }
    cx.update_default_global::<ToastTtlState, _>(|state, app| sync_wake(state, app));
    if changed {
        cx.notify();
    }
}

/// Cancels any pending auto-dismiss entry for `toast_id` on `cx`'s workspace
/// and releases its tracked notification owner on the matching active slot.
pub(crate) fn cancel(toast_id: &str, cx: &mut Context<WingsWorkspace>) {
    let entity = cx.entity_id();
    let mut removed = None;
    update_existing(cx, |s| {
        let (changed, owner) = s.cancel(entity, toast_id);
        removed = owner;
        changed
    });
    if let Some(owner) = removed {
        dismiss_owners(std::slice::from_ref(&owner), None, true, cx);
    }
}

fn dismiss_owners(
    owners: &[NoticeOwner],
    expected_gen: Option<u64>,
    live_mode: bool,
    app: &mut App,
) {
    if owners.is_empty() || !live_mode || !app.has_global::<ProtocolClientGlobal>() {
        return;
    }
    app.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let c = &mut g.0;
        if c.phase != Phase::Online {
            return;
        }
        let slot = c.agent_slot();
        for owner in owners {
            if expected_gen.is_none_or(|gen_id| gen_id == owner.connection_generation)
                && slot == owner.slot
                && c.profile() == owner.profile
            {
                // Sessionless notices store `""` so `Mail` releases only `NO_SESSION_OWNER`
                // instead of clearing every owner (`None`).
                c.dismiss_notification_owner(&owner.key, Some(owner.session_id.as_str()));
            }
        }
    });
}

fn release_entity(entity: EntityId, app: &mut App) {
    update_existing(app, |s| {
        s.remove_entity(entity);
        true
    });
}

fn update_existing(app: &mut App, f: impl FnOnce(&mut ToastTtlState) -> bool) {
    if app.has_global::<ToastTtlState>() {
        app.update_global::<ToastTtlState, _>(|state, app| {
            if f(state) {
                sync_wake(state, app);
            }
        });
    }
}

fn sync_wake(state: &mut ToastTtlState, app: &mut App) {
    let Some(earliest) = state.active.values().map(|e| e.deadline).min() else {
        state.next_wake = None;
        return;
    };
    if state
        .next_wake
        .as_ref()
        .is_some_and(|wake| wake.deadline <= earliest)
    {
        return;
    }
    state.next_wake_id = state.next_wake_id.wrapping_add(1).max(1);
    let wake_id = state.next_wake_id;
    let delay = earliest.saturating_duration_since(app.background_executor().now());
    let timer = app.background_executor().timer(delay);
    let task = app.spawn(async move |cx| {
        timer.await;
        cx.update(|app| flush_expired(app, wake_id));
    });
    state.next_wake = Some(ScheduledWake {
        id: wake_id,
        deadline: earliest,
        _task: task,
    });
}

fn flush_expired(app: &mut App, wake_id: u64) {
    if !app.has_global::<ToastTtlState>() {
        return;
    }
    let now = app.background_executor().now();
    let due = app.update_global::<ToastTtlState, _>(|state, _| {
        if !state.next_wake.as_ref().is_some_and(|w| w.id == wake_id) {
            return Vec::new();
        }
        state.next_wake = None;
        state.take_due(now)
    });
    let mut dead = Vec::new();
    let mut held = Vec::new();
    for item in due {
        let updated = item.weak.update(app, |ws, cx| {
            // Someone reads it, or a question hides it: look again in a second.
            if ws.shell.toast_deck.is_held() {
                return true;
            }
            if ws.shell.dismiss_toast(&item.toast_id) {
                cx.notify();
            }
            if let Some(owner) = &item.owner {
                dismiss_owners(
                    std::slice::from_ref(owner),
                    Some(ws.live.connection_generation),
                    ws.is_live_mode(),
                    cx,
                );
            }
            false
        });
        match updated {
            Ok(true) => held.push(item),
            Ok(false) => {}
            Err(_) => dead.push(item.entity),
        }
    }
    app.update_global::<ToastTtlState, _>(|state, app| {
        for item in held {
            state.arm(item.entity, item.toast_id, now + HELD_RETRY, item.owner);
        }
        for entity in dead {
            state.remove_entity(entity);
        }
        sync_wake(state, app);
    });
}

#[cfg(test)]
#[path = "toast_ttl_tests.rs"]
mod tests;
