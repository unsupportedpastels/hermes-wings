//! Resolves key presses through [`crate::keymap`] and runs the matching action.
//! Keys and menus share [`run`], so rebinding a shortcut preserves its action.

use std::time::Instant;

use gpui::{App, Context, Entity, Focusable, KeyDownEvent, Window};
use wings_composer::ComposerInput;
use wings_composer::model::{ComposerAction, ComposerMenu, EffortLevel, EffortOption};
use wings_composer::voice_ui::VoiceAction;
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::SidebarAction;

use crate::bootstrap as boot;
use crate::keymap::combo_from_keystroke;
use crate::keymap_glue::{hook, is_available, is_recording, with_keymap};
use crate::right_panel::files::find as file_find;
use crate::right_panel::keys as panel_keys;
use crate::session_switcher as switcher;
use crate::workspace::{WingsWorkspace, find_glue as find};
use crate::workspace_keys_extra as extra;
use crate::workspace_mutations::norm_profile;

type Cx<'a> = Context<'a, WingsWorkspace>;
pub(crate) const IS_MACOS: bool = cfg!(target_os = "macos");
const MESSAGING_ROUTE: &str = "/messaging";
const AGENTS_ROUTE: &str = "/agents";

/// Whether an action took its key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Ran,
    /// Not applicable here; the next action bound to the same keys may run.
    Declined,
}
use Outcome::{Declined, Ran};

/// A dialog or the first-launch screen owns the keyboard.
pub(crate) fn layer_blocks(ws: &WingsWorkspace) -> bool {
    crate::menu_gate::any_workspace_surface(ws, crate::menu_gate::LAYER)
}

/// A dialog owns the keyboard, or an input method is composing.
pub(crate) fn keyboard_taken(ws: &WingsWorkspace, window: &Window, cx: &Cx<'_>) -> bool {
    crate::menu_gate::layer_open(ws, cx)
        || ws.live.secret_prompts.is_open()
        || is_composing(ws, window, cx)
}

/// [`keyboard_taken`] for the active window; `false` with no window open.
pub(crate) fn active_window_blocks(cx: &mut App) -> bool {
    let window = cx.active_window();
    window
        .and_then(|w| w.downcast::<WingsWorkspace>())
        .and_then(|w| w.update(cx, |ws, w, cx| keyboard_taken(ws, w, cx)).ok())
        .unwrap_or(false)
}

/// Gives shortcuts first claim on modified keys while a text field has focus. Without
/// this, a field would keep keys it edits with, such as `Ctrl+Y`, from a shortcut the
/// user bound to them.
pub(crate) fn capture_key(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    crate::agent_requests::tips::note_key(ws);
    if switcher::before_key(ws, event, cx) || crate::palette::try_step_back(ws, event, window, cx) {
        return;
    }
    if takes_rail_key(ws, event, window, cx) {
        cx.stop_propagation();
        ws.handle_shell_action(ShellAction::ToggleRail, window, cx);
        return;
    }
    if crate::right_panel::terminal::has_focus(ws, window, cx) {
        // A switch can hide the terminal. Give it first claim before the pane encodes
        // the key as shell input; keep plain text, Backtab and AltGr on the input path.
        let m = event.keystroke.modifiers;
        if (m.control || m.alt)
            && !m.platform
            && !ws.shell.command_palette_open
            && !crate::menu_gate::any_popup_open(ws, window, cx)
            && !(m.control && m.alt && event.keystroke.key_char.is_some())
        {
            dispatch_key(ws, event, window, cx, KeyRoute::TerminalSwitch);
        }
        return;
    }
    if crate::right_panel::files::claims_key(ws, event, window, cx) || ws.split_rebinding(cx) {
        return;
    }
    if !crate::menu_gate::layer_open(ws, cx)
        && ws.workspace.transcript.approval_ui.menu.is_none()
        && ws
            .on_front(cx, |chat, cx| {
                crate::queue_glue::keys::walk(chat, event, window, cx)
            })
            .unwrap_or_else(|| crate::queue_glue::keys::walk(ws, event, window, cx))
    {
        cx.stop_propagation();
        window.prevent_default();
        return;
    }
    let m = event.keystroke.modifiers;
    let undo = event.keystroke.key.eq_ignore_ascii_case("z");
    if (m.control || m.platform || m.alt)
        && !undo
        && !ws.shell.command_palette_open
        && !(ws.shell.tab_menu_open && ws.shell.tab_list.is_some())
        && is_typing(ws, window, cx)
    {
        try_key(ws, event, window, cx);
    }
}

fn text_inputs(ws: &WingsWorkspace) -> Vec<Entity<ComposerInput>> {
    let mut out = vec![
        ws.composer_input.clone(),
        ws.rename_input.clone(),
        ws.clarify_input.clone(),
        ws.prompts.input.clone(),
        ws.find.input.clone(),
        ws.browser_pane.url_input.clone(),
        ws.gateway_input.clone(),
        ws.token_input.clone(),
        ws.group_chats.search_input.clone(),
        ws.group_chats.name_input.clone(),
    ];
    out.extend(file_find::input(ws));
    out.extend(ws.group_chats.room_input());
    out.extend(ws.palette.input());
    out.extend(ws.trigger_bounds.model_search_input());
    out.extend(ws.live.chat_searches.input());
    out.extend(ws.trigger_bounds.steer_input());
    out
}

/// An input method is composing text, so every key belongs to it.
pub(crate) fn is_composing(ws: &WingsWorkspace, window: &Window, cx: &Cx<'_>) -> bool {
    ws.front_pane(cx).is_some_and(|p| {
        text_inputs(p.read(cx))
            .iter()
            .any(|i| i.focus_handle(cx).is_focused(window) && i.read(cx).marked_range().is_some())
    }) || ws.browser_pane.tools.terminal_composing(window, cx)
        || crate::tab_menu_glue::list_input_composing(window, cx)
        || text_inputs(ws).iter().any(|input| {
            input.focus_handle(cx).is_focused(window) && input.read(cx).marked_range().is_some()
        })
}

/// A text field has focus. Only the workspace itself and dialogs' own handles are known
/// not to take text, so any other focused element counts as a field.
fn is_typing(ws: &WingsWorkspace, window: &Window, cx: &Cx<'_>) -> bool {
    ws.workspace.sidebar.search_focused
        || ws.workspace.composer.open_menu == ComposerMenu::Model
        || window
            .focused(cx)
            .is_some_and(|f| f != ws.focus && f != ws.group_chats.focus_handle)
}

/// A bare `[` folds and unfolds the left rail, ahead of typing into the composer. It stays a
/// character in text fields and does nothing under a menu or a dialog.
fn takes_rail_key(ws: &WingsWorkspace, event: &KeyDownEvent, window: &Window, cx: &Cx<'_>) -> bool {
    let m = event.keystroke.modifiers;
    let bare = event.keystroke.key == "[" && !(m.control || m.platform || m.alt || m.shift);
    bare && !event.is_held
        && ws.shell.rail.drag.is_none()
        && !keyboard_taken(ws, window, cx)
        && !crate::menu_gate::any_blocking_surface(ws, window, cx)
        && !is_typing(ws, window, cx)
}

/// Runs the action bound to `event`, returning `true` when the key was used.
pub(crate) fn try_key(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    dispatch_key(ws, event, window, cx, KeyRoute::Normal)
}

#[derive(PartialEq)]
enum KeyRoute {
    Normal,
    TerminalSwitch,
}

fn dispatch_key(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
    route: KeyRoute,
) -> bool {
    let Some(combo) = combo_from_keystroke(&event.keystroke, IS_MACOS) else {
        return false;
    };
    if route == KeyRoute::Normal && combo == "mod+z" {
        // The Edit menu's Undo also hears this press; one press restores one chat.
        WingsWorkspace::claim_undo_key();
    }
    if event.prefer_character_input
        || is_composing(ws, window, cx)
        || is_recording(cx.entity_id(), ws.shell.active_nav, cx)
    {
        return true;
    }
    if crate::menu_gate::layer_open(ws, cx) {
        return combo.contains('+');
    }
    // These step through a search while one is open, whatever else they are bound to.
    if route == KeyRoute::Normal && file_find::try_key(ws, event, window, cx) {
        return true;
    }
    let finding = ws.workspace.transcript.find.open;
    if finding && matches!(combo.as_str(), "mod+g" | "mod+shift+g") {
        return false;
    }
    let typing = is_typing(ws, window, cx);
    let asked = ws.live.secret_prompts.is_open();
    for id in with_keymap(cx, |map| map.actions_for(&combo)) {
        if id == "view.toggleHud" {
            crate::keymap_glue::prepare_hud(cx);
        }
        if !is_available(&id, cx) {
            continue;
        }
        // A password or model-switch question belongs to one chat; changing chats still works.
        if asked && !matches!(id.as_str(), "session.next" | "session.prev") {
            return combo.contains('+');
        }
        if typing && !may_run_while_typing(ws, &id, &combo, window, cx) {
            return false;
        }
        // Respect declaration order. A missing tab can pass through to another
        // switch, but never leapfrog an earlier non-switch binding.
        if route == KeyRoute::TerminalSwitch
            && !matches!(id.as_str(), "session.next" | "session.prev")
            && !id.starts_with("view.tabSlot.")
            && !id.starts_with("session.slot.")
        {
            return false;
        }
        if event.is_held && !repeats(&id) {
            cx.stop_propagation();
            return true;
        }
        let soft = combo == "/" || combo == "enter";
        if id == "composer.focus"
            && (crate::menu_gate::any_blocking_surface(ws, window, cx)
                || (soft && !accepts_soft_focus(ws)))
        {
            return false;
        }
        if route == KeyRoute::TerminalSwitch
            && let Some(n) = slot(&id, "session.slot.")
        {
            let target = ws.switcher.take_slot(n).or_else(|| {
                if !chat_clear(ws) {
                    return None;
                }
                extra::session_order(&ws.workspace.sidebar)
                    .into_iter()
                    .nth(n - 1)
            });
            let Some(target) = target else {
                return false;
            };
            ws.handle_sidebar_or_hover(SidebarAction::SelectSession(target), window, cx);
            cx.stop_propagation();
            return true;
        }
        if run(ws, &id, &combo, window, cx) == Ran {
            cx.stop_propagation();
            return true;
        }
    }
    false
}

fn may_run_while_typing(
    ws: &WingsWorkspace,
    id: &str,
    combo: &str,
    window: &Window,
    cx: &Cx<'_>,
) -> bool {
    // The shell yields its terminal navigation chords. An editor still owns
    // the same arrows for selecting text, even while a terminal is visible.
    if matches!(id, "view.nextTerminal" | "view.prevTerminal")
        && matches!(
            combo,
            "ctrl+shift+up" | "ctrl+shift+down" | "mod+shift+up" | "mod+shift+down"
        )
        && crate::right_panel::terminal::has_focus(ws, window, cx)
    {
        return true;
    }
    // Page the displayed conversation without moving focus off its sidebar button.
    let pages = matches!(combo, "pageup" | "pagedown")
        && matches!(
            id,
            "conversation.scrollPageUp" | "conversation.scrollPageDown"
        );
    if pages {
        let typing = |w: &WingsWorkspace| w.composer_input.focus_handle(cx).is_focused(window);
        return ws.front_pane(cx).is_some_and(|p| typing(p.read(cx)))
            || typing(ws)
            || (wings_sidebar::row_gestures::clicked_row_focused(window, cx)
                && !crate::menu_gate::any_blocking_surface(ws, window, cx));
    }
    with_keymap(cx, |map| map.allowed_while_typing(id, combo))
}

/// Actions that keep going while the keys are held.
fn repeats(id: &str) -> bool {
    matches!(id, "session.next" | "session.prev") || id.starts_with("conversation.")
}

/// Runs a menu item's action. New Chat gives way to the Agents page's own dialog when
/// both share a key, as the key press would.
pub(crate) fn run_menu(ws: &mut WingsWorkspace, id: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if id == "session.new" {
        let shared = with_keymap(cx, |map| {
            let chat = map.combos(id);
            let agent = map.combos("agents.new");
            agent.into_iter().find(|combo| chat.contains(combo))
        });
        if shared.is_some_and(|combo| new_agent(ws, &combo, cx) == Ran) {
            return;
        }
    }
    run(ws, id, "", window, cx);
}

/// No menu, popover or project menu is open and the chat is on screen.
pub(crate) fn chat_clear(ws: &WingsWorkspace) -> bool {
    ws.guarded_shortcut_clear() && ws.workspace.sidebar.project_menu.is_none()
}

/// Bare `/` and Enter focus the composer only when nothing on screen wants them.
fn accepts_soft_focus(ws: &WingsWorkspace) -> bool {
    let waiting = |m: &wings_transcript::model::TranscriptMessage| {
        m.approval.is_some() || m.clarify.is_some()
    };
    chat_clear(ws)
        && ws.shell.active_nav == NavDestination::Chats
        && ws.shell.tab_context_menu.is_none()
        && ws.shell.empty_menu.is_none()
        && ws.clarify_slot.target.is_none()
        && ws.group_chats.room_input().is_none()
        && !crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        && !ws.workspace.transcript.messages.iter().any(waiting)
}

fn slot(id: &str, family: &str) -> Option<usize> {
    id.strip_prefix(family)?.parse().ok()
}

fn run(
    ws: &mut WingsWorkspace,
    id: &str,
    combo: &str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Outcome {
    // Never execute a tab-close or navigation command against the hidden shell.
    if crate::hud::is_hud(window)
        && !id.starts_with("composer.")
        && !id.starts_with("conversation.")
        && id != "view.toggleHud"
    {
        return Declined;
    }
    if let Some(hook) = hook(id, cx) {
        return if hook(ws, window, cx) { Ran } else { Declined };
    }
    if let Some(n) = slot(id, "view.tabSlot.") {
        return select_tab(ws, n, window, cx);
    }
    if let Some(n) = slot(id, "session.slot.") {
        if let Some(id) = ws.switcher.take_slot(n) {
            ws.handle_sidebar_or_hover(SidebarAction::SelectSession(id), window, cx);
        } else if chat_clear(ws) {
            extra::select_session_slot(ws, n, window, cx);
        }
        return Ran;
    }
    if let Some(n) = slot(id, "profile.switch.") {
        let named = profiles(ws).into_iter().filter(|p| !is_default(p));
        if let Some(profile) = named.into_iter().nth(n - 1) {
            crate::teammate_waits_glue::agent_open::switch_profile(ws, profile, window, cx);
        }
        return Ran;
    }
    if id.starts_with("nav.") {
        return run_nav(ws, id, window, cx);
    }
    let chat_key = id.starts_with("composer.") || id.starts_with("conversation.");
    if chat_key && ws.split_rebinding(cx) {
        return Declined;
    }
    if id.starts_with("composer.") {
        if !matches!(id, "composer.voice" | "composer.dictate")
            && let Some(used) =
                ws.on_front(cx, |chat, cx| run_composer(chat, id, combo, window, cx))
        {
            return used;
        }
        return run_composer(ws, id, combo, window, cx);
    }
    if id.starts_with("conversation.")
        && let Some(used) = ws.on_front(cx, |chat, cx| run(chat, id, combo, window, cx))
    {
        return used;
    }
    match id {
        "agents.new" => return new_agent(ws, combo, cx),
        "session.new" | "session.newTab" => ws.start_new_chat(window, cx),
        "session.newWindow" => cx.defer(boot::open_main_window),
        "session.next" | "session.prev" => {
            let step = if id == "session.next" { 1 } else { -1 };
            if !step_tab(ws, step, window, cx)
                && crate::right_panel::terminal::has_focus(ws, window, cx)
            {
                return Declined;
            }
        }
        "session.focusSearch" => ws.open_sidebar_search(window, cx),
        "session.togglePin" => run_session(ws, SidebarAction::TogglePin, window, cx),
        "session.archive" => run_session(ws, SidebarAction::ArchiveSession, window, cx),
        "session.undoArchive" => {
            if !ws.try_undo_archive_shortcut(window, cx) {
                return Declined;
            }
        }
        "conversation.scrollPageUp" => scroll_page(ws, "pageup", window, cx),
        "conversation.scrollPageDown" => scroll_page(ws, "pagedown", window, cx),
        "workspace.openFolder" if chat_clear(ws) => extra::open_folder_as_project(ws, window, cx),
        "profile.default" if chat_clear(ws) => extra::select_default_profile(ws, window, cx),
        "profile.next" => cycle_profile(ws, 1, window, cx),
        "profile.prev" => cycle_profile(ws, -1, window, cx),
        "profile.toggleAll" if chat_clear(ws) => extra::toggle_all_profiles(ws, cx),
        "profile.create" => ws.handle_sidebar_action(SidebarAction::NewAgent, window, cx),
        "view.toggleSidebar" => ws.toggle_sidebar(cx),
        "view.toggleRightSidebar" => ws.toggle_overview(cx),
        "view.toggleProfileRail" => ws.run_command("toggle-rail", window, cx),
        "view.toggleStatusbar" if chat_clear(ws) => {
            ws.handle_shell_action(ShellAction::ToggleStatusBar, window, cx);
        }
        "view.toggleTabStrip" if chat_clear(ws) => {
            ws.handle_shell_action(ShellAction::ToggleTabBar, window, cx);
        }
        "view.showBrowser" if chat_clear(ws) => extra::toggle_browser_pane(ws, window, cx),
        "view.closeTab" => close_tab(ws, window, cx),
        "view.reopenTab" if ws.guarded_shortcut_clear() && !ws.shell.closed_tabs.is_empty() => {
            ws.handle_shell_action(ShellAction::ReopenClosedTab, window, cx);
        }
        "view.findInPage" if file_find::open(ws, window, cx) => {}
        "view.findInPage" => {
            file_find::close(ws, window, cx);
            if ws
                .on_front(cx, |chat, cx| find::open_or_refocus(chat, window, cx))
                .is_none()
            {
                find::open_or_refocus(ws, window, cx);
            }
        }
        "view.findNext" if file_find::step(ws, true, window, cx) => {}
        "view.findPrevious" if file_find::step(ws, false, window, cx) => {}
        "view.findNext" => step_find(ws, true, cx),
        "view.findPrevious" => step_find(ws, false, cx),
        "appearance.toggleMode" if chat_clear(ws) => ws.toggle_theme(cx),
        "keybinds.openPanel" => ws.open_settings_route(extra::KEYBINDS_ROUTE, window, cx),
        // Guarded actions keep their keys while a menu is open.
        _ => {}
    }
    Ran
}

fn run_nav(ws: &mut WingsWorkspace, id: &str, window: &mut Window, cx: &mut Cx<'_>) -> Outcome {
    let dest = match id {
        "nav.commandPalette" => {
            ws.toggle_command_palette(window, cx);
            return Ran;
        }
        "nav.settings" => {
            ws.toggle_settings(window, cx);
            return Ran;
        }
        "nav.back" | "nav.forward" => {
            let step = if id == "nav.back" { -1 } else { 1 };
            crate::nav_history::go(ws, step, window, cx);
            return Ran;
        }
        "nav.messaging" => {
            let _ = ws.open_dest_route(NavDestination::Connections, MESSAGING_ROUTE, window, cx);
            return Ran;
        }
        "nav.agents" => {
            let _ = ws.open_dest_route(NavDestination::Agents, AGENTS_ROUTE, window, cx);
            return Ran;
        }
        "nav.profiles" => NavDestination::Agents,
        "nav.capabilities" => NavDestination::Market,
        "nav.artifacts" => NavDestination::Library,
        "nav.cron" => NavDestination::Routines,
        _ => return Declined,
    };
    ws.navigate_to(dest, Instant::now(), window, cx);
    Ran
}

fn run_composer(
    ws: &mut WingsWorkspace,
    id: &str,
    combo: &str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Outcome {
    if crate::workspace_mutations::group_chat_glue::has_active_room(ws) {
        if id == "composer.focus" && chat_clear(ws) {
            let acted = if combo == "/" {
                crate::workspace::selection_glue::composer_focus::focus_and_type(
                    ws, "/", window, cx,
                )
            } else {
                crate::workspace::selection_glue::composer_focus::focus_active(ws, Some(window), cx)
            };
            return if acted { Ran } else { Declined };
        }
        if id == "composer.dictate" && (chat_clear(ws) || ws.voice.dictating()) {
            crate::voice_ctrl::toggle_voice(ws, cx);
            return Ran;
        }
        return Declined;
    }
    let picking = ws.workspace.composer.open_menu == ComposerMenu::Model;
    if id == "composer.modelPicker" {
        // Pressing it again closes the menu, so an open model menu does not count.
        let clear = if picking {
            ws.shell.active_nav.is_native()
        } else {
            ws.guarded_shortcut_clear()
        };
        if clear {
            let toggle = ComposerAction::ToggleMenu(ComposerMenu::Model);
            ws.handle_composer_action_in(toggle, window, cx);
        }
        return Ran;
    }
    if !chat_clear(ws) {
        return Ran;
    }
    match id {
        "composer.focus" => {
            if combo == "/" {
                crate::workspace::selection_glue::composer_focus::focus_and_type(
                    ws, "/", window, cx,
                );
            } else {
                ws.focus_composer_opt(Some(window), cx);
            }
        }
        "composer.voice" => {
            let talk = ComposerAction::Voice(VoiceAction::ToggleTalk);
            ws.handle_composer_action_in(talk, window, cx);
        }
        "composer.dictate" => {
            ws.handle_composer_action_in(ComposerAction::ToggleVoice, window, cx);
        }
        "composer.reasoningUp" => step_reasoning(ws, true, window, cx),
        "composer.reasoningDown" => step_reasoning(ws, false, window, cx),
        _ => {}
    }
    Ran
}

/// The next stop on Desktop's ladder: off, minimal, low, medium, high, extra high. `None`
/// is off. Returns `None` when there is nowhere to go. The costlier levels are only ever
/// left, never entered.
fn step_effort(
    current: Option<EffortLevel>,
    declared: &[EffortLevel],
    up: bool,
) -> Option<Option<EffortLevel>> {
    use EffortLevel as L;
    const LADDER: [EffortLevel; 5] = [L::Minimal, L::Low, L::Medium, L::High, L::ExtraHigh];
    let offered = |level: &L| declared.is_empty() || declared.contains(level);
    let rungs: Vec<Option<L>> = std::iter::once(None)
        .chain(LADDER.into_iter().filter(offered).map(Some))
        .collect();
    let rank =
        |level: Option<L>| level.map_or(0, |l| 1 + LADDER.iter().take_while(|x| **x != l).count());
    let at = rank(current);
    if at > LADDER.len() {
        return if up { None } else { rungs.last().copied() };
    }
    if up {
        rungs.into_iter().find(|r| rank(*r) > at)
    } else {
        rungs.into_iter().rev().find(|r| rank(*r) < at)
    }
}

fn step_reasoning(ws: &mut WingsWorkspace, up: bool, window: &mut Window, cx: &mut Cx<'_>) {
    let composer = &ws.workspace.composer;
    if !composer.shows_effort_picker() {
        return;
    }
    let off = composer.options.contains(&EffortOption::Thinking(false));
    let current = if off {
        None
    } else {
        Some(composer.active_effort().unwrap_or(EffortLevel::Medium))
    };
    let Some(next) = step_effort(current, &composer.effort_levels, up) else {
        return;
    };
    let action = match next {
        Some(level) => ComposerAction::SelectEffort(level),
        None => ComposerAction::ToggleOption(EffortOption::Thinking(false)),
    };
    ws.handle_composer_action_in(action, window, cx);
}

/// Selects the `number`th tab of the side in use. With fewer than two tabs, or no such tab, the chord passes
/// on to the agent switcher.
fn select_tab(
    ws: &mut WingsWorkspace,
    number: usize,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Outcome {
    if let Some(found) = panel_keys::select_nth(ws, number, window, cx) {
        return if found { Ran } else { Declined };
    }
    use crate::workspace::chat_host::groups;
    if let Some(target) = groups::target(ws, groups::Key::Number(number), window) {
        let Some(id) = target else {
            return Declined;
        };
        ws.handle_shell_action(ShellAction::SelectTab(id), window, cx);
        return Ran;
    }
    let tabs = ws.shell.visual_tabs();
    if tabs.len() < 2 {
        return Declined;
    }
    let Some(id) = number
        .checked_sub(1)
        .and_then(|at| tabs.get(at))
        .map(|t| t.id.clone())
    else {
        return Declined;
    };
    ws.handle_shell_action(ShellAction::SelectTab(id), window, cx);
    Ran
}

/// Moves between tabs, or through the chat switcher when there is only one tab.
fn step_tab(ws: &mut WingsWorkspace, step: isize, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    // A chat the gesture just opened may have brought its own tab; the gesture still goes on.
    if ws.switcher.is_active() {
        switcher::step(ws, step, window, cx);
    } else if panel_keys::step(ws, step, window, cx) {
        // The panel under the pointer moved to another of its tabs.
    } else if let Some(target) = crate::workspace::chat_host::groups::target(
        ws,
        crate::workspace::chat_host::groups::Key::Cycle(step > 0),
        window,
    ) {
        if let Some(id) = target {
            ws.handle_shell_action(ShellAction::SelectTab(id), window, cx);
        } else {
            switcher::step(ws, step, window, cx);
            return ws.switcher.is_active();
        }
    } else if ws.shell.visual_tabs().len() < 2 {
        switcher::step(ws, step, window, cx);
        return ws.switcher.is_active();
    } else {
        ws.cycle_tab(step, window, cx);
    }
    true
}

fn close_tab(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.shell.active_nav.is_native() && panel_keys::close_front(ws, window, cx) {
        return;
    }
    use crate::workspace::chat_host::groups;
    if ws.shell.active_nav.is_native()
        && let Some(target) = groups::target(ws, groups::Key::Close, window)
    {
        if let Some(id) = target {
            ws.handle_shell_action(ShellAction::CloseTab(id), window, cx);
        }
        return;
    }
    if ws.shell.active_nav.is_native()
        && ws.shell.tabs.len() > 1
        && let Some(id) = ws.shell.active_tab().map(|t| t.id.clone())
    {
        ws.handle_shell_action(ShellAction::CloseTab(id), window, cx);
    }
}

fn step_find(ws: &mut WingsWorkspace, forward: bool, cx: &mut Cx<'_>) {
    if ws
        .on_front(cx, |chat, cx| step_find(chat, forward, cx))
        .is_some()
    {
        return;
    }
    if ws.workspace.transcript.find.open {
        find::step(ws, forward, cx);
    }
}

fn scroll_page(ws: &mut WingsWorkspace, key: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if chat_clear(ws) {
        crate::workspace::workspace_scroll::scroll_page_key(ws, key, window, cx);
    }
}

fn run_session(
    ws: &mut WingsWorkspace,
    action: impl FnOnce(String) -> SidebarAction,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if chat_clear(ws)
        && let Some(id) = ws.workspace.active_session_id.clone()
    {
        ws.handle_sidebar_action(action(id), window, cx);
    }
}

fn is_default(profile: &str) -> bool {
    norm_profile(profile).eq_ignore_ascii_case("default")
}

/// Agents in switching order: the default agent, then the rest as the sidebar lists them.
fn profiles(ws: &WingsWorkspace) -> Vec<String> {
    let agents = ws.workspace.sidebar.visible_agents();
    let mut out: Vec<String> = agents.iter().map(|a| a.profile.clone()).collect();
    out.sort_by_key(|p| !is_default(p));
    out
}

fn cycle_profile(ws: &mut WingsWorkspace, step: isize, window: &mut Window, cx: &mut Cx<'_>) {
    let mut keys = profiles(ws);
    let len = keys.len();
    if len < 2 {
        return;
    }
    let active = norm_profile(&ws.workspace.active_profile).to_owned();
    let at = keys.iter().position(|p| norm_profile(p) == active);
    let next = match (at, step > 0) {
        (Some(at), true) => (at + 1) % len,
        (None, true) => 0,
        (at, false) => (at.unwrap_or(0) + len - 1) % len,
    };
    let profile = keys.swap_remove(next);
    crate::teammate_waits_glue::agent_open::switch_profile(ws, profile, window, cx);
}

/// On the Agents page the new-chat chord opens that page's New agent dialog. The page
/// decides, as on Desktop: without the dialog's button on screen it starts a chat.
fn new_agent(ws: &WingsWorkspace, combo: &str, cx: &mut Cx<'_>) -> Outcome {
    if ws.shell.active_nav != NavDestination::Agents || !ws.secondary.owns_slot(cx) {
        return Declined;
    }
    let Some(script) = page_key_script(combo) else {
        return Declined;
    };
    let sent = ws
        .secondary
        .with_host_mut(cx, |host| {
            host.backend_mut()
                .map(|page| page.evaluate_script(&script, Box::new(|_| {})))
        })
        .flatten();
    if sent.is_some() { Ran } else { Declined }
}

/// Script that replays `combo` to the page's own shortcut handler. Letters only.
fn page_key_script(combo: &str) -> Option<String> {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let base = parts.pop()?;
    if base.len() != 1 || !base.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let primary = parts.contains(&"mod");
    Some(format!(
        "window.dispatchEvent(new KeyboardEvent('keydown',{{key:'{base}',code:'Key{}',metaKey:{},ctrlKey:{},altKey:{},shiftKey:{},bubbles:true,cancelable:true}}))",
        base.to_ascii_uppercase(),
        primary && IS_MACOS,
        (primary && !IS_MACOS) || parts.contains(&"ctrl"),
        parts.contains(&"alt"),
        parts.contains(&"shift"),
    ))
}

#[cfg(test)]
#[path = "keymap_run_tests.rs"]
mod tests;
