//! Sidebar agent-card open flow: canonical `"Bot Chat"` lookup/reuse, remote dialing,
//! navigation cancellation, error toasts, and live Bot Chat focus projection.
//!
//! Matches Hermes Desktop `584faae` (`simplified-bot-chat-row.tsx:132-143`,
//! `plugins/hermes-bots/roster-actions.ts:795-959`, `canonical-chat.ts:339-388`).

use gpui::{App, BorrowAppContext, Context, EntityId, Window};
use wings_i18n::agent_menu as copy;
use wings_i18n::generated::strings as s;
use wings_protocol::core::Client;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::remote_owner;
use wings_shell::model::{NavDestination, ToastTone as Tone};
use wings_sidebar::fleet_state::FleetAction;
use wings_sidebar::model::{BotChatFocus, SidebarAction, decode_fleet_agent_target};

use super::{BotOpenOpts, TeammateWaitsPollState, find_open_bot_tab, open_bot_chat_with_opts};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::plugin_decisions::bot_mode_enabled;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_mutations::group_chat_glue::has_active_room;

type C<'a> = Context<'a, WingsWorkspace>;

/// Returns whether a sidebar agent open in `ws` routes through the canonical Bot Chat path.
pub(crate) fn uses_bot_chat(ws: &WingsWorkspace) -> bool {
    ws.is_live_mode() && bot_mode_enabled()
}

/// Switches profile via the profile-switch path (`Client::new_agent_tab`), preserving Desktop's
/// `selectProfile` / `ensureGatewayProfile` behavior for profile shortcuts, `/profile`, and wake.
pub(crate) fn switch_profile(
    ws: &mut WingsWorkspace,
    profile: String,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let probe = SidebarAction::SelectAgent(profile.clone());
    if crate::saved_sidebar::holds(ws, &probe, cx) {
        return;
    }
    cancel(ws, cx);
    let prev_edit = ws.active_edit_scope();
    ws.open_agent(profile, false, window, cx);
    crate::narrow_glue::chat_chosen(ws);
    ws.clear_edit_if_scope_changed(&prev_edit);
}

/// Cancels any pending Bot Chat open on explicit sidebar navigation and returns whether the action
/// targets a chat view (for narrow-layout sidebar auto-close).
pub(crate) fn before_sidebar_action(
    ws: &mut WingsWorkspace,
    action: &SidebarAction,
    cx: &mut C<'_>,
) -> bool {
    if matches!(
        action,
        SidebarAction::SelectSession(_)
            | SidebarAction::OpenSessionInNewTab(_)
            | SidebarAction::NewChat
            | SidebarAction::NewChatForAgent(_)
            | SidebarAction::NewChatTabForAgent(_)
            | SidebarAction::NewAgent
    ) {
        cancel(ws, cx);
    }
    matches!(
        action,
        SidebarAction::SelectSession(_)
            | SidebarAction::OpenSessionInNewTab(_)
            | SidebarAction::SelectAgent(_)
            | SidebarAction::SelectAgentInNewTab(_)
            | SidebarAction::NewChat
    )
}

/// Opens `target`'s canonical `"Bot Chat"` from an agent card, hidden tray, waiting row, or
/// `"Open in new tab"` menu entry (`in_place = false` keeps the current tab open beside it).
pub(crate) fn open(
    ws: &mut WingsWorkspace,
    target: String,
    in_place: bool,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    if !ws.is_live_mode() {
        ws.open_agent(target, false, window, cx);
        return;
    }
    if !bot_mode_enabled() {
        ws.open_agent(target, !in_place, window, cx);
        return;
    }
    let closed = ws.workspace.sidebar.close_filter_menu();
    ws.cancel_voice();
    let label = crate::agent_meta_glue::label_of(ws, &target);
    if !ws.shell.active_nav.is_native() {
        ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), window, cx);
    }
    if let Some(machine) = decode_fleet_agent_target(&target).map(|(m, _)| m.to_owned()) {
        open_remote(ws, target, machine, label, in_place, window, cx);
        return;
    }
    let opts = BotOpenOpts {
        in_place,
        refresh_existing: true,
        label: Some(label.clone()),
        from_agent_card: true,
    };
    bump_remote_prep(cx.entity_id(), cx);
    if !open_bot_chat_with_opts(ws, &target, opts, Some(window), cx) {
        let offline = !ws.is_live_online(cx);
        toast_open_failed(ws, &label, offline, cx);
        if closed {
            cx.notify();
        }
    }
}

fn open_remote(
    ws: &mut WingsWorkspace,
    target: String,
    machine: String,
    label: String,
    in_place: bool,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let opts = BotOpenOpts {
        in_place,
        refresh_existing: true,
        label: Some(label.clone()),
        from_agent_card: true,
    };
    let already_open = cx
        .try_global::<Pcg>()
        .is_some_and(|g| find_open_bot_tab(&g.0, &target).is_some());
    if already_open {
        bump_remote_prep(cx.entity_id(), cx);
        if !open_bot_chat_with_opts(ws, &target, opts, Some(window), cx) {
            toast_open_failed(ws, &label, true, cx);
        }
        return;
    }
    if ws.workspace.sidebar.fleet.needs_sign_in.contains(&machine) {
        cancel(ws, cx);
        if os_keychain_denied() {
            toast_open_failed(ws, &label, true, cx);
        } else {
            fleet_machines::dispatch(ws, FleetAction::SignIn(machine), window, cx);
        }
        return;
    }
    let has_route = remote_owner::account(&target).is_some()
        || cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.agent_available(&target));
    if has_route {
        bump_remote_prep(cx.entity_id(), cx);
        if !open_bot_chat_with_opts(ws, &target, opts, Some(window), cx) {
            toast_open_failed(ws, &label, true, cx);
        }
        return;
    }
    if os_keychain_denied() {
        ws.secondary.upstream().cancel_pending_connect();
        ws.toast(
            "Switch machine unavailable",
            Some("Keychain access is disabled in isolated mode.".to_owned()),
            Tone::Warning,
            cx,
        );
        return;
    }
    let Some((entry, profile, dir)) = fleet_machines::route(ws, &target) else {
        cancel(ws, cx);
        toast_open_failed(ws, &label, true, cx);
        return;
    };
    cancel_protocol_for_owner(ws, cx.entity_id(), cx);
    let owner_id = cx.entity_id();
    let prep_gen = bump_remote_prep(owner_id, cx);
    let conn_gen = ws.live.connection_generation;
    let source_view = displayed_view_id(ws);
    let source_room = active_room_key(ws);
    ws.workspace.sidebar.opening_agent_chat = Some(target.clone());
    ws.dismiss_sidebar_menus();
    cx.notify();
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("wings-bot-remote-prep".into())
        .spawn(move || {
            let res = fleet_machines::account_for(&entry, &profile, dir.as_deref()).map(|_| ());
            let _ = tx.send_blocking(res);
        });
    if spawned.is_err() {
        clear_opening_mark(ws, Some(&target));
        toast_open_failed(ws, &label, true, cx);
        return;
    }
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update_in(cx, |ws, window, cx| {
            if !is_remote_prep_current(owner_id, prep_gen, cx) {
                return;
            }
            let same_place = ws.is_live_mode()
                && ws.live.connection_generation == conn_gen
                && ws.shell.active_nav.is_native()
                && displayed_view_id(ws) == source_view
                && active_room_key(ws) == source_room;
            if !same_place {
                clear_opening_mark(ws, Some(&target));
                cx.notify();
                return;
            }
            if res.is_err() || !open_bot_chat_with_opts(ws, &target, opts, Some(window), cx) {
                clear_opening_mark(ws, Some(&target));
                toast_open_failed(ws, &label, true, cx);
                cx.notify();
            }
        });
    })
    .detach();
}

/// Cancels any pending Bot Chat lookup or remote preparation owned by `ws`.
pub(crate) fn cancel(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let owner_id = cx.entity_id();
    bump_remote_prep(owner_id, cx);
    cancel_protocol_for_owner(ws, owner_id, cx);
    crate::live_bridge::native_notify::clear_pending_activate_for(owner_id, cx);
}

/// Returns whether `owner_id` currently has an active protocol Bot Chat lookup for `norm_target`.
pub(crate) fn is_opening_for(owner_id: EntityId, norm_target: &str, cx: &App) -> bool {
    let eq = |s: &str| crate::workspace_mutations::norm_profile(s) == norm_target;
    let tracked = cx.try_global::<TeammateWaitsPollState>().is_some_and(|st| {
        st.pending_bot
            .as_ref()
            .is_some_and(|p| p.owner_id == owner_id && eq(&p.target))
    });
    tracked
        && cx
            .try_global::<Pcg>()
            .is_none_or(|g| g.0.bot_pending().is_some())
}

fn cancel_protocol_for_owner(ws: &mut WingsWorkspace, owner_id: EntityId, cx: &mut C<'_>) {
    let target = cx.try_global::<TeammateWaitsPollState>().and_then(|st| {
        st.pending_bot
            .as_ref()
            .filter(|p| p.owner_id == owner_id)
            .map(|p| p.target.clone())
    });
    if let Some(target) = target {
        cx.update_global::<TeammateWaitsPollState, _>(|st, _| {
            if st
                .pending_bot
                .as_ref()
                .is_some_and(|p| p.owner_id == owner_id)
            {
                st.pending_bot = None;
            }
        });
        if cx.has_global::<Pcg>() {
            cx.update_global::<Pcg, _>(|g, _| {
                let _ = g.0.cancel_bot(Some(&target));
            });
        }
    }
    if ws.workspace.sidebar.opening_agent_chat.take().is_some() {
        cx.notify();
    }
}

pub(super) fn bump_remote_prep(owner_id: EntityId, cx: &mut App) -> u64 {
    cx.update_default_global::<TeammateWaitsPollState, _>(|st, _| {
        let entry = st.remote_prep_gen.entry(owner_id).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    })
}

fn is_remote_prep_current(owner_id: EntityId, gen_id: u64, cx: &App) -> bool {
    cx.try_global::<TeammateWaitsPollState>()
        .and_then(|st| st.remote_prep_gen.get(&owner_id).copied())
        == Some(gen_id)
}

/// Shows the error toast naming the agent (matching `canonical-chat.ts:384-388`).
pub(super) fn toast_open_failed(
    ws: &mut WingsWorkspace,
    label: &str,
    unreachable: bool,
    cx: &mut C<'_>,
) {
    let body = if unreachable {
        s::BOTS_BOT_OPEN_REASON_UNREACHABLE
    } else {
        s::BOTS_BOT_OPEN_CHAT_FAILED_MESSAGE
    };
    ws.toast(
        &copy::open_chat_failed(label),
        Some(body.to_owned()),
        Tone::Warning,
        cx,
    );
}

/// Syncs `sidebar.bot_chat_focus` strictly to the active canonical Bot Chat tab (none when a
/// regular chat, empty draft, or group chat room is on screen), and copies trimmed non-empty
/// roster descriptions from `client.roster_rows` into `sidebar.bots.descriptions`.
pub(crate) fn sync_focus(ws: &mut WingsWorkspace, client: &Client) {
    let focused = if has_active_room(ws) {
        None
    } else {
        client
            .tabs
            .get(client.selected)
            .filter(|t| t.bot_root.is_some())
            .map(|t| t.profile.clone())
    };
    ws.workspace.sidebar.bot_chat_focus = BotChatFocus::Live(focused);
    sync_descriptions(ws, client);
}

fn sync_descriptions(ws: &mut WingsWorkspace, client: &Client) {
    let cur = &mut ws.workspace.sidebar.bots.descriptions;
    let mut home_count = 0usize;
    let mut same = true;
    for row in &client.roster_rows {
        let desc = row.description.trim();
        if desc.is_empty() {
            continue;
        }
        home_count += 1;
        if cur.get(&row.name).map(String::as_str) != Some(desc) {
            same = false;
        }
    }
    let existing_home = cur.keys().filter(|k| !remote_owner::is_remote(k)).count();
    if same && existing_home == home_count {
        return;
    }
    cur.retain(|k, _| remote_owner::is_remote(k));
    for row in &client.roster_rows {
        let desc = row.description.trim();
        if !desc.is_empty() {
            cur.insert(row.name.clone(), desc.to_owned());
        }
    }
}

pub(super) fn active_room_key(ws: &WingsWorkspace) -> Option<String> {
    ws.group_chats
        .active_room
        .as_ref()
        .map(|r| r.room_key.clone())
}

pub(super) fn clear_opening_mark(ws: &mut WingsWorkspace, target: Option<&str>) {
    if target.is_none_or(|t| ws.workspace.sidebar.opening_agent_chat.as_deref() == Some(t)) {
        ws.workspace.sidebar.opening_agent_chat = None;
    }
}

pub(super) fn other_window_displays(
    own_window: gpui::WindowId,
    own: EntityId,
    view_id: u64,
    cx: &App,
) -> bool {
    cx.windows()
        .into_iter()
        .filter(|h| h.window_id() != own_window)
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .any(|h| {
            h.entity(cx).is_ok_and(|e| e.entity_id() != own)
                && h.read(cx)
                    .is_ok_and(|ws| displayed_view_id(ws) == Some(view_id))
        })
}

pub(super) fn restore_tab_error(client: &mut Client, view_id: u64, prev_error: &str) {
    if let Some(tab) = client.tabs.iter_mut().find(|t| t.view_id == view_id)
        && tab.error != prev_error
    {
        tab.error.clear();
        tab.error.push_str(prev_error);
    }
}

#[cfg(test)]
#[path = "agent_open_followup_tests.rs"]
mod followup_tests;
