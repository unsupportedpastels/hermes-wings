//! Side panels in narrow windows: when they open and close, and where the keyboard goes
//! (`shell-sheet-view.tsx`, `narrow-overlays.tsx`, `edge-hover-reveal.ts`).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use wings_ui::scale::design;

use gpui::{
    App, Context, Div, FocusHandle, InteractiveElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseUpEvent, ParentElement, Styled, Window,
};
use wings_shell::model::NavDestination;
use wings_shell::narrow::{Side, WidthClass};

use crate::prefs;
use crate::right_panel;
use crate::workspace::{WingsWorkspace, draft_store::displayed_view_id};

type Ws = WingsWorkspace;

/// Desktop's preference; on unless it says otherwise.
const EDGE_KEY: &str = "hermes.desktop.edgeHoverReveal.v1";

/// What the right side shows: the front tool, a web pane, Overview.
type RightContent = (Option<right_panel::Tool>, bool, bool);

/// What a window's panels followed when it was last drawn.
#[derive(Default)]
pub(crate) struct NarrowGlue {
    edges: Option<bool>,
    shown: Option<Side>,
    back_to: Option<FocusHandle>,
    /// The panel closes by a gesture that hands the keyboard back.
    hand_back: bool,
    place: Option<(NavDestination, Option<u64>, Option<String>)>,
    right: Option<RightContent>,
    /// Only an explicit open can cover this particular inline command.
    covered: Option<String>,
    /// The surface focused by the shell when the compact Overview mounts.
    surface: Option<FocusHandle>,
    /// A release from the previous layer must not complete a click here.
    interrupted: Rc<Cell<bool>>,
    suppress_repeat: bool,
}

fn edges_from(shared: &BTreeMap<String, String>) -> bool {
    shared.get(EDGE_KEY).is_none_or(|raw| raw.trim() != "false")
}

fn saved_edges(ws: &Ws) -> bool {
    if wings_protocol::credentials::os_keychain_denied() {
        return true;
    }
    let mut shared = prefs::prefs_aux::load_shared_ui_prefs();
    ws.secondary.shared_prefs.apply_to_prefs(&mut shared);
    edges_from(&shared)
}

/// Follows a changed setting in every window.
pub(crate) fn apply_prefs(
    ws: &mut Ws,
    updates: &BTreeMap<String, Option<String>>,
    cx: &mut Context<Ws>,
) {
    if !updates.contains_key(EDGE_KEY) {
        return;
    }
    let edges = saved_edges(ws);
    set_edges(ws, edges, cx);
    cx.defer(move |cx| {
        for window in cx.windows() {
            if let Some(window) = window.downcast::<Ws>() {
                // A window that closed in the meantime has no edges.
                let _ = window.update(cx, |ws, _, cx| set_edges(ws, edges, cx));
            }
        }
    });
}

fn set_edges(ws: &mut Ws, edges: bool, cx: &mut Context<Ws>) {
    ws.live.narrow.edges = Some(edges);
    if !edges {
        ws.shell.narrow.leave();
    }
    cx.notify();
}

/// Whether the chat shows a card that waits for the user: an approval, a question, a password or
/// a permission.
pub(crate) fn card_waits(ws: &Ws, cx: &App) -> bool {
    other_prompt(ws, cx)
        || ws
            .workspace
            .transcript
            .messages
            .iter()
            .any(|m| m.approval.is_some() || m.clarify.is_some())
}

fn other_prompt(ws: &Ws, cx: &App) -> bool {
    ws.live.secret_prompts.is_open()
        || crate::device_consent::is_shown(ws, cx)
        || ws.clarify_slot.target.is_some()
        || crate::workspace_mutations::group_chat_glue::waits_for_user(ws)
}

/// This exception belongs to one presentation, not the session or the next request.
fn lone_command<'a>(ws: &'a Ws, cx: &App) -> Option<&'a str> {
    let tr = &ws.workspace.transcript;
    let ui = &tr.approval_ui;
    if other_prompt(ws, cx)
        || ui.menu.is_some()
        || ui.confirm.is_some()
        || ui.denying.is_some()
        || ui.sent.is_some()
    {
        return None;
    }
    let mut cards = tr
        .messages
        .iter()
        .filter(|m| m.approval.is_some() || m.clarify.is_some());
    let row = cards.next()?;
    let card = row.approval.as_ref()?;
    (card.is_command()
        && !card.waiting
        && card.total == 1
        && row.clarify.is_none()
        && cards.next().is_none())
    .then_some(&card.id)
}

fn compact_overview(ws: &Ws) -> bool {
    ws.shell.narrow.width == WidthClass::Compact
        && right_content(ws) == (None, false, true)
        && ws.browser_pane.tools.tabs().is_empty()
}

pub(crate) fn overview_sheet(ws: &Ws) -> bool {
    compact_overview(ws) && ws.shell.shows(Side::Right) && !ws.shell.docks(Side::Right)
}

fn right_content(ws: &Ws) -> RightContent {
    let pane = &ws.browser_pane;
    (pane.tools.front(), pane.is_active(), ws.shell.overview_open)
}

fn is_empty(right: RightContent) -> bool {
    right == (None, false, false)
}

/// Brings the panels in line with the window, the chat and the setting before a frame is built.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let size = window.viewport_size();
    let was_narrow = !ws.shell.narrow.is_wide();
    let was_bar = ws.shell.status_bar_shown();
    let was_right = ws.live.narrow.shown == Some(Side::Right);
    let edges = ws.live.narrow.edges.unwrap_or_else(|| saved_edges(ws));
    ws.live.narrow.edges = Some(edges);
    ws.shell
        .narrow
        .resize(design(size.width), design(size.height));
    if !was_bar && ws.shell.status_bar_shown() {
        let this = cx.entity();
        window.defer(cx, move |_, cx| {
            this.update(cx, |ws, cx| ws.sync_status_bar(cx));
        });
    }

    let place = (
        ws.shell.active_nav,
        displayed_view_id(ws),
        ws.workspace.active_session_id.clone(),
    );
    let moved = ws.live.narrow.place.replace(place.clone()) != Some(place);
    let right = right_content(ws);
    let changed = ws.live.narrow.right.replace(right) != Some(right);
    if !ws.shell.narrow.is_wide() {
        let covering = !moved
            && !changed
            && overview_sheet(ws)
            && ws.shell.narrow.sheet.is_some_and(|s| s.pinned)
            && ws
                .live
                .narrow
                .covered
                .as_deref()
                .is_some_and(|id| lone_command(ws, cx) == Some(id));
        if !covering {
            ws.live.narrow.covered = None;
        }
        let waits = !covering && card_waits(ws, cx);
        let first_run = crate::first_run::is_effectively_open(ws);
        let narrow = &mut ws.shell.narrow;
        narrow.right_ready = !is_empty(right);
        narrow.edges = edges && !first_run && !covering;
        let right_open = narrow.sheet.is_some_and(|s| s.side == Side::Right);
        if moved {
            // Going somewhere is what the panel was opened for.
            narrow.sheet = None;
        } else if changed && !is_empty(right) {
            // Something was put on the right side, which nobody would see behind the edge.
            narrow.pin(Side::Right);
        } else if right_open && is_empty(right) {
            narrow.sheet = None;
        }
        narrow.set_card_waits(waits);
    }
    follow_focus(ws, window, cx);
    sync_overview_focus(ws, window, cx);
    // A tap, unlike Escape, must not return focus to the opener. The sheet
    // itself (and, on widening, its trigger) can still own dispatch until
    // the new tree is drawn. Leave a surviving or newly chosen owner alone.
    if ((was_right && ws.live.narrow.shown.is_none()) || (was_narrow && ws.shell.narrow.is_wide()))
        && let Some(old) = window.focused(cx)
    {
        let root = ws.focus.clone();
        window.defer(cx, move |w, cx| {
            if old.is_focused(w) && !old.is_rendered(w) && root.is_rendered(w) {
                w.focus(&root, cx);
            }
        });
    }
}

/// Moves the keyboard into a panel that opened and back to where it was when Escape, the pointer
/// or the shortcut closed it. After a choice or a click outside it stays where that put it.
fn follow_focus(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let now = ws.shell.narrow.sheet.map(|sheet| sheet.side);
    let before = std::mem::replace(&mut ws.live.narrow.shown, now);
    let hand_back = std::mem::take(&mut ws.live.narrow.hand_back);
    match (before, now) {
        (None, Some(_)) => {
            ws.live.narrow.back_to = window.focused(cx);
            let root = ws.focus.clone();
            window.focus(&root, cx);
        }
        (Some(_), None) => {
            // Keys must not go to a search box nobody sees.
            ws.workspace.sidebar.search_focused &= ws.shell.shows(Side::Left);
            let back = ws.live.narrow.back_to.take();
            if let Some(focus) = back.filter(|_| hand_back && ws.shell.active_nav.is_native()) {
                window.focus(&focus, cx);
            } else if window.focused(cx).is_none() {
                let root = ws.focus.clone();
                window.focus(&root, cx);
            }
        }
        _ => {}
    }
}

/// Handles a panel's shortcut or button in a narrow window; `false` in a wide one.
pub(crate) fn toggle(ws: &mut Ws, side: Side, cx: &mut Context<Ws>) -> bool {
    if ws.shell.narrow.is_wide() || !ws.shell.active_nav.is_native() {
        return false;
    }
    if side == Side::Right && is_empty(right_content(ws)) {
        // Nothing was chosen for that side yet, so it shows Overview.
        ws.shell.overview_open = true;
    }
    ws.live.narrow.right = Some(right_content(ws));
    if side == Side::Right
        && compact_overview(ws)
        && ws.shell.narrow.card_waits
        && ws.shell.narrow.sheet.is_none()
        && !crate::keymap_run::layer_blocks(ws)
        && !crate::menu_gate::any_workspace_popup_open(ws)
        && !ws.show_connect()
        && !ws.workspace.transcript.find.open
        && !crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        && let Some(id) = lone_command(ws, cx)
    {
        ws.live.narrow.covered = Some(id.to_owned());
        ws.live.narrow.interrupted.set(true);
        ws.shell.narrow.set_card_waits(false);
    }
    ws.shell.narrow.toggle(side);
    ws.live.narrow.hand_back = true;
    cx.notify();
    true
}

/// The sheet creates its own handle during layout. Remember that handle, not
/// a particular row: Tab must keep working if the contents change.
fn sync_overview_focus(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if !overview_sheet(ws) {
        ws.live.narrow.surface = None;
        ws.live.narrow.covered = None;
        return;
    }
    ws.live.narrow.suppress_repeat = true;
    if let Some(surface) = &ws.live.narrow.surface {
        if surface.is_rendered(window)
            && !surface.contains_focused(window, cx)
            && !crate::menu_gate::any_blocking_surface(ws, window, cx)
        {
            window.focus(surface, cx);
        }
    } else {
        cx.defer_in(window, |ws, w, cx| {
            if overview_sheet(ws)
                && let Some(owner) = w.focused(cx)
                && owner != ws.focus
                && owner.is_rendered(w)
            {
                ws.live.narrow.surface = Some(owner);
            }
        });
    }
}

/// A tab group orders stops but does not confine the walk. Return to the
/// surface at the edge; never leave dispatch on a control behind the scrim.
fn sheet_tab(surface: &FocusHandle, back: bool, w: &mut Window, cx: &mut App) {
    if back {
        w.focus_prev(cx);
    } else {
        w.focus_next(cx);
    }
    if !surface.contains_focused(w, cx) {
        w.focus(surface, cx);
    }
}

fn sheet_key(ws: &mut Ws, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Ws>) {
    if !overview_sheet(ws) || crate::menu_gate::any_blocking_surface(ws, w, cx) {
        return;
    }
    let key = &event.keystroke;
    let m = key.modifiers;
    let plain = !(m.control || m.alt || m.platform || m.function);
    if key.key == "escape" && plain && !m.shift && !event.is_held {
        escape(ws, cx);
    } else if let Some(surface) = &ws.live.narrow.surface {
        if !surface.contains_focused(w, cx) {
            w.focus(surface, cx);
        } else if plain && key.key == "tab" {
            sheet_tab(surface, m.shift, w, cx);
        } else if !plain
            && !event.is_held
            && ws.live.narrow.covered.is_none()
            && let Some(combo) =
                crate::keymap::combo_from_keystroke(key, crate::keymap_run::IS_MACOS)
            && crate::keymap_glue::with_keymap(cx, |map| {
                map.actions_for(&combo) == ["view.toggleReview"]
            })
        {
            // Review joins this sheet's tab strip. Keep chat shortcuts and ambiguous
            // bindings behind the scrim, and never open tools over a pending command.
            crate::keymap_run::try_key(ws, event, w, cx);
        } else if plain
            && !m.shift
            && !event.is_held
            && matches!(key.key.as_str(), "enter" | "space")
            && !surface.is_focused(w)
        {
            // A fresh activation of a control *inside* Overview.
            return;
        }
    }
    w.prevent_default();
    cx.stop_propagation();
}

/// A held activation can otherwise re-arm a button on the restored focus.
pub(crate) fn repeated_activation(ws: &mut Ws, event: &KeyDownEvent) -> bool {
    if !matches!(event.keystroke.key.as_str(), "enter" | "space" | "escape") {
        return false;
    }
    if !event.is_held {
        ws.live.narrow.suppress_repeat = false;
    }
    ws.live.narrow.suppress_repeat
}

/// Capture ahead of the workspace's shortcuts. The mouse listener runs
/// after the chat clears its pending press, but before clicks bubble up.
pub(crate) fn route_input(ws: &Ws, mut root: Div, cx: &Context<Ws>) -> Div {
    if overview_sheet(ws) {
        root = gpui::div()
            .size_full()
            .capture_key_down(cx.listener(sheet_key))
            .child(root);
    }
    let cancel = &ws.live.narrow.interrupted;
    if cancel.get() || (ws.shell.narrow.width == WidthClass::Compact && ws.shell.narrow.card_waits)
    {
        let (down, up) = (cancel.clone(), cancel.clone());
        root = root.child(
            gpui::canvas(
                |_, _, _| (),
                move |_, (), w, _| {
                    w.on_mouse_event(move |e: &MouseDownEvent, phase, _, _| {
                        if phase.capture() && e.button == MouseButton::Left {
                            down.set(false);
                        }
                    });
                    w.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                        if phase.capture() && e.button == MouseButton::Left && up.replace(false) {
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .size_0(),
        );
    }
    root
}

/// Opens the chat list in a narrow window; `false` in a wide one.
pub(crate) fn open_sidebar(ws: &mut Ws) -> bool {
    let narrow = &mut ws.shell.narrow;
    if narrow.is_wide() {
        return false;
    }
    narrow.pin(Side::Left);
    true
}

/// Escape closes an open panel.
pub(crate) fn escape(ws: &mut Ws, cx: &mut Context<Ws>) -> bool {
    if ws.shell.narrow.sheet.take().is_none() {
        return false;
    }
    ws.live.narrow.hand_back = true;
    cx.notify();
    true
}

/// The pointer left the panel. One of its menus lies partly outside, which is not leaving.
pub(crate) fn leave(ws: &mut Ws, cx: &mut Context<Ws>) {
    let bar = &ws.workspace.sidebar;
    let menu = bar.context_menu.is_some()
        || bar.project_menu.is_some()
        || bar.gateway_menu.is_some()
        || bar.filter.menu_open;
    if !menu && ws.shell.narrow.sheet.is_some_and(|s| !s.pinned) {
        ws.shell.narrow.leave();
        ws.live.narrow.hand_back = true;
        cx.notify();
    }
}

/// A chat was chosen, even the one already shown.
pub(crate) fn chat_chosen(ws: &mut Ws) {
    ws.shell.narrow.sheet = None;
}

#[cfg(test)]
#[path = "narrow_glue_tests.rs"]
mod tests;
