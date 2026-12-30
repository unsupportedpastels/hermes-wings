//! Single source of truth for whether a floating menu, picker, popover, tray,
//! panel, or modal blocks keyboard input from reaching the message box.
//!
//! Mirrors Desktop's `composerFocusBlockedBySurface` (`lib/keybinds/composer-focus-keys.ts`),
//! adapted to GPUI: while any blocking surface is open, focus moves off the
//! message box to `ws.focus` (keeping the prior handle to restore on keyboard
//! dismissal), and a root capture listener stops same-frame keys before they
//! can reach `composer_input` or the active group-chat composer.
//!
//! Inline typing-driven completions (`/` / `@` and group `@` mentions), passive
//! hover cards, tooltips, the non-modal find bar, and the inline hidden-agents
//! fold are intentionally excluded.

use gpui::{
    App, Bounds, Context, Div, FocusHandle, Focusable, InteractiveElement, KeyDownEvent, Pixels,
    Window,
};
use wings_composer::attach_menu::ComposerModal;
use wings_composer::model::ComposerMenu;
use wings_shell::model::NavDestination;
use wings_shell::narrow::Side;

use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_glue as gc;

/// Role bitmask selecting which keyboard or native-web-layer gate an overlay joins.
pub(crate) const POPUP: u16 = 1 << 0;
pub(crate) const LAYER: u16 = 1 << 1;
pub(crate) const EXTRA_MODAL: u16 = 1 << 2;
pub(crate) const APPROVAL_COVER: u16 = 1 << 3;
/// Hides web layers positioned above GPUI (`MacPluginOverlay` on macOS and
/// child-window backends on Windows/Linux).
pub(crate) const WEB_COVER: u16 = 1 << 4;
/// Sidebar-anchored popup whose horizontal span can be checked against a web
/// surface's bounds while the sidebar is docked side-by-side.
pub(crate) const SIDEBAR_LOCAL: u16 = 1 << 5;
pub(crate) const INLINE_PREVIEW_SELF: u16 = 1 << 6;
pub(crate) const FREE_TIER_SELF: u16 = 1 << 7;
/// Hides `MODAL_CONTENT` (130) `gpui::NativeView` sheets on macOS (`inline_preview`,
/// `free_tier_check`) because the overlay sits at `<= 130` (or is a secret prompt)
/// and could be punched through by `PaintNativeView`. Overlays strictly above 130
/// (`LIGHTBOX`, `OVER_MODAL_CONTENT`, `TOAST`, `SWITCHER`, `SETUP`, `FIELD_MENU`,
/// `CRASH`) paint cleanly on top of `NativeView` without hiding it.
pub(crate) const NATIVE_SHEET_COVER: u16 = 1 << 8;
/// Painted above the ordinary modal content used for approval and secret dialogs.
pub(crate) const OVER_QUESTION: u16 = 1 << 9;
pub(crate) const BLOCKING: u16 = POPUP | LAYER | EXTRA_MODAL;

/// Conservative sidebar menu widths (logical px, covering 256px context menus and
/// the 288px agent menu, plus the 224px cascading submenu) before window zoom.
const SIDEBAR_MENU_MAX_PX: f32 = 320.0;
const SIDEBAR_SUBMENU_EXTRA_PX: f32 = 240.0;

/// Options controlling whether an open overlay covers an above-GPUI web layer.
#[derive(Clone, Copy, Default)]
pub(crate) struct WebCover {
    pub(crate) bounds: Option<Bounds<Pixels>>,
    pub(crate) exclude: u16,
    pub(crate) include_toasts: bool,
}

pub(crate) struct SurfaceEntry {
    #[cfg(test)]
    pub(crate) name: &'static str,
    pub(crate) roles: u16,
    #[cfg(test)]
    pub(crate) files: &'static [&'static str],
    pub(crate) is_open: fn(&Ws) -> bool,
}

pub(crate) struct WindowSurfaceEntry {
    #[cfg(test)]
    pub(crate) name: &'static str,
    pub(crate) roles: u16,
    pub(crate) is_open: fn(&Ws, &Window, &App) -> bool,
}

const P: u16 = POPUP;
const L: u16 = LAYER;
const E: u16 = EXTRA_MODAL;
const A: u16 = APPROVAL_COVER;
const W: u16 = WEB_COVER;
const S: u16 = SIDEBAR_LOCAL;
const IP: u16 = INLINE_PREVIEW_SELF;
const FT: u16 = FREE_TIER_SELF;
const N: u16 = NATIVE_SHEET_COVER;

macro_rules! surface_table {
    ($($name:literal : $roles:expr => [$($file:literal),*] => $open:expr;)*) => {
        &[$(SurfaceEntry {
            #[cfg(test)]
            name: $name,
            roles: $roles,
            #[cfg(test)]
            files: &[$($file),*],
            is_open: $open,
        }),*]
    };
}

/// Single shared registry of workspace-owned floating menus and dialogs read by
/// [`any_workspace_popup_open`], [`any_blocking_surface`], `keymap_run::layer_blocks`,
/// `approval_glue::is_covered`, [`any_web_cover`], and [`any_native_sheet_cover`].
pub(crate) const WORKSPACE_SURFACES: &[SurfaceEntry] = surface_table! {
    "composer.open_menu": P | W => [] => |w| w.workspace.composer.open_menu != ComposerMenu::None;
    "composer.open_menu_non_voice": A => [] => |w| !matches!(w.workspace.composer.open_menu, ComposerMenu::None | ComposerMenu::Voice);
    "composer.completion": W => [] => |w| w.workspace.composer.completion_open;
    "composer.status_menu": P | A | W => [] => |w| w.workspace.composer.status_ui.menu.is_some();
    "sidebar.context_menu": P | A | W | S => [] => |w| w.workspace.sidebar.context_menu.is_some();
    "sidebar.active_submenu": P | A | W | S => [] => |w| w.workspace.sidebar.active_submenu.is_some();
    "sidebar.fleet_menu": P | A | W | S => [] => |w| w.workspace.sidebar.fleet.menu_chat.is_some();
    "sidebar.gateway_menu": P | A | W | S => [] => |w| w.workspace.sidebar.gateway_menu.is_some();
    "sidebar.project_menu_visible": P => [] => |w| project_menu_visible(&w.workspace.sidebar);
    "sidebar.project_menu_any": A | W | S => [] => |w| w.workspace.sidebar.project_menu.is_some();
    "sidebar.filter_menu": P | A | W | S => [] => |w| w.workspace.sidebar.filter.menu_open;
    "group_chats.sidebar_menu": P | A | W | S => [] => |w| w.group_chats.sidebar.menu_room_id.is_some();
    "group_chats.room_menu": P | A | W => ["group_chat_header.rs"] => gc::has_room_menu;
    "switcher": P | A | W | OVER_QUESTION => [] => |w| w.switcher.is_open();
    "shell.command_palette": P | A | W | OVER_QUESTION => [] => |w| w.shell.command_palette_open;
    "shell.notifications": P | A | W => [] => |w| w.shell.notifications_open;
    "shell.status_bar_menu": P | A | W => [] => |w| w.shell.status_bar_menu.is_some();
    "shell.chip_menu": P | A | W => [] => |w| w.shell.chip_menu.is_some();
    "shell.context_usage_panel": P | A | W => [] => |w| w.shell.context_usage_panel.is_some();
    "shell.tab_menu": P | A | W => [] => |w| w.shell.tab_menu_open;
    "sidebar.new_split": P | L | A | W | N => ["chat_split_menu.rs"] => |w| w.live.split_menu.is_some();
    "shell.tab_context_menu": P | A | W => [] => |w| w.shell.tab_context_menu.is_some();
    "shell.tab_chat": P | A | W => [] => |w| w.shell.tab_chat.open.is_some();
    "shell.empty_menu": P | A | W => [] => |w| w.shell.empty_menu.is_some();
    "overview.more_menu": P | A | W => [] => |w| w.workspace.overview.more_open;
    "right_panel.menus": P | A | W => ["right_panel/tabs.rs", "right_panel/files/menu.rs", "right_panel/files/export.rs", "right_panel/review/menu.rs", "right_panel/terminal/view.rs"] => |w| w.browser_pane.tools.has_any_menu();
    "browser_pane.more_menu": P | A | W => ["browser_pane_menu.rs"] => |w| w.browser_pane.extras.more_menu.is_some();
    "live.chip_menu": P | A | W => ["stage_pill_menu.rs"] => |w| w.live.chip_menu;
    "image_lightbox.menu": P | A | W => ["image_context_menu.rs"] => |w| w.image_lightbox.menu.is_some();
    "transcript.selection_menu": P | A | W => ["image_context_menu.rs"] => |w| w.workspace.transcript.selection.has_context_menu();
    "group_chats.room_selection_menu": P | A | W => [] => gc::has_room_selection_menu;
    "approval_ui.menu": P | W => [] => |w| w.workspace.transcript.approval_ui.menu.is_some();
    "transcript.embed_menu": P | A | W => [] => |_| wings_transcript::embed_state::has_open_menu();
    "first_run": L | A | W | OVER_QUESTION => ["first_run_view.rs"] => crate::first_run::is_effectively_open;
    "live.secret_prompts": L | A | W | N => ["secret_prompt_modal.rs", "agent_tour.rs", "device_page.rs", "model_switch_modal.rs"] => |w| w.live.secret_prompts.is_open();
    "rename_modal": L | A | W | N => ["rename_modal.rs"] => |w| w.rename.is_some();
    "delete_modal": L | A | W | N => ["delete_modal.rs"] => |w| w.delete.is_some();
    "deep_link_confirm": L | A | W | N => ["deep_link_modal.rs"] => |w| w.deep_link_confirm.is_some();
    "open_failed": L | A | W | OVER_QUESTION => ["open_failed.rs"] => |w| w.open_failed.is_some();
    "image_lightbox": L | A | W | OVER_QUESTION => ["image_lightbox_view.rs"] => |w| w.image_lightbox.is_open();
    "group_chats.create": L | A | W | N => ["group_chat_dialog_view.rs"] => |w| w.group_chats.create.is_some();
    "group_chats.disband": L | A | W | N => ["group_chat_dialog_view.rs"] => |w| w.group_chats.disband.is_some();
    "live.agent_meta_groups": L | A | W | N => ["manage_groups.rs"] => |w| w.live.agent_meta.groups.is_some();
    "composer.modal": L | A | W | N => [] => |w| w.workspace.composer.menu_ui.modal != ComposerModal::None;
    "approval_ui.confirm": L | W | N => [] => |w| w.workspace.transcript.approval_ui.confirm.is_some();
    "right_panel.confirm": L | A | W | N => ["right_panel/confirm.rs"] => |w| w.browser_pane.tools.is_asking();
    "status_card.dialog": L | A | W | N => ["status_card/dialogs_view.rs", "status_card/worktree_view.rs"] => |w| w.status_card.is_asking(w);
    "live.folder_picker": L | A | W | N => ["folder_picker.rs"] => |w| w.live.folder_picker.is_some();
    "live.layout_editor": A | W | N => ["layout_editor/view.rs"] => crate::layout_editor::is_open;
    "live.layout_zone_editor": L | A | W | N => ["layout_editor/zone_view.rs"] => crate::layout_editor::is_zone_open;
    "prompts.restore": L | A | W | N => [] => |w| w.prompts.is_asking();
    "shell.guidance": E | A | W | N => [] => |w| w.shell.guidance.open.is_some();
    "inline_preview": E | A | W | IP | N => ["inline_preview_view.rs"] => Ws::is_inline_preview_open;
    "live.connection_setup": E | A | W | N => ["connection_glue.rs"] => |w| w.live.connection_setup.is_some();
    "live.error_report": E | A | W | N => ["error_report.rs"] => |w| w.live.error_report.dialog.is_some();
    "live.free_tier_check": E | A | W | FT | N => ["free_tier_check.rs"] => |w| w.live.free_tier_check.is_shown();
    "group_chats.room_modal": E | A | W | N => [] => gc::has_room_modal;
    "transcript.mermaid_modal": E | A | W => [] => |_| wings_transcript::mermaid::is_diagram_modal_open();
    "composer.detached_hold": E | A | W | N => [] => |w| w.workspace.composer.queued_messages.iter().any(|m| m.detached_hold.as_ref().is_some_and(|h| h.progress.is_some()));
};

/// Window-scoped leaf-crate pickers read alongside [`WORKSPACE_SURFACES`].
pub(crate) const WINDOW_SURFACES: &[WindowSurfaceEntry] = &[
    WindowSurfaceEntry {
        #[cfg(test)]
        name: "transcript.reaction_picker",
        roles: P | A | W,
        is_open: |_, w, cx| wings_transcript::has_open_reaction_picker(w, cx),
    },
    WindowSurfaceEntry {
        #[cfg(test)]
        name: "sidebar.new_session_picker",
        roles: P | A | W | S,
        is_open: |_, w, cx| wings_sidebar::is_new_session_picker_open(w, cx),
    },
    WindowSurfaceEntry {
        #[cfg(test)]
        name: "ui.field_menu",
        roles: P | A | W,
        is_open: |_, w, cx| wings_ui::field_menu::is_open(w, cx),
    },
];

/// Returns `true` when any workspace-scoped entry matching `mask` is open.
pub(crate) fn any_workspace_surface(ws: &Ws, mask: u16) -> bool {
    WORKSPACE_SURFACES
        .iter()
        .any(|entry| entry.roles & mask != 0 && (entry.is_open)(ws))
}

/// A confirmation rendered over the window can be owned by its chat.
/// Test both before dispatching a command, including remapped shortcuts.
pub(crate) fn layer_open(ws: &Ws, cx: &App) -> bool {
    crate::keymap_run::layer_blocks(ws)
        || ws
            .front_pane(cx)
            .is_some_and(|p| crate::keymap_run::layer_blocks(p.read(cx)))
}

/// Returns `true` when any workspace- or window-scoped entry matching `mask` is open.
pub(crate) fn any_surface(ws: &Ws, window: &Window, cx: &App, mask: u16) -> bool {
    any_workspace_surface(ws, mask)
        || WINDOW_SURFACES
            .iter()
            .any(|entry| entry.roles & mask != 0 && (entry.is_open)(ws, window, cx))
}

fn spans_overlap(left: f32, right: f32, surface: Bounds<Pixels>) -> bool {
    left < f32::from(surface.right()) && right > f32::from(surface.left())
}

/// Returns `true` if open sidebar-local popups may intersect `surface` horizontally.
/// Fails closed when the sidebar is a floating sheet, `surface` is unknown, or an anchor is absent.
fn sidebar_menus_overlap(
    ws: &Ws,
    window: Option<&Window>,
    cx: Option<&App>,
    surface: Option<Bounds<Pixels>>,
    window_sidebar_picker_open: bool,
) -> bool {
    let Some(surface) = surface else {
        return true;
    };
    if !ws.shell.docks(Side::Left) {
        return true;
    }
    let zoom = cx
        .map(|cx| {
            let pct = crate::bootstrap::window_zoom::level_to_percent(
                crate::bootstrap::window_zoom::current_level(cx),
            );
            (pct as f32 / 100.0).max(1.0)
        })
        .unwrap_or(1.0);
    let sb = &ws.workspace.sidebar;
    let extra = if sb.active_submenu.is_some() {
        SIDEBAR_SUBMENU_EXTRA_PX * zoom
    } else {
        0.0
    };
    let menu_w = SIDEBAR_MENU_MAX_PX * zoom + extra;
    let mirrored = ws.shell.mirrored_dock();
    let unanchored = sb.project_menu.is_some()
        || sb.filter.menu_open
        || sb.fleet.menu_chat.is_some()
        || window_sidebar_picker_open
        || (ws.group_chats.sidebar.menu_room_id.is_some()
            && ws.group_chats.sidebar.menu_anchor.is_none())
        || (sb.active_submenu.is_some() && sb.context_menu.is_none());
    if unanchored {
        let (rail, col) = (
            ws.shell.docked_rail_width(),
            ws.shell.sidebar_width.max(0.0),
        );
        if mirrored {
            let Some(win) = window else { return true };
            let win_w = f32::from(win.viewport_size().width);
            return spans_overlap(win_w - rail - col - menu_w, win_w - rail, surface);
        }
        return spans_overlap(rail, rail + col + menu_w, surface);
    }
    let anchors = [
        sb.context_menu.as_ref().map(|m| m.anchor.x),
        sb.gateway_menu.as_ref().map(|m| m.anchor.x),
        ws.group_chats
            .sidebar
            .menu_room_id
            .as_ref()
            .and_then(|_| ws.group_chats.sidebar.menu_anchor.map(|p| p.x)),
    ];
    let mut saw_anchor = false;
    for x in anchors.into_iter().flatten() {
        saw_anchor = true;
        let x = f32::from(x);
        let hit = if mirrored {
            spans_overlap(x - menu_w, x + menu_w, surface)
        } else {
            spans_overlap(x, x + menu_w, surface)
        };
        if hit {
            return true;
        }
    }
    !saw_anchor
}

fn any_workspace_web_cover_in(
    ws: &Ws,
    window: Option<&Window>,
    cx: Option<&App>,
    opts: WebCover,
) -> bool {
    if opts.include_toasts && ws.shell.toasts_need_room() {
        return true;
    }
    let mut sidebar_open = false;
    for entry in WORKSPACE_SURFACES {
        if entry.roles & WEB_COVER == 0 || entry.roles & opts.exclude != 0 {
            continue;
        }
        if !(entry.is_open)(ws) {
            continue;
        }
        if entry.roles & SIDEBAR_LOCAL != 0 {
            sidebar_open = true;
            continue;
        }
        return true;
    }
    sidebar_open && sidebar_menus_overlap(ws, window, cx, opts.bounds, false)
}

/// Workspace-only check for above-GPUI web layers (callers without `window`/`cx`).
pub(crate) fn any_workspace_web_cover(ws: &Ws, opts: WebCover) -> bool {
    any_workspace_web_cover_in(ws, None, None, opts)
}

/// Workspace + `device_consent` check for above-GPUI web layers (callers without `window`).
pub(crate) fn any_workspace_web_cover_cx(ws: &Ws, cx: &App, opts: WebCover) -> bool {
    crate::device_consent::is_shown(ws, cx) || any_workspace_web_cover_in(ws, None, Some(cx), opts)
}

/// Full check (workspace surfaces, `device_consent`, window-scoped pickers, sidebar geometry)
/// for whether an above-GPUI web layer should be hidden behind native UI.
pub(crate) fn any_web_cover(ws: &Ws, window: &Window, cx: &App, opts: WebCover) -> bool {
    if crate::device_consent::is_shown(ws, cx)
        || any_workspace_web_cover_in(ws, Some(window), Some(cx), opts)
    {
        return true;
    }
    WINDOW_SURFACES.iter().any(|entry| {
        entry.roles & WEB_COVER != 0
            && entry.roles & opts.exclude == 0
            && (entry.is_open)(ws, window, cx)
            && (entry.roles & SIDEBAR_LOCAL == 0
                || sidebar_menus_overlap(ws, Some(window), Some(cx), opts.bounds, true))
    })
}

/// Whether a `MODAL_CONTENT` (130) `gpui::NativeView` sheet on macOS must hide behind
/// `device_consent` or a same-tier (`<= 130`) / secret-prompt modal.
pub(crate) fn any_native_sheet_cover(ws: &Ws, cx: &App, exclude: u16) -> bool {
    crate::device_consent::is_shown(ws, cx)
        || WORKSPACE_SURFACES.iter().any(|entry| {
            entry.roles & NATIVE_SHEET_COVER != 0
                && entry.roles & exclude == 0
                && (entry.is_open)(ws)
        })
}

fn project_menu_visible(sb: &wings_sidebar::model::SidebarState) -> bool {
    let Some(key) = sb.project_menu.as_deref() else {
        return false;
    };
    let mut found = false;
    for p in &sb.projects {
        let (matches, owner) = match &p.owner {
            None => (
                p.id == key,
                sb.agents
                    .iter()
                    .find(|a| a.selected)
                    .or_else(|| sb.agents.first())
                    .map_or("default", |a| a.profile.as_str()),
            ),
            Some(o) => {
                let machine = o.connection_id.as_deref().unwrap_or_default();
                let expected = format!("{machine}\x1f{}\x1f{}", o.profile, p.id);
                (expected == key, o.profile.as_str())
            }
        };
        if matches {
            found = true;
            if !sb.is_agent_collapsed(owner) {
                return true;
            }
        }
    }
    !found
}
/// Returns `true` when any workspace-owned floating menu, picker, submenu,
/// popover, tray, panel, or list is open.
pub(crate) fn any_workspace_popup_open(ws: &Ws) -> bool {
    any_workspace_surface(ws, POPUP)
}

/// Returns `true` when any popup, including window-scoped leaf-crate pickers
/// (reaction picker and sidebar New chat agent picker), is open in `window`.
pub(crate) fn any_popup_open(ws: &Ws, window: &Window, cx: &App) -> bool {
    any_surface(ws, window, cx, POPUP)
}

/// Returns `true` when any popup, menu, picker, or modal covers the workspace
/// and must prevent keys from reaching the message box.
pub(crate) fn any_blocking_surface(ws: &Ws, window: &Window, cx: &App) -> bool {
    any_surface(ws, window, cx, BLOCKING)
}

/// Returns `true` when focus currently sits in the chat or group-chat message box.
fn is_message_box_focused(ws: &Ws, window: &Window, cx: &App) -> bool {
    ws.composer_input.focus_handle(cx).is_focused(window)
        || ws.front_pane(cx).is_some_and(|p| {
            p.read(cx)
                .composer_input
                .focus_handle(cx)
                .is_focused(window)
        })
        || ws
            .group_chats
            .room_input()
            .is_some_and(|input| input.focus_handle(cx).is_focused(window))
}

/// Returns `true` when focus currently sits in a background pane or row whose
/// key handlers must not act while a floating popup/menu is open.
fn is_background_pane_focused(ws: &Ws, window: &Window, cx: &App) -> bool {
    ws.browser_pane.tools.has_pane_focus(window)
        || crate::right_panel::terminal::has_focus(ws, window, cx)
        || wings_sidebar::row_gestures::clicked_row_focused(window, cx)
}

pub(crate) fn can_restore_to(ws: &Ws, handle: &FocusHandle, cx: &App) -> bool {
    if *handle == ws.composer_input.focus_handle(cx) {
        return ws.shell.active_nav == NavDestination::Chats
            && !ws.show_connect()
            && !gc::has_active_room(ws);
    }
    if ws
        .group_chats
        .room_input()
        .is_some_and(|input| input.focus_handle(cx) == *handle)
    {
        return ws.shell.active_nav == NavDestination::Chats && gc::has_active_room(ws);
    }
    if *handle == ws.rename_input.focus_handle(cx) {
        return ws.rename.is_some()
            || ws.workspace.composer.menu_ui.modal
                != wings_composer::attach_menu::ComposerModal::None;
    }
    if *handle == ws.gateway_input.focus_handle(cx) || *handle == ws.token_input.focus_handle(cx) {
        return ws.show_connect();
    }
    if *handle == ws.clarify_input.focus_handle(cx) {
        return ws.clarify_slot.target.is_some();
    }
    if *handle == ws.prompts.input.focus_handle(cx) {
        return ws.prompts.shown.is_some() || ws.prompts.is_asking();
    }
    if *handle == ws.find.input.focus_handle(cx) {
        return ws.workspace.transcript.find.open;
    }
    if ws
        .live
        .chat_searches
        .input()
        .is_some_and(|input| input.focus_handle(cx) == *handle)
    {
        return ws.shell.active_nav == NavDestination::Chats
            && ws.shell.shows(wings_shell::narrow::Side::Left)
            && ws.workspace.sidebar.is_search_visible();
    }
    if *handle == ws.browser_pane.url_input.focus_handle(cx) {
        return ws.browser_pane.mode
            == crate::workspace_actions::browser_pane::RightPaneMode::Browser;
    }
    if ws
        .trigger_bounds
        .steer_input()
        .is_some_and(|input| input.focus_handle(cx) == *handle)
    {
        return ws.shell.active_nav == NavDestination::Chats
            && ws.workspace.composer.show_status_grip
            && ws.workspace.composer.status_drawer_open
            && ws.workspace.composer.subagents.expanded
            && ws.workspace.composer.subagents.selected_id.is_some();
    }
    if crate::tab_menu_glue::list_input_matches(handle, cx) {
        return ws.shell.tab_menu_open && ws.shell.tab_list.is_some();
    }
    true
}

/// Returns `true` when `handle` belongs to a search input owned by the popup
/// itself (command palette, model picker, or tab list), which must never be recorded as
/// `gate_back_to` or restored after the popup tears it down.
pub(crate) fn is_popup_own_input(ws: &Ws, handle: &FocusHandle, cx: &App) -> bool {
    ws.palette
        .input()
        .is_some_and(|i| i.focus_handle(cx) == *handle)
        || ws
            .trigger_bounds
            .model_search_input()
            .is_some_and(|i| i.focus_handle(cx) == *handle)
        || crate::tab_menu_glue::list_input_matches(handle, cx)
        || crate::layout_editor::owns_input(ws, handle, cx)
}

/// Records the currently focused element before `pending_focus_root` moves focus
/// to `ws.focus` so overlays opened without a `Window` (e.g. `image_context_menu`
/// or `open_failed`) still return focus to where it was when dismissed.
pub(crate) fn remember_popup_opener(ws: &mut Ws, window: &Window, cx: &App) {
    if any_blocking_surface(ws, window, cx)
        && ws
            .live
            .menu_focus
            .return_stack
            .has_newly_opened(ws, window, cx)
    {
        crate::focus_return::remember_opener(ws, Some(window), cx, true);
    }
}

/// Moves focus off the message box whenever a blocking surface opens so neither
/// `KeyDownEvent`, `KeyBinding` actions, nor OS IME input can land in the draft,
/// and returns focus via [`crate::focus_return`] when a layer closes.
pub(crate) fn sync_focus(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let root_menu_id = wings_ui::menu_nav::root_menu_id(window, cx);
    wings_ui::menu_nav::begin_frame(window, cx);
    let was_open = ws.live.menu_focus.gate_was_open;
    let open = crate::focus_return::sync(ws, window, cx, root_menu_id);
    ws.live.menu_focus.gate_was_open = open;
    if !open {
        return;
    }
    let popup = any_popup_open(ws, window, cx);
    let focused = window.focused(cx);
    let background = popup
        && (ws.browser_pane.tools.has_pane_focus(window)
            || crate::right_panel::terminal::has_focus(ws, window, cx)
            || (!was_open && wings_sidebar::row_gestures::clicked_row_focused(window, cx)));
    let stale = focused
        .as_ref()
        .is_some_and(|h| *h != ws.focus && !can_restore_to(ws, h, cx));
    if is_message_box_focused(ws, window, cx) {
        ws.workspace.composer.focused = false;
        window.focus(&ws.focus, cx);
    } else if background || stale {
        window.focus(&ws.focus, cx);
    }
}

/// Returns `true` when `dest` corresponds to a Desktop `OVERLAY_VIEWS` modal card
/// (`routes.ts:183-192`), which `Escape` closes back to Chats (`overlay-view.tsx:365`).
/// Workspace pages (`/connections`, `/capabilities`, `/artifacts`, `/inbox`, onboarding,
/// plugins) are NOT overlay views and stay open on `Escape`.
pub(crate) const fn is_overlay_destination(dest: NavDestination) -> bool {
    matches!(
        dest,
        NavDestination::Agents
            | NavDestination::Routines
            | NavDestination::Settings
            | NavDestination::Updates
            | NavDestination::Account
            | NavDestination::LocalModels
    )
}

/// Records the focus handle that opened a dialog (Delete, Rename, ImageLightbox,
/// or diagram overlay).
pub(crate) fn remember_dialog_opener(ws: &mut Ws, window: Option<&Window>, cx: &App) {
    crate::focus_return::remember_opener(ws, window, cx, false);
}

/// Returns focus to the trigger recorded on the shared [`crate::focus_return`] stack,
/// or falls back to `ws.focus` if none was recorded or the target is no longer valid.
pub(crate) fn restore_dialog_opener(
    ws: &mut Ws,
    window: Option<&mut Window>,
    cx: &mut Context<Ws>,
) {
    let Some(win) = window else {
        crate::focus_return::arm_same_frame_restore(ws);
        ws.pending_focus_root = true;
        return;
    };
    crate::focus_return::arm_same_frame_restore(ws);
    let root_menu_id = wings_ui::menu_nav::root_menu_id(win, cx);
    ws.live.menu_focus.gate_was_open = crate::focus_return::sync(ws, win, cx, root_menu_id);
}

/// Restores focus captured before a blocking overlay opened, once that layer closes.
pub(crate) fn restore_focus_if_clear(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let root_menu_id = wings_ui::menu_nav::root_menu_id(window, cx);
    ws.live.menu_focus.gate_was_open = crate::focus_return::sync(ws, window, cx, root_menu_id);
}

pub(crate) fn restore_handle(
    ws: &mut Ws,
    target: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    ws.pending_focus_root = false;
    if *target == ws.composer_input.focus_handle(cx) {
        ws.focus_composer(window, cx);
    } else if ws
        .live
        .chat_searches
        .input()
        .is_some_and(|i| i.focus_handle(cx) == *target)
    {
        ws.workspace.composer.focused = false;
        ws.workspace.sidebar.search_focused = true;
        window.focus(target, cx);
    } else if ws
        .group_chats
        .room_input()
        .is_some_and(|i| i.focus_handle(cx) == *target)
    {
        ws.workspace.composer.focused = false;
        ws.workspace.sidebar.search_focused = false;
        window.focus(target, cx);
    } else {
        window.focus(target, cx);
    }
}

/// Attaches the root capture-phase guard after `approval_glue::attach` so
/// approval, permission, and password cards continue to win over everything.
pub(crate) fn attach(root: Div, cx: &mut Context<Ws>) -> Div {
    root.capture_key_down(cx.listener(capture_key))
}

/// Dispatches `event` to the deepest active [`wings_ui::menu_nav`] menu when
/// no specialized picker/modal (model picker, switcher, preview, status card)
/// owns the keyboard.
pub(crate) fn try_menu_nav_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    if ws.workspace.composer.open_menu == ComposerMenu::Model
        || ws.switcher.is_open()
        || ws.is_inline_preview_open()
        || ws.status_card.is_asking(ws)
    {
        return false;
    }
    if wings_ui::menu_nav::handle_key(event, window, cx) {
        cx.stop_propagation();
        cx.notify();
        return true;
    }
    false
}

fn capture_key(ws: &mut Ws, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Ws>) {
    let blocks_msg = is_message_box_focused(ws, window, cx) && any_blocking_surface(ws, window, cx);
    let blocks_pane = is_background_pane_focused(ws, window, cx) && any_popup_open(ws, window, cx);
    if !blocks_msg && !blocks_pane {
        return;
    }
    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
        ws.handle_key_down(event, window, cx);
        cx.stop_propagation();
        return;
    }
    gc::handle_key_down(ws, event, window, cx);
    cx.stop_propagation();
}

/// Dismisses workspace-owned menus not already handled in `dismiss_transient_overlays`.
pub(crate) fn dismiss_extra_menus(ws: &mut Ws) -> bool {
    if ws.live.split_menu.take().is_some()
        || ws.workspace.transcript.selection.dismiss_context_menu()
        || gc::dismiss_room_selection_menu(ws)
        || gc::dismiss_room_menu(ws)
        || ws.group_chats.sidebar.dismiss_menu()
        || std::mem::take(&mut ws.workspace.overview.more_open)
        || ws.browser_pane.tools.dismiss_menus()
        || ws.browser_pane.extras.more_menu.take().is_some()
        || ws.workspace.composer.status_ui.menu.take().is_some()
        || wings_transcript::embed_state::dismiss_menu()
    {
        return true;
    }
    if ws.shell.chip_menu.is_some() {
        ws.shell.close_chip_menu();
        return true;
    }
    false
}

/// A menu in the front editor is above sidebar search. Do not fall
/// through to clearing the search or stopping a turn under the menu.
pub(crate) fn dismiss_chat_popup(ws: &Ws, cx: &mut Context<Ws>) -> bool {
    let Some(pane) = ws.front_pane(cx) else {
        return false;
    };
    if !any_workspace_popup_open(pane.read(cx)) {
        return false;
    }
    ws.on_front(cx, |chat, cx| {
        // The approval key handler yields to sidebar search. Dismiss the
        // open choice list before clearing that search, without deciding.
        if chat.workspace.transcript.approval_ui.menu.take().is_some() {
            cx.notify();
            return true;
        }
        chat.dismiss_transient_overlays(cx)
    })
    .unwrap_or(false)
}

/// Dismisses window-scoped leaf-crate pickers (reaction picker and New chat agent picker).
pub(crate) fn dismiss_window_menus(window: &mut Window, cx: &mut App) -> bool {
    wings_ui::field_menu::dismiss(window, cx)
        || wings_transcript::dismiss_reaction_pickers(window, cx)
        || wings_sidebar::dismiss_new_session_picker(window, cx)
}

#[cfg(test)]
#[path = "menu_gate_extra_tests.rs"]
mod extra_tests;
#[cfg(test)]
#[path = "feel_keys_tests.rs"]
mod feel_tests;
#[cfg(test)]
#[path = "focus_return_tests.rs"]
mod focus_return_tests;
#[cfg(test)]
#[path = "menu_nav_p11_tests.rs"]
mod nav_p11_tests;
#[cfg(test)]
#[path = "menu_nav_tests.rs"]
mod nav_tests;
#[cfg(test)]
#[path = "overlay_cover_tests.rs"]
mod overlay_cover_tests;
#[cfg(test)]
#[path = "menu_gate_tests.rs"]
mod tests;
