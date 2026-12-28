//! Deferred Portal session row context menu matching `session-actions-menu.tsx` (`519585b`).

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::spacing;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    CONTEXT_MENU_MIN_WIDTH, MENU_PADDING, MENU_ROW_MIN_HEIGHT, MENU_VIEWPORT_MARGIN,
    deferred_anchored_menu, menu_row, menu_row_base, menu_surface,
};
use wings_ui::z_order;

use crate::agents::fleet_machine::owned_handler;
use crate::model::{
    ContextSubmenu, SessionColor, SidebarAction, SidebarActionHandler, SidebarContextMenu,
    SidebarState, on_click_action,
};
use crate::state::session_colors::{render_appearance_submenu, session_color_for_id};

#[path = "context_menu_collisions.rs"]
pub(crate) mod context_menu_collisions;
#[path = "context_menu_extra.rs"]
pub(crate) mod context_menu_extra;
#[path = "context_submenu.rs"]
pub(crate) mod context_submenu;
#[path = "context_submenu_aim.rs"]
mod context_submenu_aim;
#[path = "gateway_menu.rs"]
pub(crate) mod gateway_menu;
#[path = "project_menu.rs"]
pub(crate) mod project_menu;
use context_submenu::{
    MoveToProjectMenuData, open_submenu, render_move_to_project_submenu,
    resolve_move_to_project_menu,
};

enum OpenSubmenu {
    MoveToProject(MoveToProjectMenuData),
    Appearance(Option<SessionColor>),
}

impl OpenSubmenu {
    const fn kind(&self) -> ContextSubmenu {
        match self {
            Self::MoveToProject(_) => ContextSubmenu::MoveToProject,
            Self::Appearance(_) => ContextSubmenu::Appearance,
        }
    }
}

const MENU_OFFSET_Y_PX: f32 = 4.0;
const SUBMENU_CHEVRON_PX: f32 = 16.0;
/// Fallback height cap when viewport height is non-finite (exceeds the 421px full menu height).
pub(crate) const CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX: f32 = 480.0;
const CONTEXT_MENU_DARK_BORDER_Y_PX: f32 = 2.0;

/// What the menu knows about its chat.
#[derive(Clone, Copy, Default)]
struct ChatFacts {
    unread: bool,
    can_open_in_terminal: bool,
    already_open: bool,
    pin_pending: bool,
    seq: u64,
}

#[derive(Clone, Copy)]
struct SurfaceOpts {
    facts: ChatFacts,
    attach_dismiss: bool,
    max_height_px: f32,
}

#[derive(IntoElement)]
struct ContextMenuPopover {
    menu: SidebarContextMenu,
    facts: ChatFacts,
    mode: context_menu_collisions::ResolvedMenu,
    submenu: Option<OpenSubmenu>,
    theme: Theme,
    handler: SidebarActionHandler,
}

impl RenderOnce for ContextMenuPopover {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if matches!(self.mode, context_menu_collisions::ResolvedMenu::Stale) {
            let dismiss = Rc::clone(&self.handler);
            window.defer(cx, move |w, cx| {
                dismiss(SidebarAction::DismissContextMenu, w, cx);
            });
            return div();
        }
        let max_h = resolved_context_menu_max_height(
            design(window.viewport_size().height),
            window.client_inset().map(design),
        );
        if let context_menu_collisions::ResolvedMenu::UnpinOnly {
            owner,
            generation,
            seq,
            pending,
        } = self.mode
        {
            return build_unpin_only_surface(
                &self.menu.session_id,
                &owner,
                (generation, seq, pending, max_h),
                &self.theme,
                &self.handler,
            );
        }
        let aim = context_submenu_aim::SubmenuAim::use_state(window, cx);
        let active_kind = self.submenu.as_ref().map(OpenSubmenu::kind);
        aim.update(cx, |s, _| s.sync_open(active_kind));
        let main_surface = build_context_menu_surface_inner(
            &self.menu,
            SurfaceOpts {
                facts: self.facts,
                attach_dismiss: self.submenu.is_none(),
                max_height_px: max_h,
            },
            active_kind,
            Some(&aim),
            &self.theme,
            &self.handler,
        );
        let wrapped_main =
            context_submenu_aim::wrap_main(&aim, active_kind, main_surface, &self.handler);
        let Some(submenu) = self.submenu else {
            return wrapped_main;
        };
        let kind = submenu.kind();
        let dismiss_handler = Rc::clone(&self.handler);
        let aim_out = aim.clone();
        let submenu_surface = match submenu {
            OpenSubmenu::MoveToProject(data) => render_move_to_project_submenu(
                &self.menu.session_id,
                &data,
                max_h,
                &self.theme,
                &self.handler,
            ),
            OpenSubmenu::Appearance(selected) => render_appearance_submenu(
                &self.menu.session_id,
                selected,
                &self.theme,
                &self.handler,
            ),
        };
        let attached =
            context_submenu_aim::attach_submenu(kind, &aim, self.menu.anchor, submenu_surface, cx);
        div()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_mouse_down(MouseButton::Right, stop_mouse_down)
            .on_mouse_down_out(move |_, window, cx| {
                if aim_out.read(cx).submenu_contains(window.mouse_position()) {
                    return;
                }
                dismiss_handler(SidebarAction::DismissContextMenu, window, cx);
            })
            .child(wrapped_main)
            .child(attached)
    }
}

/// Resolves the maximum outer height of the context menu within the viewport and margin gutters.
pub(crate) fn resolved_context_menu_max_height(
    viewport_height: f32,
    client_inset: Option<f32>,
) -> f32 {
    if !viewport_height.is_finite() {
        return CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX;
    }
    let inset = client_inset
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.max(0.0));
    let margin = (MENU_VIEWPORT_MARGIN + inset).min(f32::MAX * 0.25);
    (viewport_height - 2.0 * margin).max(MENU_ROW_MIN_HEIGHT)
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

/// Builds an edge-to-edge 1px hairline separator (`-mx-1 my-1 h-px`,
/// `519585b` `context-menu.tsx:114`, `dropdown-menu.tsx:664`, `portal-floating.css:194-197`).
///
/// Omits `w_full()` so GPUI's layout engine stretches the negative inline margins symmetrically
/// across the `MENU_PADDING` inset.
pub(crate) fn build_context_menu_separator(theme: &Theme) -> Div {
    div()
        .flex_none()
        .my(px(MENU_PADDING))
        .mx(px(-MENU_PADDING))
        .h(px(1.0))
        .bg(theme.border_hairline())
}

fn submenu_icon_color(theme: &Theme) -> gpui::Hsla {
    // Matches `wings_ui::menu::menu_row` and `519585b` `context-menu.tsx:131` /
    // `dropdown-menu.tsx:769` (`[&_svg:not([class*='text-'])]:text-(--ui-text-tertiary)`).
    theme.text_tertiary()
}

fn copy_id_icon_color(theme: &Theme) -> gpui::Hsla {
    // Matches `519585b` `session-actions-menu.tsx:520` (`CopyButton` `iconClassName="size-3.5 text-current"`),
    // which inherits the row's primary ink instead of the tertiary default.
    theme.text_primary()
}

/// Renders the deferred row context menu on `z_order::POPOVER`.
pub fn render_context_menu(
    menu: &SidebarContextMenu,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_context_menu_with_handler(menu, false, theme, &handler)
}

pub(crate) fn render_context_menu_with_state(
    state: &SidebarState,
    menu: &SidebarContextMenu,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Deferred {
    let remote = state.fleet.menu_chat.as_ref();
    use context_menu_collisions::ResolvedMenu as Mode;
    let mode = if remote.is_some() {
        Mode::Full
    } else {
        context_menu_collisions::resolve_open_menu(state, menu)
    };
    let seq = state.row_actions.menu_target.as_ref().map_or(0, |t| t.seq);
    let owned = match remote {
        Some((agent, _)) => Some(owned_handler(agent, handler)),
        None if seq != 0 => Some(crate::row_gestures::menu_handler(seq, handler)),
        None => None,
    };
    let handler = owned.as_ref().unwrap_or(handler);
    let facts = ChatFacts {
        unread: match remote {
            Some((agent, id)) => state.fleet.chat(agent, id).is_some_and(|r| r.unread),
            None => state.is_session_unread(&menu.session_id),
        },
        can_open_in_terminal: state.can_open_in_terminal && remote.is_none(),
        already_open: state.menu_chat_open,
        pin_pending: mode == Mode::FullPinPending,
        seq,
    };
    let submenu = match (
        matches!(mode, Mode::Full | Mode::FullPinPending),
        state.active_submenu,
    ) {
        (true, Some(ContextSubmenu::MoveToProject)) => Some(OpenSubmenu::MoveToProject(
            resolve_move_to_project_menu(state, &menu.session_id),
        )),
        (true, Some(ContextSubmenu::Appearance)) => Some(OpenSubmenu::Appearance(
            session_color_for_id(state, &menu.session_id),
        )),
        _ => None,
    };
    render_context_menu_popover(menu, facts, mode, submenu, theme, handler)
}

pub(crate) fn render_context_menu_with_handler(
    menu: &SidebarContextMenu,
    unread: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Deferred {
    let facts = ChatFacts {
        unread,
        ..ChatFacts::default()
    };
    render_context_menu_popover(
        menu,
        facts,
        context_menu_collisions::ResolvedMenu::Full,
        None,
        theme,
        handler,
    )
}

fn render_context_menu_popover(
    menu: &SidebarContextMenu,
    facts: ChatFacts,
    mode: context_menu_collisions::ResolvedMenu,
    submenu: Option<OpenSubmenu>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Deferred {
    let popover = ContextMenuPopover {
        menu: menu.clone(),
        facts,
        mode,
        submenu,
        theme: *theme,
        handler: Rc::clone(handler),
    };
    deferred_anchored_menu(
        Anchor::TopLeft,
        menu.anchor,
        Some(point(px(0.0), px(MENU_OFFSET_Y_PX))),
        popover,
        z_order::POPOVER,
    )
}

fn read_row_icon(unread: bool) -> Icon {
    // Matches `session-actions-menu.tsx:677` (`mail-read` -> `mail-open`, `mail` -> `mail`).
    if unread { Icon::MailOpen } else { Icon::Mail }
}

fn archive_row_label(archived: bool) -> &'static str {
    if archived {
        strings::SIDEBAR_ROW_UNARCHIVE
    } else {
        strings::SIDEBAR_ROW_ARCHIVE
    }
}

fn archive_row_action(session_id: &str, archived: bool) -> SidebarAction {
    if archived {
        SidebarAction::UnarchiveSession(session_id.to_owned())
    } else {
        SidebarAction::ArchiveSession(session_id.to_owned())
    }
}

#[cfg(test)]
pub(crate) fn build_context_menu_surface(
    menu: &SidebarContextMenu,
    unread: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    build_context_menu_surface_with_max_height(
        menu,
        unread,
        CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX,
        theme,
        handler,
    )
}

#[cfg(test)]
pub(crate) fn build_context_menu_surface_with_max_height(
    menu: &SidebarContextMenu,
    unread: bool,
    max_height_px: f32,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    build_context_menu_surface_inner(
        menu,
        SurfaceOpts {
            facts: ChatFacts {
                unread,
                ..ChatFacts::default()
            },
            attach_dismiss: true,
            max_height_px,
        },
        None,
        None,
        theme,
        handler,
    )
}

fn build_context_menu_surface_inner(
    menu: &SidebarContextMenu,
    opts: SurfaceOpts,
    active_submenu: Option<ContextSubmenu>,
    aim: Option<&gpui::Entity<context_submenu_aim::SubmenuAim>>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let SurfaceOpts {
        facts,
        attach_dismiss,
        max_height_px,
    } = opts;
    let seq = facts.seq;
    let dismiss_handler = Rc::clone(handler);
    let sid = &menu.session_id;
    let pin_label = if menu.pinned {
        strings::SIDEBAR_ROW_UNPIN
    } else {
        strings::SIDEBAR_ROW_PIN
    };
    let read_label = if facts.unread {
        strings::SIDEBAR_ROW_MARK_READ
    } else {
        strings::SIDEBAR_ROW_MARK_UNREAD
    };
    let archive_label = archive_row_label(menu.archived);
    let read_icon = read_row_icon(facts.unread);

    let mid = "sidebar-context-menu";
    let hover_bg = theme.floating_hover();
    let wrap_act = |label: &'static str, action: SidebarAction, el: gpui::AnyElement| {
        let h = Rc::clone(handler);
        wings_ui::menu_nav::item(
            mid,
            label,
            hover_bg,
            move |w, cx| h(action.clone(), w, cx),
            el,
        )
    };
    let item = |id: &'static str, label: &'static str, glyph: Icon, action: SidebarAction| {
        if facts.pin_pending && matches!(action, SidebarAction::TogglePin(_)) {
            let disabled = ("sidebar-ctx-pin-disabled", seq).into();
            return context_menu_extra::disabled_pin(mid, label, disabled, theme);
        }
        let r = context_submenu_aim::close_on_hover(
            menu_row((id, seq), label, Some(glyph), false, theme)
                .debug_selector(move || id.to_owned())
                .on_click(on_click_action(handler, action.clone())),
            active_submenu,
            aim,
            handler,
        );
        wrap_act(label, action, r.into_any_element())
    };

    let open_tab_el = context_submenu_aim::close_on_hover(
        context_menu_extra::render_open_tab_row(sid, facts.already_open, theme, handler),
        active_submenu,
        aim,
        handler,
    );
    let open_tab_row = if facts.already_open {
        wings_ui::menu_nav::disabled_item(mid, strings::SIDEBAR_ROW_OPEN_IN_NEW_TAB, open_tab_el)
    } else {
        wrap_act(
            strings::SIDEBAR_ROW_OPEN_IN_NEW_TAB,
            SidebarAction::OpenSessionInNewTab(sid.clone()),
            open_tab_el.into_any_element(),
        )
    };

    let items = div()
        .w_full()
        .min_w_0()
        .px(px(MENU_PADDING))
        .flex()
        .flex_col()
        // Group 1 (OPEN): Open in new tab, New window (`session-actions-menu.tsx:504-540`).
        .child(open_tab_row)
        .child(item(
            "sidebar-ctx-new-window",
            strings::SIDEBAR_ROW_NEW_WINDOW,
            Icon::ExternalLink,
            SidebarAction::OpenSessionInNewWindow(sid.clone()),
        ))
        .when(facts.can_open_in_terminal, |el| {
            el.child(item(
                "sidebar-ctx-open-terminal",
                strings::SIDEBAR_ROW_OPEN_IN_TERMINAL,
                Icon::Terminal,
                SidebarAction::OpenSessionInTerminal(sid.clone()),
            ))
        })
        .child(build_context_menu_separator(theme))
        // Group 2 (IDENTITY): Rename, Pin/Unpin, Mark as read/unread, Appearance, Copy ID.
        .child(item(
            "sidebar-ctx-rename",
            strings::SIDEBAR_ROW_RENAME,
            Icon::Pencil,
            SidebarAction::RenameSession(sid.clone()),
        ))
        .child(item(
            "sidebar-ctx-pin",
            pin_label,
            Icon::Pin,
            SidebarAction::TogglePin(sid.clone()),
        ))
        .child(item(
            "sidebar-ctx-read",
            read_label,
            read_icon,
            SidebarAction::ToggleUnread(sid.clone()),
        ))
        // Desktop `session-actions-menu.tsx:247-262,847-855` opens `SessionColorSwatches`
        // (`hermes.desktop.sessionColors`).
        .child({
            let appearance_open = active_submenu == Some(ContextSubmenu::Appearance);
            let h_open = Rc::clone(handler);
            let row = render_submenu_trigger(
                "sidebar-ctx-appearance",
                strings::SIDEBAR_PROJECTS_MENU_APPEARANCE,
                Icon::ColorsSwatch,
                appearance_open,
                theme,
            )
            .on_click(on_click_action(
                handler,
                open_submenu(ContextSubmenu::Appearance),
            ));
            let tracked = context_submenu_aim::track_trigger(
                ContextSubmenu::Appearance,
                appearance_open,
                aim,
                row,
                handler,
            );
            wrap_act(
                strings::SIDEBAR_PROJECTS_MENU_APPEARANCE,
                open_submenu(ContextSubmenu::Appearance),
                tracked.into_any_element(),
            )
            .submenu(move |w, cx| {
                h_open(
                    SidebarAction::SetContextSubmenu(Some(ContextSubmenu::Appearance)),
                    w,
                    cx,
                )
            })
        })
        .child(wrap_act(
            strings::SIDEBAR_ROW_COPY_ID,
            SidebarAction::CopySessionId(sid.clone()),
            context_submenu_aim::close_on_hover(
                render_copy_id_row(sid, theme, handler),
                active_submenu,
                aim,
                handler,
            )
            .into_any_element(),
        ))
        .child(build_context_menu_separator(theme))
        // Group 3 (WORK): Branch, Export, Move to project.
        .child(item(
            "sidebar-ctx-branch",
            strings::SIDEBAR_ROW_BRANCH_FROM,
            Icon::GitBranch,
            SidebarAction::BranchSession(sid.clone()),
        ))
        .child(item(
            "sidebar-ctx-export",
            strings::SIDEBAR_ROW_EXPORT,
            Icon::Updates,
            SidebarAction::ExportSession(sid.clone()),
        ))
        .child({
            let move_open = active_submenu == Some(ContextSubmenu::MoveToProject);
            let h_open = Rc::clone(handler);
            let row = render_submenu_trigger(
                "sidebar-ctx-move-project",
                strings::SIDEBAR_PROJECTS_MOVE_TO_PROJECT,
                Icon::Folder,
                move_open,
                theme,
            )
            .on_click(on_click_action(
                handler,
                open_submenu(ContextSubmenu::MoveToProject),
            ));
            let tracked = context_submenu_aim::track_trigger(
                ContextSubmenu::MoveToProject,
                move_open,
                aim,
                row,
                handler,
            );
            wrap_act(
                strings::SIDEBAR_PROJECTS_MOVE_TO_PROJECT,
                open_submenu(ContextSubmenu::MoveToProject),
                tracked.into_any_element(),
            )
            .submenu(move |w, cx| {
                h_open(
                    SidebarAction::SetContextSubmenu(Some(ContextSubmenu::MoveToProject)),
                    w,
                    cx,
                )
            })
        })
        .child(build_context_menu_separator(theme))
        // Group 4 (DANGER): Archive/Unarchive, Delete (`session-actions-menu.tsx:794-809`).
        // `pixelarticons` has no `archive-off`; Desktop `pixel-icons.ts:26` maps `ArchiveOff` -> `archive`.
        .child(item(
            "sidebar-ctx-archive",
            archive_label,
            Icon::Archive,
            archive_row_action(sid, menu.archived),
        ))
        .child({
            let h_del = Rc::clone(handler);
            let del_sid = sid.clone();
            wings_ui::menu_nav::item(
                mid,
                strings::COMMON_DELETE,
                theme.danger_hover(),
                move |w, cx| h_del(SidebarAction::DeleteSession(del_sid.clone()), w, cx),
                context_submenu_aim::close_on_hover(
                    render_delete_row(sid, theme, handler),
                    active_submenu,
                    aim,
                    handler,
                ),
            )
        });
    wrap_menu_surface(
        mid,
        items,
        attach_dismiss,
        max_height_px,
        theme,
        dismiss_handler,
    )
}

fn build_unpin_only_surface(
    session_id: &str,
    owner: &context_menu_extra::SessionMenuOwner,
    (generation, seq, pending, max_height_px): (u64, u64, bool, f32),
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let mid = "sidebar-context-menu";
    let row = context_menu_extra::render_unpin_only_row(
        mid,
        session_id,
        owner,
        (generation, seq, pending),
        theme,
        handler,
    );
    let items = div()
        .w_full()
        .min_w_0()
        .px(px(MENU_PADDING))
        .flex()
        .flex_col()
        .child(row);
    wrap_menu_surface(mid, items, true, max_height_px, theme, Rc::clone(handler))
}

fn wrap_menu_surface(
    mid: &'static str,
    items: Div,
    attach_dismiss: bool,
    max_height_px: f32,
    theme: &Theme,
    dismiss_handler: SidebarActionHandler,
) -> Div {
    let border_y = if theme.is_dark() {
        CONTEXT_MENU_DARK_BORDER_Y_PX
    } else {
        0.0
    };
    let outer_max_h = if max_height_px.is_finite() {
        max_height_px.max(MENU_ROW_MIN_HEIGHT)
    } else {
        CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX
    };
    let scroll_max_h = (outer_max_h - border_y).max(MENU_ROW_MIN_HEIGHT);
    // Keep `overflow_y_scroll()` on a block container wrapping an inner flex column so GPUI 0.3.0
    // never collapses vertical scroll overflow, while negative margins match `menu_surface`'s
    // padding so edge-to-edge separators stay unclipped.
    let scroll = div()
        .mx(px(-MENU_PADDING))
        .my(px(-MENU_PADDING))
        .min_w_0()
        .min_h_0()
        .child(wings_ui::menu_nav::scroll_box(
            mid,
            "sidebar-context-menu-scroll",
            scroll_max_h,
            div().py(px(MENU_PADDING)).child(items),
        ));

    let surface = menu_surface(theme)
        .min_w(px(CONTEXT_MENU_MIN_WIDTH))
        .max_h(px(outer_max_h))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "sidebar-context-menu".to_owned())
        .when(attach_dismiss, |el| {
            el.on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_mouse_down(MouseButton::Right, stop_mouse_down)
                .on_mouse_down_out(move |_, window, cx| {
                    dismiss_handler(SidebarAction::DismissContextMenu, window, cx);
                })
        })
        .child(scroll);
    surface.child(wings_ui::menu_nav::marker(mid))
}

fn render_copy_id_row(
    session_id: &str,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    menu_row_base(theme)
        .id("sidebar-ctx-copy-id")
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(|| "sidebar-ctx-copy-id".to_owned())
        .on_click(on_click_action(
            handler,
            SidebarAction::CopySessionId(session_id.to_owned()),
        ))
        .child(icon(
            Icon::Copy,
            spacing::PORTAL_ICON_SIZE,
            copy_id_icon_color(theme),
        ))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .child(strings::SIDEBAR_ROW_COPY_ID),
        )
}

fn render_delete_row(
    session_id: &str,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let danger_fg = theme.text_danger();
    let danger_hover = theme.danger_hover();
    menu_row_base(theme)
        .id("sidebar-ctx-delete")
        .cursor_pointer()
        .text_color(danger_fg)
        .hover(move |s| s.bg(danger_hover))
        .debug_selector(|| "sidebar-ctx-delete".to_owned())
        .on_click(on_click_action(
            handler,
            SidebarAction::DeleteSession(session_id.to_owned()),
        ))
        .child(icon(Icon::Trash, spacing::PORTAL_ICON_SIZE, danger_fg))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .child(strings::COMMON_DELETE),
        )
}

fn render_submenu_trigger(
    id: &'static str,
    label: &'static str,
    leading: Icon,
    active: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let icon_color = submenu_icon_color(theme);
    menu_row_base(theme)
        .id(id)
        .cursor_pointer()
        .when(active, |s| s.bg(hover_bg))
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(move || id.to_owned())
        .child(icon(leading, spacing::PORTAL_ICON_SIZE, icon_color))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .child(SharedString::new_static(label)),
        )
        .child(
            div()
                .flex_none()
                .ml_auto()
                .flex()
                .items_center()
                .child(icon(
                    Icon::ChevronRight,
                    SUBMENU_CHEVRON_PX,
                    theme.text_tertiary(),
                )),
        )
}

#[cfg(test)]
#[path = "context_menu_tests.rs"]
mod tests;
