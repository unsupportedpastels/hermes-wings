//! Owner-scoped `groups.{capabilities,list_all,create,disband}` wiring and modal glue (`QA-8` Part 2).
//!
//! All state lives on [`WingsWorkspace`] inside [`GroupChatController`] (never a global static).
//! Async completions are fenced by connection, scope, and dialog generations plus single-flight
//! tokens; offline and test-isolation guards suppress outbound RPCs.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, AppContext, Context, Div, Entity, FocusHandle, Focusable, Subscription, Window};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::groups::{CanonicalRoom, GroupCapabilities};
use wings_sidebar::agents::agents_extra::should_show_new_group_chat_action;
use wings_sidebar::group_chat_section::{
    GroupChatAction, GroupChatActionHandler, GroupChatSidebarState, group_chat_action_handler,
};
use wings_sidebar::model::{SidebarAction, SidebarActionHandler};
use wings_sidebar::view::render_sidebar_with_search;
use wings_ui::Theme;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::subagent_sidebar_sync as sss;
use crate::plugin_decisions::bot_mode_enabled;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_dialog::{
    CreateGroupChatState, DisbandGroupChatState, GroupCapabilityStatus, SingleFlightSlot,
    build_candidates, render_create_group_dialog, render_disband_group_dialog,
};
use crate::workspace_mutations::norm_profile;

#[path = "group_chat_modals.rs"]
mod modals;
#[path = "group_chat_peer_link.rs"]
mod peer_link;
#[path = "group_chat_peers.rs"]
mod peers;
#[path = "group_chat_room.rs"]
mod room;
#[path = "group_chat_room_view.rs"]
mod room_view;
#[path = "group_chat_rpc.rs"]
mod rpc;

pub(crate) use modals::{
    attach_all_modals, dismiss_or_transient, dismiss_room_menu, dismiss_room_selection_menu,
    handle_key_down, has_room_menu, has_room_modal, has_room_selection_menu,
};
pub(crate) use peers::target_text;
#[cfg(test)]
pub(crate) use room::PreparedSend;
#[cfg(test)]
pub(crate) fn set_test_live(on: bool) {
    room::TEST_LIVE.set(on);
}
#[cfg(test)]
pub(crate) fn send_room_message_for_test(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    room::send_room_message(ws, cx)
}
#[cfg(test)]
pub(crate) fn drop_paths_for_test(
    ws: &mut WingsWorkspace,
    expected_gen: u64,
    paths: Vec<std::path::PathBuf>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    room_view::attachments::drop_paths(ws, expected_gen, paths, cx)
}
#[cfg(test)]
pub(crate) fn enable_upload_for_test(ws: &mut WingsWorkspace) {
    ws.group_chats.last_capabilities = Some(room_view::attachments::tests::caps(
        &[wings_protocol::groups::attachments::METHOD_GROUPS_ATTACHMENT_UPLOAD],
        None,
    ));
}
#[cfg(test)]
pub(crate) fn has_saved_scroll_for_test(ws: &WingsWorkspace, key: &str) -> bool {
    ws.group_chats.saved_scroll.contains_key(key)
}
pub(crate) use room::{
    ActiveGroupRoom, close_active_room, deliver_dictation, has_active_room,
    poll_active_room_if_due, reload, stop_on_escape, waits_for_user,
};
pub(crate) use room_view::room_edit::run_asked_edit;
pub(crate) use room_view::{
    overview, render_active_room, stage_pasted_paths, with_selection_messages,
};

#[cfg(test)]
use rpc::{
    fence_for, finish_create, finish_list_page, refresh_rooms, request_capabilities,
    submit_create_unguarded, submit_disband_unguarded,
};
pub(crate) use rpc::{
    refresh_rooms_unguarded, request_capabilities_unguarded, retry_capabilities, submit_create,
    submit_disband,
};

const DEFAULT_CONNECTION_ID: &str = "local";
type GroupTarget = (u64, String, String);
type GroupScope = (GroupTarget, Option<u128>, String);

/// Owner-scoped group chat sidebar, modal, and RPC lifecycle state held by [`WingsWorkspace`].
pub(crate) struct GroupChatController {
    pub(crate) sidebar: GroupChatSidebarState,
    pub(crate) room_profiles: HashMap<String, String>,
    pub(crate) cached_rooms: HashMap<String, CanonicalRoom>,
    pub(crate) active_room: Option<ActiveGroupRoom>,
    pub(crate) create: Option<CreateGroupChatState>,
    pub(crate) disband: Option<DisbandGroupChatState>,
    pub(crate) search_input: Entity<ComposerInput>,
    pub(crate) name_input: Entity<ComposerInput>,
    pub(super) room_composer: Option<Entity<ComposerInput>>,
    pub(super) room_composer_sub: Option<Subscription>,
    room_rename: Option<room_view::RoomRenameState>,
    /// A change asked for in the sidebar, until its room is on screen.
    asked_edit: Option<room_view::room_edit::AskedEdit>,
    seen_broadcasts: Vec<String>,
    /// How far this window has read the pushes of the gateway.
    pushes_read: u64,
    pub(crate) focus_handle: FocusHandle,
    pub(super) generation: u64,
    pub(super) dialog_generation: u64,
    pub(super) list_generation: u64,
    pub(super) room_generation: u64,
    pub(super) list_flight: SingleFlightSlot,
    pub(super) caps_flight: SingleFlightSlot,
    pub(super) list_loaded: bool,
    pub(super) list_failed: bool,
    last_scope: Option<GroupScope>,
    stale_target: Option<GroupTarget>,
    pub(super) last_capabilities: Option<GroupCapabilities>,
    pub(super) saved_heights: HashMap<String, wings_transcript::windowing::SavedHeights>,
    pub(super) saved_scroll: HashMap<String, (gpui::Pixels, bool)>,
    pub(super) saved_anchor: HashMap<String, (u64, f32)>,
    peers: peers::Peers,
}

impl GroupChatController {
    pub(crate) fn inactive(&self) -> Self {
        Self::new(
            self.search_input.clone(),
            self.name_input.clone(),
            self.focus_handle.clone(),
            false,
        )
    }
    fn new(
        search_input: Entity<ComposerInput>,
        name_input: Entity<ComposerInput>,
        focus_handle: FocusHandle,
        enabled: bool,
    ) -> Self {
        Self {
            sidebar: GroupChatSidebarState {
                bot_mode_loaded: enabled,
                ..GroupChatSidebarState::default()
            },
            room_profiles: HashMap::new(),
            cached_rooms: HashMap::new(),
            active_room: None,
            create: None,
            disband: None,
            search_input,
            name_input,
            room_composer: None,
            room_composer_sub: None,
            room_rename: None,
            asked_edit: None,
            seen_broadcasts: Vec::new(),
            pushes_read: 0,
            focus_handle,
            generation: 1,
            dialog_generation: 1,
            list_generation: 1,
            room_generation: 1,
            list_flight: SingleFlightSlot::default(),
            caps_flight: SingleFlightSlot::default(),
            list_loaded: false,
            list_failed: false,
            last_scope: None,
            stale_target: None,
            last_capabilities: None,
            saved_heights: HashMap::new(),
            saved_scroll: HashMap::new(),
            saved_anchor: HashMap::new(),
            peers: peers::Peers::default(),
        }
    }

    pub(crate) fn is_renaming_room(&self) -> bool {
        self.room_rename.is_some()
    }

    pub(crate) fn disband_busy(&self) -> bool {
        self.disband
            .as_ref()
            .is_some_and(|d| d.flight.is_in_flight())
    }

    pub(super) fn bump_generations(&mut self, scope: bool) {
        if scope {
            self.generation = self.generation.wrapping_add(1).max(1);
        }
        self.dialog_generation = self.dialog_generation.wrapping_add(1).max(1);
    }

    pub(super) fn invalidate_list(&mut self, clear_failed: bool) {
        self.list_generation = self.list_generation.wrapping_add(1).max(1);
        self.list_flight.reset();
        if clear_failed {
            self.list_failed = false;
        }
    }

    fn clear_inputs(&self, cx: &mut Context<WingsWorkspace>) {
        self.search_input.update(cx, |i, cx| i.clear(cx));
        self.name_input.update(cx, |i, cx| i.clear(cx));
    }

    fn clear_inputs_mode(&self, defer: bool, cx: &mut Context<WingsWorkspace>) {
        if self.search_input.read(cx).text().is_empty()
            && self.name_input.read(cx).text().is_empty()
        {
            return;
        }
        if !defer {
            return self.clear_inputs(cx);
        }
        let (dgen, weak) = (self.dialog_generation, cx.entity().downgrade());
        cx.defer(move |cx| {
            let _ = weak.update(cx, |ws, cx| {
                if ws.group_chats.dialog_generation == dgen {
                    ws.group_chats.clear_inputs(cx);
                }
            });
        });
    }

    fn reset_state(
        &mut self,
        keep: bool,
        bot: bool,
        defer: bool,
        cx: &mut Context<WingsWorkspace>,
    ) {
        self.bump_generations(true);
        if keep {
            (self.sidebar.bot_mode_loaded, self.sidebar.selected_key) = (bot, None);
            self.sidebar.dismiss_menu();
        } else {
            let open = self.sidebar.open;
            self.sidebar = GroupChatSidebarState {
                bot_mode_loaded: bot,
                open,
                ..Default::default()
            };
            self.room_profiles.clear();
            self.cached_rooms.clear();
        }
        self.peers = peers::Peers::default();
        self.seen_broadcasts.clear();
        room::reset_for_scope(self, cx);
        (
            self.create,
            self.disband,
            self.list_loaded,
            self.last_capabilities,
        ) = (None, None, false, None);
        self.invalidate_list(true);
        self.caps_flight.reset();
        self.clear_inputs_mode(defer, cx);
    }

    /// Clears cached rooms, dialogs, capabilities, and in-flight slots on disconnect or reset.
    pub(crate) fn reset_for_offline(&mut self, cx: &mut Context<WingsWorkspace>) {
        (self.last_scope, self.stale_target) = (None, None);
        self.reset_state(false, bot_mode_enabled(), false, cx);
    }
}

fn gateway_url(ws: &WingsWorkspace, cx: &App) -> String {
    let raw = cx
        .try_global::<Pcg>()
        .map_or(ws.gateway_url.as_deref(), |g| g.0.gateway_url());
    raw.unwrap_or("").trim().trim_end_matches('/').to_owned()
}

pub(super) fn sidebar_epoch(cx: &App) -> Option<u128> {
    cx.try_global::<Pcg>().map(|g| g.0.sidebar_epoch.as_u128())
}

pub(crate) fn norm_conn(raw: &str) -> &str {
    let t = raw.trim();
    if t.is_empty() {
        DEFAULT_CONNECTION_ID
    } else {
        t
    }
}

pub(super) fn is_test_isolated() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

pub(super) fn is_offline_workspace(ws: &WingsWorkspace) -> bool {
    !ws.is_live_mode()
        || ws.options.fixture_mode
        || ws.options.state_preset.is_some()
        || ws.options.headless_smoke
}

/// Initializes a per-workspace [`GroupChatController`] and its input subscriptions.
pub(crate) fn init(cx: &mut Context<WingsWorkspace>) -> (GroupChatController, [Subscription; 2]) {
    let search =
        cx.new(|cx| ComposerInput::new(strings::BOTS_GROUP_SEARCH_TO_ADD_PLACEHOLDER, true, cx));
    let name = cx.new(|cx| {
        ComposerInput::new(strings::BOTS_GROUP_NAME_PLACEHOLDER, true, cx).with_primary_selection()
    });
    let focus = cx.focus_handle();
    let sub_search = cx.subscribe(&search, |ws, _, ev, cx| match ev {
        ComposerInputEvent::Changed(text) => {
            if let Some(st) = ws.group_chats.create.as_mut()
                && st.search_query != *text
            {
                st.search_query = text.clone();
                cx.notify();
            }
        }
        ComposerInputEvent::Escape => close_create_dialog(ws, None, cx),
        ComposerInputEvent::Submit(_) if ws.group_chats.create.is_some() => {
            let _ = submit_create(ws, cx);
        }
        _ => {}
    });
    let sub_name = cx.subscribe(&name, |ws, _, ev, cx| match ev {
        ComposerInputEvent::Changed(text) => {
            if let Some(st) = ws.group_chats.create.as_mut()
                && st.name != *text
            {
                st.name = text.clone();
                st.clear_draft_feedback();
                cx.notify();
            }
        }
        ComposerInputEvent::Submit(_) if ws.group_chats.create.is_some() => {
            let _ = submit_create(ws, cx);
        }
        ComposerInputEvent::Escape => close_create_dialog(ws, None, cx),
        _ => {}
    });
    (
        GroupChatController::new(search, name, focus, bot_mode_enabled()),
        [sub_search, sub_name],
    )
}

fn modal_covers_sidebar(ws: &WingsWorkspace) -> bool {
    ws.group_chats.create.is_some()
        || ws.group_chats.disband.is_some()
        || ws.rename.is_some()
        || ws.delete.is_some()
        || ws.deep_link_confirm.is_some()
        || ws.image_lightbox.is_open()
}

/// Returns the rendered active group chat room stage when `in_group` is `true`.
pub(crate) fn room_stage(
    ws: &WingsWorkspace,
    in_group: bool,
    theme: &Theme,
    window: &mut Window,
    cx: &Context<WingsWorkspace>,
) -> Option<gpui::AnyElement> {
    in_group
        .then(|| render_active_room(ws, theme, window, cx))
        .flatten()
}

fn sync_tooltip_suppression(ws: &mut WingsWorkspace) {
    let suppress = modal_covers_sidebar(ws);
    ws.workspace.sidebar.suppress_new_group_chat_tooltip = suppress;
    ws.group_chats.sidebar.tooltip_suppressed = suppress;
}

/// Updates `SidebarState::show_new_group_chat` strictly from `(bot_mode_loaded, rooms_empty, is_searching)`
/// and suppresses the `New group chat` tooltip while a root modal covers the sidebar.
pub(crate) fn sync_sidebar_flag(ws: &mut WingsWorkspace) {
    ws.workspace.sidebar.show_new_group_chat = should_show_new_group_chat_action(
        ws.group_chats.sidebar.bot_mode_loaded,
        ws.group_chats.sidebar.rooms.is_empty(),
        ws.workspace.sidebar.is_searching(),
    );
    sync_tooltip_suppression(ws);
}

pub(super) fn maybe_auto_refresh_rooms(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.group_chats.list_loaded
        || ws.group_chats.list_failed
        || ws.group_chats.list_flight.is_in_flight()
    {
        return false;
    }
    refresh_rooms_unguarded(ws, cx)
}

/// Synchronizes group chat scope against connection/profile changes without notifying during render.
pub(crate) fn sync_for_render(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let enabled = bot_mode_enabled();
    let online = !is_offline_workspace(ws)
        && ws.connection_mode == ConnectionMode::Connected
        && ws.workspace.is_online;
    if !online {
        let lost = !is_offline_workspace(ws)
            && cx
                .try_global::<Pcg>()
                .is_some_and(|g| g.0.phase == Phase::Lost);
        let gc = &mut ws.group_chats;
        let dirty =
            gc.last_scope.is_some() || gc.stale_target.is_some() || !gc.sidebar.rooms.is_empty();
        if !lost && dirty {
            (gc.last_scope, gc.stale_target) = (None, None);
            gc.reset_state(false, enabled, true, cx);
        } else if lost && let Some(prev) = gc.last_scope.take() {
            gc.stale_target = Some(prev.0);
            gc.reset_state(true, enabled, true, cx);
        } else {
            gc.sidebar.bot_mode_loaded = enabled;
        }
        return sync_sidebar_flag(ws);
    }
    let cid = norm_conn(&ws.workspace.connection_id).to_owned();
    let target = (ws.live.connection_generation, cid, gateway_url(ws, cx));
    let prof = norm_profile(&ws.workspace.active_profile).to_owned();
    let scope = (target, sidebar_epoch(cx), prof);
    let gc = &mut ws.group_chats;
    if gc.last_scope.as_ref() != Some(&scope) {
        let same = gc.last_scope.as_ref().is_some_and(|p| p.0 == scope.0)
            || gc.stale_target.as_ref() == Some(&scope.0);
        (gc.last_scope, gc.stale_target) = (Some(scope), None);
        gc.reset_state(same, enabled, true, cx);
    } else {
        gc.sidebar.bot_mode_loaded = enabled;
    }
    if enabled && !is_test_isolated() {
        let _ = maybe_auto_refresh_rooms(ws, cx);
        if has_active_room(ws) {
            poll_active_room_if_due(ws, cx);
        } else {
            let _ = ws.drain_group_changes(true, cx);
        }
    }
    sync_sidebar_flag(ws);
}

/// Builds the sidebar pane, preserving `OPT-5` lazy skipping and `QA-12` subagent popovers.
pub(crate) fn build_sidebar_pane(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let sb = &ws.group_chats.sidebar;
    if !(sb.bot_mode_loaded && !sb.rooms.is_empty()) {
        return sss::build_sidebar_pane(ws, theme, cx);
    }
    let pop = ws.subagent_hover.active().and_then(|h| {
        cx.try_global::<Pcg>()
            .and_then(|g| sss::build_popover_state(&g.0, &ws.workspace, h))
    });
    let weak_s = cx.entity().downgrade();
    let s_handler: SidebarActionHandler = Rc::new(move |a, w, cx| {
        let _ = weak_s.update(cx, |this, cx| this.handle_sidebar_or_hover(a, w, cx));
    });
    let weak_g = cx.entity().downgrade();
    let g_handler: GroupChatActionHandler = group_chat_action_handler(move |a, w, cx| {
        let _ = weak_g.update(cx, |this, cx| handle_group_action(this, a, w, cx));
    });
    let groups = Some((&ws.group_chats.sidebar, &g_handler));
    let input = crate::chat_search::input::element(ws);
    render_sidebar_with_search(
        &ws.workspace.sidebar,
        groups,
        theme,
        &s_handler,
        pop.as_ref(),
        input,
    )
}

/// Intercepts `SidebarAction::NewGroupChat` and clears stale group menus before forwarding.
pub(crate) fn dispatch_sidebar_or_hover(
    ws: &mut WingsWorkspace,
    action: SidebarAction,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if matches!(action, SidebarAction::NewGroupChat) {
        let _ = ws.workspace.sidebar.apply(SidebarAction::NewGroupChat);
        open_create_dialog(ws, Some(window), cx);
        return;
    }
    if matches!(
        action,
        SidebarAction::SelectSession(_)
            | SidebarAction::NewChat
            | SidebarAction::NewChatForAgent(_)
            | SidebarAction::NewChatTabForAgent(_)
    ) || (!crate::teammate_waits_glue::agent_open::uses_bot_chat(ws)
        && matches!(
            action,
            SidebarAction::SelectAgent(_) | SidebarAction::SelectAgentInNewTab(_)
        ))
    {
        let _ = room::close_active_room_silent(ws, cx);
        ws.group_chats.sidebar.selected_key = None;
        ws.group_chats.sidebar.dismiss_menu();
    } else if matches!(
        action,
        SidebarAction::OpenContextMenu { .. }
            | SidebarAction::ToggleFilterMenu
            | SidebarAction::ToggleSearch
    ) {
        ws.group_chats.sidebar.dismiss_menu();
    }
    sss::dispatch_sidebar_action(ws, action, window, cx);
}

/// Handles interactive events emitted by the `Group chats` sidebar section.
pub(crate) fn handle_group_action(
    ws: &mut WingsWorkspace,
    action: GroupChatAction,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        GroupChatAction::NewGroupChat => {
            let _ = ws.group_chats.sidebar.apply(&GroupChatAction::NewGroupChat);
            open_create_dialog(ws, Some(window), cx);
        }
        GroupChatAction::DisbandRoom(room_id) => {
            let _ = ws.group_chats.sidebar.dismiss_menu();
            open_disband_dialog(ws, &room_id, Some(window), cx);
        }
        GroupChatAction::OpenRoom(key) => {
            crate::teammate_waits_glue::agent_open::cancel(ws, cx);
            ws.workspace.sidebar.bot_chat_focus = wings_sidebar::model::BotChatFocus::Live(None);
            let _ = ws.dismiss_sidebar_menus();
            let _ = ws.subagent_hover.clear();
            ws.workspace
                .sidebar
                .visit_all_rows_mut(|row| row.selected = false);
            ws.group_chats.asked_edit = None;
            room::open_room_by_key(ws, &key, Some(window), cx);
        }
        GroupChatAction::EditRoom(key, edit) => {
            let _ = ws.group_chats.sidebar.dismiss_menu();
            handle_group_action(ws, GroupChatAction::OpenRoom(key.clone()), window, cx);
            ws.group_chats.asked_edit = Some(room_view::room_edit::AskedEdit::new(key, edit));
        }
        other => {
            if ws.group_chats.sidebar.apply(&other) {
                cx.notify();
            }
        }
    }
}

/// Opens `CreateGroupChatDialog` and probes `groups.capabilities` when live and unguarded.
pub(crate) fn open_create_dialog(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.delete.as_ref().is_some_and(|d| d.busy) || ws.group_chats.disband_busy() {
        return;
    }
    ws.dismiss_sidebar_menus();
    ws.group_chats.sidebar.dismiss_menu();
    let _ = ws.subagent_hover.clear();
    (
        ws.rename,
        ws.delete,
        ws.group_chats.disband,
        ws.group_chats.create,
        ws.group_chats.room_rename,
    ) = (None, None, None, None, None);
    ws.group_chats.bump_generations(false);
    ws.group_chats.caps_flight.reset();
    ws.group_chats.clear_inputs(cx);

    let online = !is_offline_workspace(ws) && ws.connection_mode == ConnectionMode::Connected;
    if online {
        ws.group_chats.list_failed = false;
    }
    let conn = norm_conn(&ws.workspace.connection_id).to_owned();
    let cached = online
        .then(|| ws.group_chats.last_capabilities.clone())
        .flatten();
    let agents: Vec<_> = ws
        .workspace
        .sidebar
        .visible_agents()
        .into_iter()
        .cloned()
        .collect();
    let seatable = cached.as_ref().and_then(|c| c.seatable_profiles.as_deref());
    let candidates = build_candidates(
        &agents,
        &ws.workspace.sidebar.fleet_groups,
        Some(&conn),
        seatable,
    );
    let existing_names = ws
        .group_chats
        .sidebar
        .rooms
        .iter()
        .map(|r| r.name.clone())
        .collect();
    let probe = online && !is_test_isolated();
    let capability = match cached {
        Some(caps) => GroupCapabilityStatus::Ready(caps),
        None if probe => GroupCapabilityStatus::Checking,
        None => GroupCapabilityStatus::Unavailable,
    };
    ws.group_chats.create = Some(CreateGroupChatState {
        candidates,
        existing_names,
        active_connection_id: Some(conn),
        capability,
        ..CreateGroupChatState::default()
    });
    (
        ws.workspace.composer.focused,
        ws.workspace.sidebar.search_focused,
    ) = (false, false);
    sync_tooltip_suppression(ws);
    if let Some(w) = window {
        w.focus(&ws.group_chats.search_input.read(cx).focus_handle(cx), cx);
    }
    if probe {
        let _ = request_capabilities_unguarded(ws, cx);
    }
    cx.notify();
}

/// Closes `CreateGroupChatDialog`, resetting its single-flight slot and fencing late replies.
pub(crate) fn close_create_dialog(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(mut state) = ws.group_chats.create.take() else {
        return;
    };
    state.flight.reset();
    ws.group_chats.bump_generations(false);
    ws.group_chats.caps_flight.reset();
    ws.group_chats.clear_inputs(cx);
    sync_tooltip_suppression(ws);
    ws.restore_root_focus(window, cx);
    cx.notify();
}

pub(crate) fn toggle_candidate(
    ws: &mut WingsWorkspace,
    profile: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(st) = ws.group_chats.create.as_mut()
        && !st.flight.is_in_flight()
        && st.toggle_profile(profile)
    {
        cx.notify();
    }
}

pub(crate) fn remove_candidate(
    ws: &mut WingsWorkspace,
    profile: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(st) = ws.group_chats.create.as_mut()
        && !st.flight.is_in_flight()
        && st.remove_profile(profile)
    {
        cx.notify();
    }
}

/// Opens the destructive disband confirmation modal for `room_id`.
pub(crate) fn open_disband_dialog(
    ws: &mut WingsWorkspace,
    room_id: &str,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.delete.as_ref().is_some_and(|d| d.busy) || ws.group_chats.disband_busy() {
        return;
    }
    let Some(row) = ws
        .group_chats
        .sidebar
        .rooms
        .iter()
        .find(|r| r.room_id == room_id)
        .cloned()
    else {
        return;
    };
    let owner = ws
        .group_chats
        .room_profiles
        .get(&row.room_id)
        .cloned()
        .unwrap_or_else(|| norm_profile(&ws.workspace.active_profile).to_owned());
    ws.dismiss_sidebar_menus();
    let _ = ws.subagent_hover.clear();
    (
        ws.rename,
        ws.delete,
        ws.group_chats.create,
        ws.group_chats.room_rename,
    ) = (None, None, None, None);
    ws.group_chats.bump_generations(false);
    ws.group_chats.clear_inputs(cx);
    let display_name = row.display_name().to_owned();
    ws.group_chats.disband = Some(DisbandGroupChatState::new(
        row.room_id,
        row.key,
        display_name,
        owner,
    ));
    (
        ws.workspace.composer.focused,
        ws.workspace.sidebar.search_focused,
    ) = (false, false);
    sync_tooltip_suppression(ws);
    if let Some(w) = window {
        w.focus(&ws.group_chats.focus_handle, cx);
    }
    cx.notify();
}

/// Closes the disband confirmation modal unless a disband is in flight and `!force`.
pub(crate) fn close_disband_dialog(
    ws: &mut WingsWorkspace,
    force: bool,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !force && ws.group_chats.disband_busy() {
        return;
    }
    let Some(mut st) = ws.group_chats.disband.take() else {
        return;
    };
    st.flight.reset();
    ws.group_chats.bump_generations(false);
    sync_tooltip_suppression(ws);
    ws.restore_root_focus(window, cx);
    cx.notify();
}

#[cfg(test)]
#[path = "group_chat_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "group_chat_room_tests.rs"]
pub(crate) mod room_tests;
