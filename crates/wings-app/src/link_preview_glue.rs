//! GPUI wiring for near-viewport GitHub PR and Linear issue link-preview fetching.
//!
//! Shares one [`LinkPreviewStore`] across all workspace windows (single-flight per owner
//! and link), reads chip geometry recorded by [`wings_transcript::LinkVisibility`] without
//! scanning the whole transcript per frame, invalidates only the affected surface pane,
//! and cancels/clears everything on disconnect, sign-out, or account change.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, BorrowAppContext, Bounds, Canvas, Context, EntityId, Global, Pixels, ScrollHandle, Styled,
    Task, WeakEntity, canvas,
};
#[cfg(test)]
use wings_protocol::link_previews::LinkPreviewClient;
use wings_transcript::{
    HoverController, LinkKey, LinkKind, LinkVisibility, NEAR_VIEWPORT_MARGIN_PX,
};
use wings_ui::scale::design;

#[path = "link_preview_project.rs"]
mod project;

use self::project::{
    MAX_TRANSCRIPT_CACHE, fetch_one, hash_tuple, insert_projected_preview, matches_hover,
    norm_conn_id, parse_link_ref, remove_projected_preview, resolve_connection_for_owner,
    resolve_surface_owner, round_px,
};
use crate::link_preview_store::{
    Dispatch, FetchOutcome, GatewayKey, LinkPreviewStore, PreviewData, PreviewOwner, RequestKey,
    SyncPlan, client_clear_epoch, normalize_profile,
};
use crate::live_project::live_project_glue::clear_transcript_previews;
use crate::live_rest::{clear_link_preview_cache, link_preview_client, shared_runtime};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_glue::{ActiveGroupRoom, has_active_room};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProbeSnap {
    is_group: bool,
    vis_gen: u64,
    scroll_y_px: i32,
    vp_h_px: i32,
    conn_gen: u64,
    owner_hash: u64,
    surface_hash: u64,
    clear_epoch: u64,
}

#[derive(Default)]
struct SharedLinkPreviews {
    store: LinkPreviewStore,
    primary_gateway: Option<GatewayKey>,
    last_clear_epoch: u64,
    windows: HashMap<EntityId, WeakEntity<WingsWorkspace>>,
    window_owners: HashMap<EntityId, PreviewOwner>,
    probes: HashMap<EntityId, ProbeSnap>,
    tasks: HashMap<RequestKey, Task<()>>,
    settle_task: Option<(Instant, Task<()>)>,
    #[cfg(test)]
    test_client: Option<Arc<LinkPreviewClient>>,
    #[cfg(test)]
    test_now: Option<Instant>,
}

impl Global for SharedLinkPreviews {}

impl SharedLinkPreviews {
    fn clear_all(&mut self) {
        self.store.clear_all();
        self.primary_gateway = None;
        self.window_owners.clear();
        self.probes.clear();
        self.tasks.clear();
        self.settle_task = None;
    }

    fn sync_clear_epoch(&mut self) {
        let cur = client_clear_epoch();
        if self.last_clear_epoch != cur {
            self.clear_all();
            self.last_clear_epoch = cur;
        }
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(t) = self.test_now {
            return t;
        }
        Instant::now()
    }
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn with_shared<R>(cx: &mut App, f: impl FnOnce(&mut SharedLinkPreviews) -> R) -> R {
    if !cx.has_global::<SharedLinkPreviews>() {
        cx.set_global(SharedLinkPreviews {
            last_clear_epoch: client_clear_epoch(),
            ..Default::default()
        });
    }
    cx.update_global::<SharedLinkPreviews, R>(|g, _| {
        g.sync_clear_epoch();
        f(g)
    })
}

/// Clears all shared link previews, endpoint latches, and in-flight requests across windows.
pub(crate) fn clear_shared(cx: &mut App) {
    clear_link_preview_cache();
    let epoch = client_clear_epoch();
    if cx.has_global::<SharedLinkPreviews>() {
        cx.update_global::<SharedLinkPreviews, _>(|g, _| {
            g.clear_all();
            g.last_clear_epoch = epoch;
        });
    }
}

/// Zero-size probe mounted right after the 1:1 transcript pane so it runs after chip prepaints.
pub(crate) fn transcript_probe(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> Canvas<()> {
    if !ws.is_live_mode() {
        return noop_probe();
    }
    let owner_hash = hash_tuple((
        norm_conn_id(&ws.workspace.connection_id),
        normalize_profile(&ws.workspace.active_profile),
    ));
    let view_id = ws.live.last_timeline_rev.map(|(v, _, _)| v);
    let surface_hash = hash_tuple((view_id, ws.workspace.active_session_id.as_deref()));
    let meta = (cx.entity().downgrade(), cx.entity_id(), false);
    let ctx_bits = (ws.live.connection_generation, owner_hash, surface_hash);
    build_probe(
        meta,
        ws.chip_bounds.visibility(),
        ws.transcript_scroll.clone(),
        ctx_bits,
    )
}

/// Zero-size probe mounted right after the active group chat room's scroll container.
pub(crate) fn group_probe(
    ws: &WingsWorkspace,
    active: &ActiveGroupRoom,
    cx: &Context<WingsWorkspace>,
) -> Canvas<()> {
    if !ws.is_live_mode() {
        return noop_probe();
    }
    let owner_hash = hash_tuple((
        norm_conn_id(&active.connection_id),
        normalize_profile(&active.profile),
    ));
    let surface_hash = hash_tuple((active.room_key.as_str(), active.room_gen));
    let meta = (cx.entity().downgrade(), cx.entity_id(), true);
    let ctx_bits = (ws.live.connection_generation, owner_hash, surface_hash);
    build_probe(
        meta,
        active.chip_bounds.visibility(),
        active.scroll.handle().clone(),
        ctx_bits,
    )
}

fn noop_probe() -> Canvas<()> {
    canvas(|_, _, _| {}, |_, _, _, _| {}).size_0().flex_none()
}

fn build_probe(
    meta: (WeakEntity<WingsWorkspace>, EntityId, bool),
    vis: LinkVisibility,
    scroll: ScrollHandle,
    ctx_bits: (u64, u64, u64),
) -> Canvas<()> {
    let (weak, entity_id, is_group) = meta;
    let (conn_gen, owner_hash, surface_hash) = ctx_bits;
    canvas(
        move |_, window, cx| {
            let vp_h = design(scroll.bounds().size.height);
            let scroll_y = design(scroll.offset().y);
            let snap = ProbeSnap {
                is_group,
                vis_gen: vis.generation(),
                scroll_y_px: round_px(scroll_y),
                vp_h_px: round_px(vp_h),
                conn_gen,
                owner_hash,
                surface_hash,
                clear_epoch: client_clear_epoch(),
            };
            let prev = cx
                .try_global::<SharedLinkPreviews>()
                .and_then(|g| g.probes.get(&entity_id).copied());
            if prev == Some(snap) {
                return;
            }
            let scroll_moved = prev.is_some_and(|p| {
                p.is_group == snap.is_group
                    && p.conn_gen == snap.conn_gen
                    && p.owner_hash == snap.owner_hash
                    && p.surface_hash == snap.surface_hash
                    && p.clear_epoch == snap.clear_epoch
                    && p.vp_h_px > 0
                    && p.scroll_y_px != snap.scroll_y_px
            });
            with_shared(cx, |g| {
                g.probes.insert(entity_id, snap);
            });
            let weak = weak.clone();
            window.defer(cx, move |_, cx| {
                sync_window_deferred(&weak, is_group, scroll_moved, cx);
            });
        },
        |_, _, _, _| {},
    )
    .size_0()
    .flex_none()
}

/// Synchronizes `ws.workspace.transcript` preview maps with the active surface owner after sync.
pub(crate) fn sync_owner(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() {
        return;
    }
    let entity_id = cx.entity_id();
    let weak = cx.entity().downgrade();
    let is_group = has_active_room(ws);
    let resolved = resolve_surface_owner(ws, is_group, cx);
    let Some((owner, _)) = resolved else {
        let had = with_shared(cx, |g| {
            g.clear_window_state(entity_id);
            g.window_owners.remove(&entity_id).is_some()
        });
        if had {
            clear_transcript_previews(&mut ws.workspace);
        }
        return;
    };
    let (hydrated, owner_changed) = with_shared(cx, |g| {
        g.windows.insert(entity_id, weak);
        if !is_group {
            g.reconcile_primary_gateway(&owner.gateway);
        }
        let changed = g.window_owners.get(&entity_id) != Some(&owner);
        if !changed {
            return (Vec::new(), false);
        }
        g.window_owners.insert(entity_id, owner.clone());
        g.probes.remove(&entity_id);
        let items: Vec<(LinkKey, PreviewData)> = g
            .store
            .entries_for_owner(&owner)
            .take(MAX_TRANSCRIPT_CACHE)
            .map(|(k, d)| (k.clone(), d.clone()))
            .collect();
        (items, true)
    });
    if owner_changed {
        clear_transcript_previews(&mut ws.workspace);
        for (link, data) in hydrated {
            insert_projected_preview(&mut ws.workspace.transcript, &link, None, &data);
        }
    }
}

/// Handles a hover over a PR or Linear link chip, dispatching immediately only if missing and
/// scheduling a delayed 240ms recheck when the cached entry is stale or failed retryably.
pub(crate) fn on_hover(
    ws: &mut WingsWorkspace,
    kind: LinkKind,
    key_or_url: &str,
    token: Option<u64>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() {
        return;
    }
    let Some((canonical, url)) = parse_link_ref(kind, key_or_url) else {
        return;
    };
    let is_group = has_active_room(ws);
    let Some((owner, _)) = resolve_surface_owner(ws, is_group, cx) else {
        return;
    };
    let link = LinkKey { kind, canonical };
    let rk = RequestKey {
        owner: owner.clone(),
        link: link.clone(),
    };
    let weak = cx.entity().downgrade();
    let entity_id = cx.entity_id();
    let (cached, immediate, schedule_recheck) = with_shared(cx, |g| {
        let now = g.now();
        g.windows.insert(entity_id, weak);
        let cached = g.store.get(&rk).and_then(|e| e.data.clone());
        let immediate = g
            .store
            .request_hover(owner.clone(), link.clone(), url.clone(), false, now);
        let recheck =
            token.is_some() && immediate.is_empty() && g.store.needs_hover_recheck(&rk, now);
        (cached, immediate, recheck)
    });
    if let Some(data) = cached {
        let req = (key_or_url != link.canonical).then_some(key_or_url);
        insert_projected_preview(&mut ws.workspace.transcript, &link, req, &data);
    }
    if !immediate.is_empty() {
        dispatch_batch(immediate, cx);
    }
    if schedule_recheck && let Some(tok) = token {
        let url_owned = url;
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(HoverController::open_delay())
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.hover_ctrl.is_current(tok) || !this.is_live_mode() {
                    return;
                }
                let is_group = has_active_room(this);
                let Some((cur_owner, _)) = resolve_surface_owner(this, is_group, cx) else {
                    return;
                };
                if cur_owner != owner {
                    return;
                }
                let batch = with_shared(cx, |g| {
                    let now = g.now();
                    g.store.request_hover(cur_owner, link, url_owned, true, now)
                });
                dispatch_batch(batch, cx);
            });
        })
        .detach();
    }
}

fn sync_window_deferred(
    weak: &WeakEntity<WingsWorkspace>,
    is_group: bool,
    scroll_moved: bool,
    cx: &mut App,
) {
    let entity_id = weak.entity_id();
    let Some(snapshot) = weak
        .read_with(cx, |ws, cx| {
            if !ws.is_live_mode() {
                return Err(());
            }
            if is_group != has_active_room(ws) {
                return Err(());
            }
            let (vis, scroll, surface_id, pending_bottom_wait) = if is_group {
                let Some(active) = ws.group_chats.active_room.as_ref() else {
                    return Err(());
                };
                let sid = format!("group:{}:{}", active.room_key, active.room_gen);
                (
                    active.chip_bounds.visibility(),
                    active.scroll.handle().clone(),
                    sid,
                    false,
                )
            } else {
                let max_y = design(ws.transcript_scroll.max_offset().y);
                let off_y = design(ws.transcript_scroll.offset().y);
                let wait = ws.transcript_follow.is_pending_bottom()
                    && max_y > 0.5
                    && (max_y + off_y) > 4.0;
                let vid = ws.live.last_timeline_rev.map_or(0, |(v, _, _)| v);
                let sid = ws.workspace.active_session_id.as_deref().unwrap_or("");
                (
                    ws.chip_bounds.visibility(),
                    ws.transcript_scroll.clone(),
                    format!("chat:{vid}:{sid}"),
                    wait,
                )
            };
            let resolved = resolve_surface_owner(ws, is_group, cx);
            Ok((vis, scroll, surface_id, pending_bottom_wait, resolved))
        })
        .ok()
    else {
        return;
    };
    let Ok((vis, scroll, surface_id, pending_bottom_wait, resolved)) = snapshot else {
        with_shared(cx, |g| g.clear_window_state(entity_id));
        return;
    };
    if pending_bottom_wait {
        with_shared(cx, |g| {
            g.probes.remove(&entity_id);
        });
        return;
    }
    let vp_bounds: Bounds<Pixels> = scroll.bounds();
    if design(vp_bounds.size.height) <= 0.5 || design(vp_bounds.size.width) <= 0.5 {
        return;
    }
    let Some((owner, _)) = resolved else {
        with_shared(cx, |g| g.clear_window_state(entity_id));
        return;
    };
    let cur_scroll_y = design(scroll.offset().y);
    let links = vis.near_links(cur_scroll_y, Some(vp_bounds), NEAR_VIEWPORT_MARGIN_PX);
    let (owner_changed, hydrated, plan) = with_shared(cx, |g| {
        let now = g.now();
        g.windows.insert(entity_id, weak.clone());
        if !is_group {
            g.reconcile_primary_gateway(&owner.gateway);
        }
        let changed = g.window_owners.get(&entity_id) != Some(&owner);
        if changed {
            g.window_owners.insert(entity_id, owner.clone());
        }
        let hydrated: Vec<(LinkKey, Option<String>, PreviewData)> = if changed {
            g.store
                .entries_for_owner(&owner)
                .take(MAX_TRANSCRIPT_CACHE)
                .map(|(k, d)| (k.clone(), None, d.clone()))
                .collect()
        } else {
            links
                .iter()
                .filter_map(|l| {
                    let rk = RequestKey {
                        owner: owner.clone(),
                        link: l.key(),
                    };
                    g.store
                        .get(&rk)
                        .and_then(|e| e.data.clone())
                        .map(|d| (l.key(), Some(l.url.clone()), d))
                })
                .collect()
        };
        let plan = g.store.update_window(
            entity_id.as_u64(),
            owner,
            surface_id,
            links,
            scroll_moved,
            now,
        );
        (changed, hydrated, plan)
    });
    let _ = weak.update(cx, |ws, cx| {
        let mut inserted_any = false;
        if owner_changed {
            clear_transcript_previews(&mut ws.workspace);
        }
        for (link, url, data) in &hydrated {
            if insert_projected_preview(&mut ws.workspace.transcript, link, url.as_deref(), data) {
                inserted_any = true;
            }
        }
        if owner_changed || inserted_any {
            invalidate_surface(ws, is_group, cx);
        }
    });
    apply_plan(plan, cx);
}

fn apply_plan(plan: SyncPlan, cx: &mut App) {
    if !plan.dispatch.is_empty() {
        dispatch_batch(plan.dispatch, cx);
    }
    if let Some(wake_at) = plan.next_settle_at {
        schedule_settle(wake_at, cx);
    }
}

fn schedule_settle(wake_at: Instant, cx: &mut App) {
    let already_earlier = cx
        .try_global::<SharedLinkPreviews>()
        .and_then(|g| g.settle_task.as_ref().map(|(t, _)| *t))
        .is_some_and(|t| t <= wake_at);
    if already_earlier {
        return;
    }
    let delay = wake_at.saturating_duration_since(with_shared(cx, |g| g.now()));
    let delay = delay.max(Duration::from_millis(1));
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            let plan = with_shared(cx, |g| {
                g.settle_task = None;
                let now = g.now();
                g.store.flush_settled(now)
            });
            apply_plan(plan, cx);
        });
    });
    with_shared(cx, |g| {
        g.settle_task = Some((wake_at, task));
    });
}

fn dispatch_batch(batch: Vec<Dispatch>, cx: &mut App) {
    for item in batch {
        spawn_dispatch(item, cx);
    }
}

fn spawn_dispatch(item: Dispatch, cx: &mut App) {
    let Some(conn) = resolve_connection_for_owner(&item.key.owner, cx) else {
        let res = with_shared(cx, |g| {
            // Drop wants for the offline/resting owner before completing as Cancelled
            // so rebuild_waiting cannot immediately re-dispatch the same key.
            let owner = &item.key.owner;
            g.window_owners.retain(|id, o| {
                let keep = o != owner;
                if !keep {
                    g.probes.remove(id);
                }
                keep
            });
            g.store.clear_owner_wants(owner);
            let now = g.now();
            g.store
                .complete(item.epoch, item.key, FetchOutcome::Cancelled, now)
        });
        dispatch_batch(res.next, cx);
        return;
    };
    let client = with_shared(cx, |g| {
        #[cfg(test)]
        if let Some(c) = g.test_client.clone() {
            return Some(c);
        }
        let _ = g;
        link_preview_client().ok()
    });
    let Some(client) = client else {
        let res = with_shared(cx, |g| {
            let now = g.now();
            g.store
                .complete(item.epoch, item.key, FetchOutcome::RetryableError, now)
        });
        dispatch_batch(res.next, cx);
        return;
    };
    let Some(rt) = shared_runtime() else {
        let res = with_shared(cx, |g| {
            let now = g.now();
            g.store
                .complete(item.epoch, item.key, FetchOutcome::RetryableError, now)
        });
        dispatch_batch(res.next, cx);
        return;
    };
    let key_for_task = item.key.clone();
    let url = item.url.clone();
    let epoch = item.epoch;
    let bypass = item.bypass_client_cache;
    let (tx, rx) = async_channel::bounded(1);
    let handle = rt.spawn(async move {
        let out = fetch_one(&client, &conn, key_for_task.link, &url, bypass).await;
        let _ = tx.try_send(out);
    });
    let task_key = item.key.clone();
    let task = cx.spawn(async move |cx| {
        let _guard = AbortOnDrop(handle);
        let outcome = rx.recv().await.unwrap_or(FetchOutcome::Cancelled);
        cx.update(|cx| on_fetch_complete(epoch, item.key, item.url, outcome, cx));
    });
    with_shared(cx, |g| {
        if g.store.epoch() == epoch {
            g.tasks.insert(task_key, task);
        }
    });
}

fn on_fetch_complete(
    epoch: u64,
    key: RequestKey,
    url: String,
    outcome: FetchOutcome,
    cx: &mut App,
) {
    let (accepted, visual_changed, data_now, next, targets) = with_shared(cx, |g| {
        if g.store.epoch() == epoch {
            g.tasks.remove(&key);
        }
        let now = g.now();
        let res = g.store.complete(epoch, key.clone(), outcome, now);
        if !res.accepted {
            return (false, false, None, Vec::new(), Vec::new());
        }
        let data_now = g.store.get(&key).and_then(|e| e.data.clone());
        let mut dead = Vec::new();
        let mut targets = Vec::new();
        for (&id, weak) in &g.windows {
            if weak.upgrade().is_none() {
                dead.push(id);
            } else {
                targets.push((id, weak.clone()));
            }
        }
        for id in dead {
            g.windows.remove(&id);
            g.window_owners.remove(&id);
            g.probes.remove(&id);
            g.store.clear_window(id.as_u64());
        }
        (true, res.visual_changed, data_now, res.next, targets)
    });
    if !accepted {
        return;
    }
    for (_, weak) in targets {
        let _ = weak.update(cx, |ws, cx| {
            apply_reply_to_window(ws, &key, &url, data_now.as_ref(), visual_changed, cx);
        });
    }
    dispatch_batch(next, cx);
}

fn apply_reply_to_window(
    ws: &mut WingsWorkspace,
    key: &RequestKey,
    url: &str,
    data: Option<&PreviewData>,
    visual_changed: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() {
        return;
    }
    let is_group = has_active_room(ws);
    let Some((cur_owner, _)) = resolve_surface_owner(ws, is_group, cx) else {
        return;
    };
    if cur_owner != key.owner {
        return;
    }
    let tr = &mut ws.workspace.transcript;
    let map_changed = match data {
        Some(d) => insert_projected_preview(tr, &key.link, Some(url), d),
        None => remove_projected_preview(tr, &key.link, Some(url)),
    };
    if !(visual_changed || map_changed) {
        return;
    }
    let hovering = matches_hover(&ws.workspace.transcript.active_hover, &key.link);
    let rendered = if is_group {
        ws.group_chats
            .active_room
            .as_ref()
            .is_some_and(|a| a.chip_bounds.visibility().contains_rendered(&key.link))
    } else {
        ws.chip_bounds.visibility().contains_rendered(&key.link)
    };
    if rendered || hovering {
        invalidate_surface(ws, is_group, cx);
    }
}

fn invalidate_surface(ws: &mut WingsWorkspace, is_group: bool, cx: &mut Context<WingsWorkspace>) {
    if is_group {
        if let Some(active) = ws.group_chats.active_room.as_ref() {
            active.history.update(cx, |part, cx| part.invalidate(cx));
        }
    } else {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    }
}

impl SharedLinkPreviews {
    fn clear_window_state(&mut self, entity_id: EntityId) {
        self.probes.remove(&entity_id);
        self.store.clear_window(entity_id.as_u64());
    }

    fn reconcile_primary_gateway(&mut self, gw: &GatewayKey) {
        if let Some(prev) = self.primary_gateway.as_ref()
            && prev != gw
        {
            let windows = std::mem::take(&mut self.windows);
            clear_link_preview_cache();
            self.clear_all();
            self.last_clear_epoch = client_clear_epoch();
            self.windows = windows;
        }
        self.primary_gateway = Some(gw.clone());
    }
}

#[cfg(test)]
fn has_test_client(cx: &App) -> bool {
    cx.try_global::<SharedLinkPreviews>()
        .is_some_and(|g| g.test_client.is_some())
}

#[cfg(test)]
pub(crate) fn set_test_client(client: Option<Arc<LinkPreviewClient>>, cx: &mut App) {
    with_shared(cx, |g| g.test_client = client);
}

#[cfg(test)]
pub(crate) fn set_test_now(now: Option<Instant>, cx: &mut App) {
    with_shared(cx, |g| g.test_now = now);
}

#[cfg(test)]
#[path = "link_preview_glue_tests.rs"]
mod tests;
