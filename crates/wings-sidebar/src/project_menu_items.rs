//! Rows of the project menu, its appearance picker, and the shared-project delete choice.

use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Div, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row, menu_row_base, menu_surface};
use wings_ui::menu_nav;

use super::{MenuBuildCtx, ProjectMenuMode, reset_and_restore_focus, set_mode};
use crate::context_menu::build_context_menu_separator;
use crate::model::{ProjectAction, SidebarAction, item_id};
use crate::rows::{project_row_icon, project_row_icon_color};
use crate::state::session_colors::{
    SWATCH_CLEAR_ICON_PX, SWATCH_CLEAR_MT_PX, SWATCH_COLUMNS, SWATCH_GAP_PX,
    SWATCH_MENU_PADDING_PX, SWATCH_SIZE_PX, SessionColor,
};
use crate::tip::{text_with, tip};

/// Icons offered for a project, in main's order (`project-appearance.tsx`).
const PROJECT_ICONS: [&str; 28] = [
    "folder-library",
    "repo",
    "rocket",
    "beaker",
    "flame",
    "star-full",
    "heart",
    "zap",
    "target",
    "lightbulb",
    "tools",
    "device-desktop",
    "device-mobile",
    "terminal",
    "dashboard",
    "globe",
    "broadcast",
    "cloud",
    "database",
    "package",
    "book",
    "organization",
    "bug",
    "shield",
    "key",
    "gift",
    "telescope",
    "home",
];
const ICON_CELL_GLYPH_PX: f32 = 13.0;

pub(super) const PROJECT_MENU_ID: &str = "sidebar-project-menu";
pub(super) const PROJECT_APPEARANCE_MENU_ID: &str = "sidebar-project-appearance";
pub(super) const PROJECT_DELETE_MENU_ID: &str = "sidebar-project-delete";

fn emit(
    ctx: &MenuBuildCtx<'_>,
    action: ProjectAction,
) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static {
    let (ui, handler) = (ctx.ui.clone(), Rc::clone(ctx.handler));
    move |_, window, cx| {
        cx.stop_propagation();
        if let Some(state) = &ui {
            reset_and_restore_focus(state, window, cx);
        }
        handler(SidebarAction::Project(action.clone()), window, cx);
    }
}

fn emit_nav(
    ctx: &MenuBuildCtx<'_>,
    action: ProjectAction,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) + 'static {
    let (ui, handler) = (ctx.ui.clone(), Rc::downgrade(ctx.handler));
    move |window, cx| {
        if let Some(handler) = handler.upgrade() {
            if let Some(state) = &ui {
                reset_and_restore_focus(state, window, cx);
            }
            handler(SidebarAction::Project(action.clone()), window, cx);
        }
    }
}

fn row(
    ctx: &MenuBuildCtx<'_>,
    id: &'static str,
    label: &'static str,
    glyph: Option<Icon>,
    action: ProjectAction,
) -> impl gpui::IntoElement + use<> {
    let nav = emit_nav(ctx, action.clone());
    let el = menu_row(id, label, glyph, false, ctx.theme)
        .debug_selector(move || id.to_owned())
        .on_click(emit(ctx, action));
    menu_nav::item(PROJECT_MENU_ID, label, ctx.theme.floating_hover(), nav, el)
}

fn move_row(
    ctx: &MenuBuildCtx<'_>,
    id: &'static str,
    label: &'static str,
    enabled: bool,
    up: bool,
) -> Div {
    let target = ctx.project.target();
    let body = menu_row_base(ctx.theme).id(id).child(label);
    div().child(if enabled {
        let hover = ctx.theme.floating_hover();
        let action = ProjectAction::Nudge { target, up };
        let nav = emit_nav(ctx, action.clone());
        let el = body
            .debug_selector(move || id.to_owned())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(emit(ctx, action));
        menu_nav::item(PROJECT_MENU_ID, label, hover, nav, el)
    } else {
        menu_nav::disabled_item(
            PROJECT_MENU_ID,
            label,
            body.opacity(ctx.theme.opacity_disabled()).cursor_default(),
        )
    })
}

pub(super) fn build_actions_surface(ctx: &MenuBuildCtx<'_>) -> Div {
    let project = ctx.project;
    let target = || project.target();
    let to_mode = |mode: ProjectMenuMode| {
        let (ui, focus) = (ctx.ui.clone(), ctx.focus.clone());
        move |_: &gpui::ClickEvent, window: &mut gpui::Window, cx: &mut gpui::App| {
            cx.stop_propagation();
            set_mode(&ui, mode.clone(), &focus, window, cx);
        }
    };
    let to_mode_nav = |mode: ProjectMenuMode| {
        let (ui, focus) = (ctx.ui.clone(), ctx.focus.clone());
        move |window: &mut gpui::Window, cx: &mut gpui::App| {
            set_mode(&ui, mode.clone(), &focus, window, cx);
        }
    };
    let (hover, danger, danger_hover) = (
        ctx.theme.floating_hover(),
        ctx.theme.text_danger(),
        ctx.theme.danger_hover(),
    );
    let folder_label = if project.path.is_some() {
        strings::REDESIGN_PORTAL_PROJECTS_ADD_FOLDER
    } else {
        strings::REDESIGN_PORTAL_PROJECTS_ATTACH_FOLDER
    };
    let (active_id, active_label, active_icon) = if ctx.place.active {
        (
            "sidebar-project-ctx-clear-active",
            strings::SIDEBAR_PROJECTS_MENU_CLEAR_ACTIVE,
            Icon::Cancel,
        )
    } else {
        (
            "sidebar-project-ctx-set-active",
            strings::SIDEBAR_PROJECTS_MENU_SET_ACTIVE,
            Icon::Target,
        )
    };
    let next_appearance = if ctx.appearance_open {
        ProjectMenuMode::Actions
    } else {
        ProjectMenuMode::Appearance
    };
    let (up, down) = ctx.place.moves;
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .child(row(
            ctx,
            "sidebar-project-ctx-new-chat",
            strings::REDESIGN_PORTAL_PROJECTS_NEW_CHAT,
            Some(Icon::Plus),
            ProjectAction::NewChat(target()),
        ))
        .child(build_context_menu_separator(ctx.theme))
        .when(project.path.is_some(), |el| {
            el.child(row(
                ctx,
                "sidebar-project-ctx-reveal",
                strings::SIDEBAR_PROJECTS_REVEAL,
                Some(Icon::Folder),
                ProjectAction::Reveal(target()),
            ))
            .child(row(
                ctx,
                "sidebar-project-ctx-copy-path",
                strings::SIDEBAR_PROJECTS_COPY_PATH,
                Some(Icon::Copy),
                ProjectAction::CopyPath(target()),
            ))
        })
        .child(row(
            ctx,
            "sidebar-project-ctx-add-folder",
            folder_label,
            Some(Icon::FolderPlus),
            ProjectAction::AddFolder(target()),
        ))
        .child({
            let el = menu_row(
                "sidebar-project-ctx-appearance",
                strings::SIDEBAR_PROJECTS_MENU_APPEARANCE,
                Some(Icon::ColorsSwatch),
                false,
                ctx.theme,
            )
            .debug_selector(|| "sidebar-project-ctx-appearance".to_owned())
            .on_click(to_mode(next_appearance.clone()))
            .child(div().flex_1())
            .child(icon(
                Icon::ChevronRight,
                spacing::PORTAL_ICON_SIZE,
                ctx.theme.text_tertiary(),
            ));
            menu_nav::item(
                PROJECT_MENU_ID,
                strings::SIDEBAR_PROJECTS_MENU_APPEARANCE,
                hover,
                to_mode_nav(next_appearance),
                el,
            )
            .submenu(to_mode_nav(ProjectMenuMode::Appearance))
        })
        .child(build_context_menu_separator(ctx.theme))
        .child({
            let rename = ProjectMenuMode::Rename {
                draft: super::RenameDraft::new(project.name.clone()),
            };
            let el = menu_row(
                "sidebar-project-ctx-rename",
                strings::SIDEBAR_PROJECTS_MENU_RENAME,
                Some(Icon::Pencil),
                false,
                ctx.theme,
            )
            .debug_selector(|| "sidebar-project-ctx-rename".to_owned())
            .on_click(to_mode(rename.clone()));
            menu_nav::item(
                PROJECT_MENU_ID,
                strings::SIDEBAR_PROJECTS_MENU_RENAME,
                hover,
                to_mode_nav(rename),
                el,
            )
        })
        .when(ctx.place.shareable, |el| {
            el.child(row(
                ctx,
                "sidebar-project-ctx-share",
                strings::SIDEBAR_PROJECTS_SHARE_AGENTS,
                Some(Icon::Users),
                ProjectAction::Share(target()),
            ))
        })
        .child(row(
            ctx,
            active_id,
            active_label,
            Some(active_icon),
            ProjectAction::SetActive {
                target: target(),
                active: !ctx.place.active,
            },
        ))
        .when(up || down, |el| {
            el.child(build_context_menu_separator(ctx.theme))
                .child(move_row(
                    ctx,
                    "sidebar-project-ctx-move-up",
                    strings::SIDEBAR_GATEWAY_GROUPS_MOVE_UP,
                    up,
                    true,
                ))
                .child(move_row(
                    ctx,
                    "sidebar-project-ctx-move-down",
                    strings::SIDEBAR_GATEWAY_GROUPS_MOVE_DOWN,
                    down,
                    false,
                ))
        })
        .child(build_context_menu_separator(ctx.theme))
        .child({
            let el = menu_row_base(ctx.theme)
                .id("sidebar-project-ctx-delete")
                .cursor_pointer()
                .text_color(danger)
                .hover(move |s| s.bg(danger_hover))
                .debug_selector(|| "sidebar-project-ctx-delete".to_owned())
                .on_click(to_mode(ProjectMenuMode::ConfirmDelete))
                .child(icon(Icon::Trash, spacing::PORTAL_ICON_SIZE, danger))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.0)
                        .child(strings::REDESIGN_PORTAL_PROJECTS_DELETE_PROJECT),
                );
            menu_nav::item(
                PROJECT_MENU_ID,
                strings::REDESIGN_PORTAL_PROJECTS_DELETE_PROJECT,
                danger_hover,
                to_mode_nav(ProjectMenuMode::ConfirmDelete),
                el,
            )
        })
}

/// Color swatches and icon grid, drawn beside the menu while Appearance is open.
pub(super) fn build_appearance_panel(ctx: &MenuBuildCtx<'_>) -> Div {
    let project = ctx.project;
    let set_color = |color: Option<String>| ProjectAction::SetAppearance {
        target: project.target(),
        color: Some(color),
        icon: None,
    };
    let set_icon = |name: Option<String>| ProjectAction::SetAppearance {
        target: project.target(),
        color: None,
        icon: Some(name),
    };
    // The panel stays open so a color and an icon can be picked together.
    let keep = |action: ProjectAction| {
        let handler = Rc::clone(ctx.handler);
        move |_: &gpui::ClickEvent, window: &mut gpui::Window, cx: &mut gpui::App| {
            cx.stop_propagation();
            handler(SidebarAction::Project(action.clone()), window, cx);
        }
    };
    let keep_nav =
        |action: ProjectAction| menu_nav::weak_action(ctx.handler, SidebarAction::Project(action));
    let grid = || div().flex().flex_col().gap(px(SWATCH_GAP_PX));
    let line = || div().flex().flex_row().gap(px(SWATCH_GAP_PX));
    let hover = ctx.theme.control_hover();

    let current = project.color.as_deref().and_then(SessionColor::from_id);
    let mut swatches = grid();
    for chunk in SessionColor::ALL.chunks(SWATCH_COLUMNS) {
        let mut cells = line();
        for &swatch in chunk {
            let id = format!("sidebar-project-color-{}", swatch.key());
            let gap = ctx.theme.elevated();
            let act = set_color(Some(swatch.as_str().to_owned()));
            let el = div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .size(px(SWATCH_SIZE_PX))
                .rounded_full()
                .bg(swatch.resolve(ctx.theme))
                .cursor_pointer()
                .when(current == Some(swatch), |el| {
                    el.border_2().border_color(ctx.theme.text_primary())
                })
                .when(current != Some(swatch), |el| {
                    el.hover(move |s| s.border_2().border_color(gap))
                })
                .on_click(keep(act.clone()));
            cells = cells.child(
                menu_nav::item(
                    PROJECT_APPEARANCE_MENU_ID,
                    swatch.key(),
                    hover,
                    keep_nav(act),
                    el,
                )
                .compact(),
            );
        }
        swatches = swatches.child(cells);
    }

    let clear = menu_nav::item(
        PROJECT_APPEARANCE_MENU_ID,
        strings::SIDEBAR_PROJECTS_NO_COLOR,
        hover,
        keep_nav(set_color(None)),
        div()
            .id("sidebar-project-color-clear")
            .debug_selector(|| "sidebar-project-color-clear".to_owned())
            .mt(px(SWATCH_CLEAR_MT_PX))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(SWATCH_GAP_PX))
            .py(px(spacing::PORTAL_SPACE_TIGHT))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .text_color(ctx.theme.text_tertiary())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(keep(set_color(None)))
            .child(icon(
                Icon::Cancel,
                SWATCH_CLEAR_ICON_PX,
                ctx.theme.text_tertiary(),
            ))
            .child(strings::SIDEBAR_PROJECTS_NO_COLOR),
    );

    let stored = project.icon.as_deref().map(str::trim);
    let known = stored.filter(|name| PROJECT_ICONS.contains(name));
    let tint = project_row_icon_color(project.color.as_deref(), ctx.theme);
    let names: Vec<Option<&'static str>> = std::iter::once(None)
        .chain(PROJECT_ICONS.into_iter().map(Some))
        .collect();
    let mut icons = grid().mt(px(SWATCH_CLEAR_MT_PX));
    for chunk in names.chunks(SWATCH_COLUMNS) {
        let mut cells = line();
        for &name in chunk {
            let selected = name == known;
            let label = name.unwrap_or(strings::SIDEBAR_PROJECTS_DEFAULT_ICON);
            let id = name.unwrap_or("default");
            let next = name.filter(|_| !selected).map(str::to_owned);
            let act = set_icon(next);
            let el = div()
                .id(item_id("sidebar-project-icon", id, 0))
                .debug_selector(move || format!("sidebar-project-icon-{id}"))
                .size(px(SWATCH_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .when(selected, |el| el.bg(ctx.theme.control_pressed()))
                .hover(move |s| s.bg(hover))
                .timed_tooltip(TipKind::Instant, tip(label, ctx.theme))
                .on_click(keep(act.clone()))
                .child(icon(
                    project_row_icon(name),
                    ICON_CELL_GLYPH_PX,
                    if selected {
                        tint
                    } else {
                        ctx.theme.text_tertiary()
                    },
                ));
            cells = cells.child(
                menu_nav::item(PROJECT_APPEARANCE_MENU_ID, label, hover, keep_nav(act), el)
                    .compact(),
            );
        }
        icons = icons.child(cells);
    }

    menu_surface(ctx.theme)
        .min_w(px(0.0))
        .p(px(SWATCH_MENU_PADDING_PX))
        .debug_selector(|| "sidebar-project-appearance".to_owned())
        .child(swatches)
        .child(clear)
        .child(icons)
}

/// Delete confirmation. A shared project offers leaving it for this agent only.
pub(super) fn build_confirm_delete_surface(ctx: &MenuBuildCtx<'_>) -> Div {
    let project = ctx.project;
    let shared = project.is_shared() && project.owner.is_some();
    let (title, body, confirm) = if shared {
        (
            text_with("sidebar.projects.deleteSharedTitle", &[]),
            strings::SIDEBAR_PROJECTS_DELETE_SHARED_BODY,
            strings::SIDEBAR_PROJECTS_DELETE_FOR_ALL_AGENTS,
        )
    } else {
        (
            SharedString::default(),
            strings::SIDEBAR_PROJECTS_DELETE_CONFIRM,
            strings::COMMON_DELETE,
        )
    };
    let title = if title.is_empty() {
        SharedString::from(project.name.clone())
    } else {
        title
    };
    let (cancel_ui, cancel_focus) = (ctx.ui.clone(), ctx.focus.clone());
    let cancel = menu_nav::item(
        PROJECT_DELETE_MENU_ID,
        strings::COMMON_CANCEL,
        ctx.theme.floating_hover(),
        move |window, cx| {
            set_mode(
                &cancel_ui,
                ProjectMenuMode::Actions,
                &cancel_focus,
                window,
                cx,
            )
        },
        super::build_cancel_button("sidebar-project-delete-cancel", ctx)
            .debug_selector(|| "sidebar-project-delete-cancel".to_owned()),
    )
    .compact();
    let confirm_label = confirm;
    let confirm = menu_nav::item(
        PROJECT_DELETE_MENU_ID,
        confirm_label,
        ctx.theme.danger_hover(),
        emit_nav(ctx, ProjectAction::Delete(project.target())),
        button(
            "sidebar-project-delete-confirm",
            confirm_label,
            ButtonVariant::DangerSolid,
            ButtonSize::Sm,
            ctx.theme,
        )
        .debug_selector(|| "sidebar-project-delete-confirm".to_owned())
        .on_click(emit(ctx, ProjectAction::Delete(project.target()))),
    )
    .compact();
    let leave = shared.then(|| {
        let label = text_with(
            "sidebar.projects.removeFromAgent",
            &[("agent", &ctx.place.agent)],
        );
        let el = button(
            "sidebar-project-delete-unshare",
            label.clone(),
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            ctx.theme,
        )
        .debug_selector(|| "sidebar-project-delete-unshare".to_owned())
        .on_click(emit(ctx, ProjectAction::Unshare(project.target())));
        menu_nav::item(
            PROJECT_DELETE_MENU_ID,
            label,
            ctx.theme.floating_hover(),
            emit_nav(ctx, ProjectAction::Unshare(project.target())),
            el,
        )
        .compact()
    });
    super::menu_panel_column()
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(ctx.theme.text_primary())
                .child(title),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .text_color(ctx.theme.text_secondary())
                .child(body),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(px(spacing::PORTAL_SPACE_TIGHT))
                .child(cancel)
                .children(leave)
                .child(confirm),
        )
}

pub(super) fn is_valid_bounds(r: &gpui::Bounds<gpui::Pixels>) -> bool {
    let [x, y, w, h] =
        [r.origin.x, r.origin.y, r.size.width, r.size.height].map(wings_ui::scale::design);
    [x, y, w, h, x + w, y + h].into_iter().all(f32::is_finite) && w >= 0.0 && h >= 0.0
}

pub(super) fn is_plain_key(event: &gpui::KeyDownEvent, key: &str) -> bool {
    let m = event.keystroke.modifiers;
    event.keystroke.key == key && !m.control && !m.alt && !m.shift && !m.platform && !m.function
}
