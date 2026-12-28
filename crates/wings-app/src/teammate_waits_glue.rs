//! Host wiring for the "Waiting on teammates" (`bot_delivery.list`) strip above a
//! Bot Chat composer (`L7`), matching Hermes Desktop `6ecdb1f`
//! `plugins/hermes-bots/plugin.tsx:432` and `plugins/hermes-bots/teammate-waits.tsx`.
//!
//! All reads, polling, and actions resolve this window's `displayed_view_id` via
//! `displayed_tab` / `focus_displayed_view_guard` so pinned secondary windows stay
//! isolated from another window's `client.selected`.
//!
//! Action dispatch flows through `status_stack_controls_glue::handle_status_stack_control_action`.
//! `workspace.rs` calls `wrap_dock_foot_with_teammate_waits` between `dock_foot` and
//! `track_dock_foot` so the strip does not disturb `window_scroll_glue::dock_foot`'s `surf_h`
//! editor measurement, and `live_client.rs` calls `poll_teammate_waits` in
//! `poll_live_housekeeping` immediately after `pin_window_view`.

#[path = "agent_open_glue.rs"]
pub(crate) mod agent_open;

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wings_ui::scale::px;

use gpui::{
    BorrowAppContext, Context, Div, EntityId, Global, Hsla, ParentElement, Styled, WeakEntity,
    Window, div,
};
use wings_composer::model::ComposerAction;
use wings_composer::view::COMPOSER_MAX_WIDTH_PX;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::teammate_waits::TeammateDelivery;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::NavDestination;
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{
    displayed_tab, focus_displayed_view_guard, focus_view_guard, restore_view_guard,
};
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_glue::close_active_room;

type C<'a> = Context<'a, WingsWorkspace>;

/// Poll cadence for `bot_delivery.list`, matching Desktop `teammate-waits.tsx:194` (5 s).
pub const TEAMMATE_WAITS_POLL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_TRACKED_VIEWS: usize = 128;
const DOCK_TOP_PAD_PX: f32 = 16.0;
const STRIP_GAP_PX: f32 = 6.0;

pub(super) struct BotOpenOpts {
    pub(super) in_place: bool,
    pub(super) refresh_existing: bool,
    pub(super) label: Option<String>,
    pub(super) from_agent_card: bool,
}

pub(super) struct PendingBotOpen {
    owner: WeakEntity<WingsWorkspace>,
    pub(super) owner_id: EntityId,
    generation: u64,
    source_view_id: u64,
    source_room_key: Option<String>,
    pub(super) target: String,
    label: String,
    prev_error: String,
    from_agent_card: bool,
    toast_on_fail: bool,
}

#[derive(Default)]
pub(super) struct TeammateWaitsPollState {
    last_poll: HashMap<u64, Instant>,
    pub(super) pending_bot: Option<PendingBotOpen>,
    pub(super) remote_prep_gen: HashMap<EntityId, u64>,
}

impl Global for TeammateWaitsPollState {}

fn epoch_secs_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn roster_label(agent: &RosterAgent) -> &str {
    [
        agent.display_name.as_str(),
        agent.ui_title.as_str(),
        agent.title.as_str(),
    ]
    .into_iter()
    .map(str::trim)
    .find(|s| !s.is_empty())
    .unwrap_or("")
}

fn resolve_target_on_client(client: &Client, row: &TeammateDelivery) -> (String, bool) {
    let target = row.target.trim();
    if target.is_empty() {
        return (String::new(), false);
    }
    let label = client
        .roster_rows
        .iter()
        .find(|agent| agent.name == target)
        .map(roster_label)
        .unwrap_or("")
        .to_owned();
    (label, client.agent_available(target))
}

fn reap_dead_pending_bot(cx: &mut C<'_>) {
    let Some(is_dead) = cx
        .try_global::<TeammateWaitsPollState>()
        .and_then(|st| st.pending_bot.as_ref())
        .map(|p| p.owner.upgrade().is_none())
    else {
        return;
    };
    let still_pending = if !cx.has_global::<Pcg>() {
        false
    } else if is_dead {
        cx.update_global::<Pcg, _>(|g, _| {
            let _ = g.0.poll_bot(false);
            g.0.bot_pending().is_some()
        })
    } else {
        cx.try_global::<Pcg>()
            .is_some_and(|g| g.0.bot_pending().is_some())
    };
    if !still_pending {
        cx.update_default_global::<TeammateWaitsPollState, _>(|st, _| {
            st.pending_bot = None;
        });
    }
}

fn clear_pending_bot_for_owner(owner_id: EntityId, cx: &mut C<'_>) {
    if cx.has_global::<TeammateWaitsPollState>() {
        cx.update_global::<TeammateWaitsPollState, _>(|st, _| {
            if st
                .pending_bot
                .as_ref()
                .is_some_and(|p| p.owner_id == owner_id)
            {
                st.pending_bot = None;
            }
        });
    }
}

pub(super) fn find_open_bot_tab(client: &Client, target: &str) -> Option<usize> {
    client
        .tabs
        .iter()
        .position(|t| t.profile == target && client.bot_canonical_identity_for_tab(t).is_some())
}

fn restore_guard(prev: Option<u64>, cx: &mut C<'_>) {
    if prev.is_some() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}

fn finish_open_teammate_chat(
    ws: &mut WingsWorkspace,
    target: &str,
    prev: Option<u64>,
    next: (u64, String),
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    let (next_view_id, next_draft) = next;
    if let Some(w) = window {
        ws.begin_profile_switch_indicator(target, w, cx);
        ws.sync_live_after(w, cx);
        if !ws.shell.active_nav.is_native() {
            crate::live_bridge::native_notify::accept_switch_nav(
                cx.entity_id(),
                target,
                NavDestination::Chats,
                cx,
            );
            ws.navigate_to(NavDestination::Chats, cx.background_executor().now(), w, cx);
        }
    } else {
        ws.project_client_now(cx);
        cx.notify();
    }
    if ws.live.multi_window_pinned {
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, next_view_id, next_draft));
        if prev.is_some_and(|pv| pv != next_view_id) {
            restore_guard(prev, cx);
        }
    }
}

enum AdvanceOutcome {
    Opened {
        prev: Option<u64>,
        next: (u64, String),
    },
    StillPending,
    Failed {
        prev: Option<u64>,
    },
    Cancelled {
        still_pending: bool,
    },
}

use agent_open::{active_room_key, clear_opening_mark, other_window_displays, restore_tab_error};

fn advance_pending_bot_open(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) -> bool {
    reap_dead_pending_bot(cx);
    let owner_id = cx.entity_id();
    let Some(pending) = cx
        .try_global::<TeammateWaitsPollState>()
        .and_then(|st| st.pending_bot.as_ref())
        .filter(|p| p.owner_id == owner_id)
        .map(|p| {
            (
                p.generation,
                p.source_view_id,
                p.source_room_key.clone(),
                p.target.clone(),
                p.label.clone(),
                p.prev_error.clone(),
                p.from_agent_card,
                p.toast_on_fail,
            )
        })
    else {
        return false;
    };
    let (generation, source_view_id, source_room, target, label, prev_error, from_card, toast_fail) =
        pending;
    if !cx.has_global::<Pcg>() {
        clear_pending_bot_for_owner(owner_id, cx);
        clear_opening_mark(ws, Some(&target));
        return false;
    }
    let is_remote = wings_protocol::remote_owner::is_remote(&target);
    let connected = is_remote || ws.connection_mode == ConnectionMode::Connected;
    let displayed = displayed_view_id(ws);
    let same_place = ws.is_live_mode()
        && ws.live.connection_generation == generation
        && ws.shell.active_nav.is_native()
        && displayed.is_none_or(|vid| vid == source_view_id)
        && active_room_key(ws) == source_room;
    let allowed = same_place && connected;
    if allowed {
        ws.flush_live_draft_now(cx);
    }
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let unbound_moved = displayed.is_none()
            && client.tabs.get(client.selected).map(|t| t.view_id) != Some(source_view_id);
        if !allowed || unbound_moved {
            let _ = client.poll_bot(false);
            return AdvanceOutcome::Cancelled {
                still_pending: client.bot_pending().is_some(),
            };
        }
        let Some((_, prev)) = focus_view_guard(client, source_view_id) else {
            let _ = client.poll_bot(false);
            return AdvanceOutcome::Cancelled {
                still_pending: client.bot_pending().is_some(),
            };
        };
        if client.poll_bot(true)
            && let Some(next) = client
                .tabs
                .get(client.selected)
                .map(|t| (t.view_id, t.draft.clone()))
        {
            return AdvanceOutcome::Opened { prev, next };
        }
        if client.bot_pending() == Some(target.as_str()) {
            restore_view_guard(client, prev);
            AdvanceOutcome::StillPending
        } else {
            if toast_fail {
                restore_tab_error(client, source_view_id, &prev_error);
            }
            AdvanceOutcome::Failed { prev }
        }
    });
    match outcome {
        AdvanceOutcome::Opened { prev, next } => {
            clear_pending_bot_for_owner(owner_id, cx);
            clear_opening_mark(ws, Some(&target));
            close_active_room(ws, cx);
            ws.group_chats.sidebar.selected_key = None;
            crate::live_bridge::native_notify::accept_switch_origin(ws, owner_id, &target, cx);
            if from_card {
                crate::default_agent::note_pick(owner_id, cx);
            }
            finish_open_teammate_chat(ws, &target, prev, next, window, cx);
            true
        }
        AdvanceOutcome::StillPending => false,
        AdvanceOutcome::Failed { prev } => {
            clear_pending_bot_for_owner(owner_id, cx);
            clear_opening_mark(ws, Some(&target));
            if toast_fail {
                agent_open::toast_open_failed(ws, &label, !connected || is_remote, cx);
            }
            ws.project_client_now(cx);
            cx.notify();
            restore_guard(prev, cx);
            toast_fail
        }
        AdvanceOutcome::Cancelled { still_pending } => {
            if !still_pending {
                clear_pending_bot_for_owner(owner_id, cx);
            }
            clear_opening_mark(ws, Some(&target));
            if same_place && !connected && toast_fail {
                agent_open::toast_open_failed(ws, &label, true, cx);
                return true;
            }
            cx.notify();
            false
        }
    }
}

fn poll_teammate_waits_at(ws: &mut WingsWorkspace, now: Instant, cx: &mut C<'_>) -> bool {
    let opened = advance_pending_bot_open(ws, None, cx);
    if !ws.is_live_mode()
        || ws.connection_mode != ConnectionMode::Connected
        || !cx.has_global::<Pcg>()
    {
        return opened;
    }
    let displayed = displayed_view_id(ws);
    let Some((view_id, prev)) = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(client, displayed)?;
        let tab = client.tabs.get(idx)?;
        let eligible = tab.bot_root.is_some()
            && !tab.teammate_waits_unsupported
            && client.phase_for(tab) == Phase::Online
            && !client.opening_tab(tab.view_id)
            && !tab.retry;
        if !eligible {
            restore_view_guard(client, prev);
            return None;
        }
        Some((tab.view_id, prev))
    }) else {
        return opened;
    };
    let throttled = cx
        .try_global::<TeammateWaitsPollState>()
        .and_then(|st| st.last_poll.get(&view_id).copied())
        .is_some_and(|last| now.saturating_duration_since(last) < TEAMMATE_WAITS_POLL_INTERVAL);
    if throttled {
        restore_guard(prev, cx);
        return opened;
    }
    let sent = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let sent = client.poll_teammate_waits();
        restore_view_guard(client, prev);
        sent
    });
    if sent {
        cx.update_default_global::<TeammateWaitsPollState, _>(|st, _| {
            if st.last_poll.len() >= MAX_TRACKED_VIEWS {
                st.last_poll.clear();
            }
            st.last_poll.insert(view_id, now);
        });
    }
    opened || sent
}

fn dismiss_failed_delivery(ws: &mut WingsWorkspace, delivery_id: &str, cx: &mut C<'_>) -> bool {
    let id = delivery_id.trim();
    if id.is_empty() || !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let dismissed = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let Some((idx, prev)) = focus_displayed_view_guard(client, displayed) else {
            return false;
        };
        let is_failed = client.tabs.get(idx).is_some_and(|tab| {
            tab.bot_root.is_some()
                && tab
                    .teammate_waits
                    .iter()
                    .any(|row| row.delivery_id == id && row.state == "failed")
        });
        let changed = if is_failed && !client.dismissed_deliveries.contains(id) {
            client.dismiss_delivery(id);
            true
        } else {
            false
        };
        restore_view_guard(client, prev);
        changed
    });
    if dismissed {
        cx.notify();
    }
    dismissed
}

enum ColdStart {
    Blocked,
    Opened {
        prev: Option<u64>,
        next: (u64, String),
    },
    Pending {
        source_view_id: u64,
    },
    Failed {
        prev: Option<u64>,
    },
}

/// Opens a teammate's chat from the strip above a Bot Chat.
fn open_teammate_chat(
    ws: &mut WingsWorkspace,
    target_profile: &str,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) -> bool {
    let displayed = displayed_view_id(ws);
    let from_bot_chat = cx
        .try_global::<Pcg>()
        .is_some_and(|g| displayed_tab(&g.0, displayed).is_some_and(|tab| tab.bot_root.is_some()));
    from_bot_chat && open_bot_chat(ws, target_profile, window, cx)
}

fn open_bot_chat(
    ws: &mut WingsWorkspace,
    target_profile: &str,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) -> bool {
    open_bot_chat_with_opts(
        ws,
        target_profile,
        BotOpenOpts {
            in_place: false,
            refresh_existing: false,
            label: None,
            from_agent_card: false,
        },
        window,
        cx,
    )
}

pub(super) fn open_bot_chat_with_opts(
    ws: &mut WingsWorkspace,
    target_profile: &str,
    opts: BotOpenOpts,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) -> bool {
    let target = target_profile.trim();
    if target.is_empty() || !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    reap_dead_pending_bot(cx);
    let is_remote = wings_protocol::remote_owner::is_remote(target);
    let displayed = displayed_view_id(ws);
    let Some(has_open) = cx.try_global::<Pcg>().and_then(|g| {
        let client = &g.0;
        let open_now = find_open_bot_tab(client, target).is_some();
        let reachable = client.agent_available(target)
            || (is_remote && wings_protocol::remote_owner::account(target).is_some());
        (displayed_tab(client, displayed).is_some() && (open_now || reachable)).then_some(open_now)
    }) else {
        return false;
    };
    let owner_id = cx.entity_id();
    if has_open {
        agent_open::cancel(ws, cx);
        close_active_room(ws, cx);
        ws.group_chats.sidebar.selected_key = None;
        ws.flush_live_draft_now(cx);
        let outcome = cx.update_global::<Pcg, _>(|g, _| {
            let client = &mut g.0;
            let idx = find_open_bot_tab(client, target)?;
            let prev = client.tabs.get(client.selected).map(|t| t.view_id);
            client.select(idx);
            if client.phase == Phase::Lost {
                client.reconnect();
            } else if opts.refresh_existing {
                client.refresh_bot_when_idle(idx);
            }
            let next = client
                .tabs
                .get(client.selected)
                .map(|t| (t.view_id, t.draft.clone()))?;
            Some((prev, next))
        });
        if let Some((prev, next)) = outcome {
            if opts.from_agent_card {
                crate::default_agent::note_pick(owner_id, cx);
            }
            finish_open_teammate_chat(ws, target, prev, next, window, cx);
            return true;
        }
    }
    if !is_remote && ws.connection_mode != ConnectionMode::Connected {
        return false;
    }
    let gen_id = ws.live.connection_generation;
    let source_room = active_room_key(ws);
    let existing = cx.try_global::<TeammateWaitsPollState>().and_then(|st| {
        st.pending_bot.as_ref().map(|p| {
            (
                p.owner.clone(),
                p.owner_id,
                p.generation,
                p.source_view_id,
                p.source_room_key.clone(),
                p.target.clone(),
            )
        })
    });
    if let Some((p_weak, p_owner, p_gen, p_src, p_room, p_target)) = existing {
        if p_owner != owner_id
            && cx
                .try_global::<Pcg>()
                .is_some_and(|g| g.0.bot_pending().is_some())
        {
            if !opts.from_agent_card {
                return false;
            }
            let old_target = p_target.clone();
            cx.defer(move |cx| {
                let _ = p_weak.update(cx, |prev_ws, cx| {
                    clear_opening_mark(prev_ws, Some(&old_target));
                    cx.notify();
                });
            });
        }
        if p_owner == owner_id
            && p_gen == gen_id
            && p_target == target
            && displayed.is_none_or(|v| v == p_src)
            && p_room == source_room
        {
            if !opts.in_place {
                cx.update_global::<Pcg, _>(|g, _| {
                    let _ = g.0.start_bot_mode(target, false);
                });
            }
            let _ = advance_pending_bot_open(ws, window, cx);
            return true;
        }
    }
    ws.flush_live_draft_now(cx);
    let shared_source = opts.in_place
        && ws.live.multi_window_pinned
        && displayed.is_some_and(|v| {
            crate::window_tabs::view_held(owner_id, v, true, cx)
                || window.as_ref().is_some_and(|w| {
                    other_window_displays(w.window_handle().window_id(), owner_id, v, cx)
                })
        });
    let effective_in_place = opts.in_place && !shared_source;
    let toast_on_fail = opts.label.is_some();
    let label = opts.label.unwrap_or_else(|| target.to_owned());
    let (outcome, prev_error) = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let Some((idx, prev)) = focus_displayed_view_guard(client, displayed) else {
            return (ColdStart::Blocked, String::new());
        };
        let Some((source_view_id, prev_err)) =
            client.tabs.get(idx).map(|t| (t.view_id, t.error.clone()))
        else {
            restore_view_guard(client, prev);
            return (ColdStart::Blocked, String::new());
        };
        if !client.start_bot_mode(target, effective_in_place) {
            restore_view_guard(client, prev);
            return (ColdStart::Blocked, String::new());
        }
        if client.poll_bot(true)
            && let Some(next) = client
                .tabs
                .get(client.selected)
                .map(|t| (t.view_id, t.draft.clone()))
        {
            return (ColdStart::Opened { prev, next }, prev_err);
        }
        if client.bot_pending() == Some(target) {
            restore_view_guard(client, prev);
            (ColdStart::Pending { source_view_id }, prev_err)
        } else {
            if toast_on_fail {
                restore_tab_error(client, source_view_id, &prev_err);
            }
            (ColdStart::Failed { prev }, prev_err)
        }
    });
    match outcome {
        ColdStart::Blocked => false,
        ColdStart::Pending { source_view_id } => {
            let owner = cx.entity().downgrade();
            cx.update_default_global::<TeammateWaitsPollState, _>(|st, _| {
                st.pending_bot = Some(PendingBotOpen {
                    owner,
                    owner_id,
                    generation: gen_id,
                    source_view_id,
                    source_room_key: source_room,
                    target: target.to_owned(),
                    label,
                    prev_error,
                    from_agent_card: opts.from_agent_card,
                    toast_on_fail,
                });
            });
            if opts.from_agent_card {
                ws.workspace.sidebar.opening_agent_chat = Some(target.to_owned());
                ws.dismiss_sidebar_menus();
                cx.notify();
            }
            true
        }
        ColdStart::Opened { prev, next } => {
            clear_pending_bot_for_owner(owner_id, cx);
            clear_opening_mark(ws, Some(target));
            close_active_room(ws, cx);
            ws.group_chats.sidebar.selected_key = None;
            if opts.from_agent_card {
                crate::default_agent::note_pick(owner_id, cx);
            }
            finish_open_teammate_chat(ws, target, prev, next, window, cx);
            true
        }
        ColdStart::Failed { prev } => {
            clear_pending_bot_for_owner(owner_id, cx);
            clear_opening_mark(ws, Some(target));
            ws.project_client_now(cx);
            cx.notify();
            restore_guard(prev, cx);
            false
        }
    }
}

fn render_strip_at(
    ws: &WingsWorkspace,
    now_secs: f64,
    theme: &Theme,
    cx: &mut C<'_>,
) -> Option<Div> {
    if !ws.is_live_mode() {
        return None;
    }
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = displayed_tab(client, displayed_view_id(ws))?;
    if tab.bot_root.is_none()
        || tab.teammate_waits_unsupported
        || tab.teammate_waits.is_empty()
        || matches!(client.phase_for(tab), Phase::Lost | Phase::Connecting)
    {
        return None;
    }
    let entity = cx.entity().downgrade();
    ComposerAction::render_teammate_waits_strip(
        &tab.teammate_waits,
        &client.dismissed_deliveries,
        tab.teammate_waits_stale,
        now_secs,
        &|row| resolve_target_on_client(client, row),
        theme,
        move |action, window, app| {
            let _ = entity.update(app, |ws, cx| {
                ws.handle_composer_action_in(action, window, cx);
            });
        },
    )
}

impl WingsWorkspace {
    /// Advances any pending canonical Bot Chat open owned by this window, even while hidden so a
    /// settled/cancelled lookup never leaves a spinner or subscription stranded.
    pub(crate) fn poll_pending_bot_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let opened = advance_pending_bot_open(self, Some(window), cx);
        let flushed = cx.has_global::<Pcg>()
            && cx.update_global::<Pcg, _>(|g, _| g.0.flush_deferred_bot_refreshes());
        opened || flushed
    }

    /// Polls `bot_delivery.list` for this window's displayed Bot Chat tab at most once
    /// every `TEAMMATE_WAITS_POLL_INTERVAL` (5 s). Returns `true` when an RPC was sent.
    pub fn poll_teammate_waits(&mut self, cx: &mut Context<Self>) -> bool {
        poll_teammate_waits_at(self, cx.background_executor().now(), cx)
    }

    /// Handles encoded teammate-wait `Open` and `Dismiss` actions. Returns `true` when
    /// `action` was a teammate-wait action and `false` otherwise.
    pub fn handle_teammate_wait_action(
        &mut self,
        action: &ComposerAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(target) = action.decode_encoded_payload(ComposerAction::TEAMMATE_WAIT_OPEN) {
            let _ = open_teammate_chat(self, target, window, cx);
            return true;
        }
        if let Some(id) = action.decode_encoded_payload(ComposerAction::TEAMMATE_WAIT_DISMISS) {
            let _ = dismiss_failed_delivery(self, id, cx);
            return true;
        }
        false
    }

    /// Stacks the "Waiting on teammates" card above a `window_scroll_glue::dock_foot`
    /// container without wrapping the inner `composer`, keeping `dock_foot`'s `surf_h`
    /// measurement scoped strictly to the original editor surface seam while
    /// `track_dock_foot` measures the combined footer height. Returns `foot` untouched
    /// when no unsettled teammate deliveries are visible. Never mutates GPUI globals.
    pub fn wrap_dock_foot_with_teammate_waits(
        &self,
        foot: Div,
        bg: Hsla,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(strip) = render_strip_at(self, epoch_secs_now(), theme, cx) else {
            return foot;
        };
        let gutter = px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER);
        let strip_row = div()
            .flex_none()
            .w_full()
            .flex()
            .justify_center()
            .px(gutter)
            .pt(px(DOCK_TOP_PAD_PX))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(px(COMPOSER_MAX_WIDTH_PX))
                    .child(strip),
            );
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .bg(bg)
            .child(strip_row)
            .child(foot.pt(px(STRIP_GAP_PX)))
    }
}

#[cfg(test)]
#[path = "teammate_waits_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "agent_open_tests.rs"]
mod agent_open_tests;
