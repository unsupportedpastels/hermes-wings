//! What the tab menu, the list of all tabs and the tab numbers need from the app.

use std::collections::HashMap;
use std::time::Duration;

use crate::workspace_mutations::norm_profile;
use gpui::{BorrowAppContext, Context, Global, Keystroke, Modifiers, Window, WindowId};
use wings_protocol::remote_owner::is_remote;
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};
use wings_shell::model::{ShellAction, TabListKey, TabSubmenu};
use wings_sidebar::model::{SessionColor, SessionMenuOwner, SidebarAction};
use wings_sidebar::state::project_choices;
use wings_sidebar::state::session_colors::resolve_durable_session_id;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

/// The switch-to-tab keys show the numbers after this long (`tab-key-hint-state.ts`).
const NUMBERS_DELAY: Duration = Duration::from_millis(400);

/// A stored ID (also used as a tab key) can move to another view on the next projection.
/// Keep the original view when there was one, and never turn a closed tab into a cold branch.
#[derive(Clone)]
pub(crate) struct BranchTarget {
    pub profile: String,
    pub session: String,
    pub view: Option<u64>,
    pub generation: u64,
}

/// Only listed owners can veto an explicit target. A late search result may
/// invalidate a captured owner, but must never supply a replacement.
fn reconcile_listing<'a>(ws: &'a Ws, id: &str, profile: &mut Option<&'a str>) -> bool {
    let home = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
    let mut conflict = false;
    wings_sidebar::owner_collisions::visit_candidates(
        &ws.workspace.sidebar,
        norm_profile(crate::remote_tabs::home_profile(ws)),
        home,
        ws.live.cached_fleet_roster.as_ref(),
        |row, fallback| {
            if row.id != id {
                return;
            }
            let name = row
                .profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback);
            let connection = session_owner_connection(row.connection_id.as_deref(), Some(home));
            conflict |= connection != home || *profile.get_or_insert(name) != name;
        },
    );
    !conflict
}

impl BranchTarget {
    pub(crate) fn still_matches(&self, ws: &Ws) -> bool {
        reconcile_listing(ws, &self.session, &mut Some(self.profile.as_str()))
    }

    pub(crate) fn sidebar(
        ws: &Ws,
        id: &str,
        owner: Option<&SessionMenuOwner>,
        cx: &Context<Ws>,
    ) -> Option<Self> {
        let client = &cx.try_global::<Pcg>()?.0;
        let local = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
        let connection = owner.and_then(|o| o.connection_id.as_deref());
        if session_owner_connection(connection, Some(local)) != local {
            return None;
        }
        let mut profile = owner
            .and_then(|o| o.profile.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if !reconcile_listing(ws, id, &mut profile) {
            return None;
        }
        let mut profile = profile.map(str::to_owned);
        let mut view = None;
        let explicit = profile.is_some();
        for t in client
            .tabs
            .iter()
            .filter(|t| !is_remote(&t.profile) && t.owns_session(id))
        {
            let name = norm_profile(&t.profile);
            if explicit && profile.as_deref() != Some(name) {
                continue;
            }
            if view.replace(t.view_id).is_some() {
                return None;
            }
            profile = Some(name.to_owned());
        }
        Some(Self {
            profile: profile.filter(|p| !is_remote(p))?,
            session: id.to_owned(),
            view,
            generation: ws.live.connection_generation,
        })
    }
}

#[derive(Default)]
struct TabBranches(HashMap<WindowId, BranchTarget>);
impl Global for TabBranches {}

pub(crate) fn take_branch(
    ws: &Ws,
    key: &str,
    w: &Window,
    cx: &mut Context<Ws>,
) -> Option<BranchTarget> {
    let branch = cx.update_default_global::<TabBranches, _>(|state, _| {
        state.0.remove(&w.window_handle().window_id())
    })?;
    (ws.shell.tab_context_menu.as_deref() == Some(key)
        && ws.live.tab_view_ids.get(key).copied() == branch.view)
        .then_some(branch)
}

/// The stored chat of a tab, and its agent.
pub(crate) fn chat_of(ws: &Ws, tab_id: &str, cx: &Context<Ws>) -> (String, String) {
    let owner = ws.live.tab_view_ids.get(tab_id).and_then(|view| {
        let tabs = &cx.try_global::<Pcg>()?.0.tabs;
        let tab = tabs.iter().find(|t| t.view_id == *view)?;
        Some((tab.chat.stored.clone(), tab.profile.clone()))
    });
    owner.unwrap_or_else(|| (tab_id.to_owned(), ws.workspace.active_profile.clone()))
}

/// Fills in the chat's color, project and read state when its menu opens.
pub(crate) fn opened(ws: &mut Ws, w: &Window, cx: &mut Context<Ws>) {
    let Some(tab_id) = ws.shell.tab_context_menu.clone() else {
        return;
    };
    let (chat, profile) = chat_of(ws, &tab_id, cx);
    let recorded = actions::record_target(ws, &tab_id, w, cx);
    if ws.is_live_mode() {
        let window = w.window_handle().window_id();
        cx.update_default_global::<TabBranches, _>(|state, app| {
            let live = app.windows();
            state
                .0
                .retain(|id, _| live.iter().any(|w| w.window_id() == *id));
            state.0.remove(&window);
            if let Some(&view) = ws.live.tab_view_ids.get(&tab_id) {
                state.0.insert(
                    window,
                    BranchTarget {
                        profile: profile.clone(),
                        session: chat.clone(),
                        view: Some(view),
                        generation: ws.live.connection_generation,
                    },
                );
            }
        });
    }
    let unread = actions::is_tab_unread(ws, &tab_id, &profile, &chat);
    let canonical_bot = recorded.as_ref().is_some_and(|t| t.canonical_bot);
    if canonical_bot {
        // Load saved compact-chip preference lazily when Advanced mode skips the floating chip.
        crate::workspace::stage_pill::menu::load(cx);
    }
    let agent_name_compact = (canonical_bot && !crate::interface_mode::is_simple(cx))
        .then(|| crate::workspace::stage_pill::menu::is_compact(cx));
    let pinned = recorded.as_ref().map_or_else(
        || actions::is_tab_session_pinned(ws, &profile, &chat),
        |t| t.pinned,
    );
    let projects = recorded.map_or_else(
        || actions::project_choices_for(ws, &profile, &chat),
        |t| t.projects,
    );
    let sidebar = &ws.workspace.sidebar;
    let key = resolve_durable_session_id(sidebar, &chat);
    let color = sidebar.session_colors.get(&key);
    let place = |c: &SessionColor| SessionColor::ALL.iter().position(|a| a == c);
    let menu = &mut ws.shell.tab_chat;
    menu.unread = unread;
    menu.pinned = pinned;
    menu.canonical_bot = canonical_bot;
    menu.agent_name_compact = agent_name_compact;
    menu.colors = SessionColor::ALL.map(|c| c.resolve(&ws.theme)).to_vec();
    menu.color = color.and_then(place);
    menu.projects = projects
        .into_iter()
        .map(|(_, name, current)| (name, current))
        .collect();
}

/// Shows a submenu of the open tab menu. `false` when `verb` names none.
pub(crate) fn show_submenu(ws: &mut Ws, verb: &str) -> bool {
    let submenu = match verb {
        "menu-color" => TabSubmenu::Color,
        "menu-project" => TabSubmenu::Project,
        "menu-close" => {
            ws.shell.tab_chat.open = None;
            return true;
        }
        _ => return false,
    };
    ws.shell.tab_chat.open = Some(submenu);
    true
}

/// The sidebar action behind a pick in the menu.
pub(crate) fn action(ws: &Ws, verb: &str, chat: &str) -> Option<SidebarAction> {
    let session_id = chat.to_owned();
    if let Some(pick) = verb.strip_prefix("color-") {
        let color = pick
            .parse()
            .ok()
            .and_then(|at: usize| SessionColor::ALL.get(at));
        let color = color.copied();
        return Some(SidebarAction::SetSessionColor { session_id, color });
    }
    if verb == "project-none" {
        return Some(SidebarAction::MoveSessionToProject {
            session_id,
            project_id: None,
        });
    }
    let at: usize = verb.strip_prefix("project-")?.parse().ok()?;
    let choices = project_choices(&ws.workspace.sidebar, chat);
    let (id, _, current) = choices.into_iter().nth(at)?;
    (!current).then_some(SidebarAction::MoveSessionToProject {
        session_id,
        project_id: Some(id),
    })
}

/// Handles a key while the list of all tabs is open. When the shared `ComposerInput` is
/// focused, it owns text editing and caret movement; only plain list navigation keys bubble here.
pub(crate) fn list_key(
    ws: &mut Ws,
    keys: &Keystroke,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    if !ws.shell.tab_menu_open || ws.shell.tab_list.is_none() {
        return false;
    }
    if list_input::is_composing(window, cx) {
        return true;
    }
    let m = keys.modifiers;
    let no_mod = !m.platform && !m.control && !m.alt && !m.function;
    if !no_mod {
        return false;
    }
    let input_focused = list_input::is_focused(window, cx);
    let key = keys.key.as_str();
    if input_focused && (m.shift || !matches!(key, "escape" | "enter" | "up" | "down")) {
        return false;
    }
    let text = if input_focused {
        None
    } else {
        keys.key_char
            .as_deref()
            .or_else(|| (key == "space").then_some(" "))
    };
    match ws.shell.tab_list_key(key, text) {
        TabListKey::Pick(id) => list_input::pick(ws, id, window, cx),
        TabListKey::Close => toggle_list(ws, window, cx),
        TabListKey::Changed | TabListKey::Ignored => {}
    }
    cx.stop_propagation();
    cx.notify();
    true
}

/// Opens the list with the keyboard on its shared search field, or closes it.
pub(crate) fn toggle_list(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    ws.shell.apply_action(&ShellAction::ToggleTabList);
    if ws.shell.tab_menu_open && ws.shell.tab_list.is_some() {
        list_input::opened(ws, window, cx);
    } else {
        list_input::closed(window, cx);
        ws.restore_chats_focus(window, cx);
    }
}

pub(crate) fn attach_list_input(
    ws: &mut Ws,
    frame: wings_shell::frame::ShellFrame,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> wings_shell::frame::ShellFrame {
    list_input::attach(ws, frame, window, cx)
}

pub(crate) fn list_input_matches(handle: &gpui::FocusHandle, cx: &gpui::App) -> bool {
    list_input::matches_handle(handle, cx)
}

pub(crate) fn list_input_composing(window: &Window, cx: &gpui::App) -> bool {
    list_input::is_composing(window, cx)
}

/// Shows the tab numbers while the key that switches tabs is held on its own.
pub(crate) fn modifiers_changed(
    ws: &mut Ws,
    m: Modifiers,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let held = if cfg!(target_os = "macos") {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    };
    if !held || m.alt || m.shift {
        ws.tab_numbers_due = None;
        if std::mem::take(&mut ws.shell.tab_numbers) {
            cx.notify();
        }
        return;
    }
    if ws.tab_numbers_due.is_some() {
        return;
    }
    ws.tab_numbers_due = Some(cx.spawn_in(window, async move |ws, cx| {
        cx.background_executor().timer(NUMBERS_DELAY).await;
        let _ = ws.update_in(cx, |ws, window, cx| {
            ws.shell.tab_numbers = window.is_window_active() && window.modifiers().modified();
            cx.notify();
        });
    }));
}

#[path = "tab_list_input.rs"]
mod list_input;

#[path = "tab_menu_actions.rs"]
pub(crate) mod actions;

#[path = "owner_collisions.rs"]
pub(crate) mod owner_collisions;

#[cfg(test)]
#[path = "owner_collisions_tests.rs"]
mod owner_collisions_tests;

#[cfg(test)]
#[path = "tab_menu_actions_tests.rs"]
mod actions_tests;

#[cfg(test)]
#[path = "tab_menu_pin_tests.rs"]
mod pin_tests;

#[cfg(test)]
#[path = "tab_menu_extra_tests.rs"]
mod extra_tests;

#[cfg(test)]
#[path = "tab_list_input_tests.rs"]
mod list_input_tests;
