//! Deferred sidebar project context menu with inline rename and two-step delete confirmation.
//!
//! Anchors via [`wings_ui::menu::deferred_attached_menu`] once header bounds are measured
//! on [`z_order::POPOVER`] with zero `.absolute()` calls and localized [`strings`] copy.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Anchor, AnyElement, App, Bounds, ClipboardItem, Deferred, Div, Empty, Entity, FocusHandle,
    Global, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement,
    Styled, WeakEntity, Window, WindowId, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::sidebar_model::NO_PROJECT_ID;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::menu::{MENU_MIN_WIDTH, MENU_ROW_PX, deferred_attached_menu, menu_surface};
use wings_ui::z_order;

use crate::model::{
    ProjectAction, ProjectRowModel, ProjectTarget, SidebarAction, SidebarActionHandler,
    SidebarState, SidebarStyle, item_id, on_click_action,
};
use crate::project_model::{ProjectPlace, menu_key_id};
use crate::project_rollup::Rollup;
use crate::row_tags::shared_badge;
use crate::rows::{
    CHEVRON_ICON_PX, FOLDER_ICON_PX, project_row_icon, project_row_icon_color,
    project_row_name_color, tabular_nums,
};
use crate::tip::{text_with, tip};

const PROJECT_MENU_STATE_KEY: &str = "portal-sidebar-project-menu-state";
const PROJECT_ROW_GROUP: &str = "sidebar-project-row";
const PROJECT_MENU_OFFSET_Y_PX: f32 = 4.0;
const PROJECT_MORE_BUTTON_PX: f32 = 22.0;
/// What the name keeps beside a folded project's activity (`min-width: 3rem`).
const NAME_FLOOR_PX: f32 = 48.0;
const PROJECT_MORE_ICON_PX: f32 = 14.0;
#[path = "project_menu_items.rs"]
mod items;
#[path = "rename_draft.rs"]
pub(crate) mod rename_draft;
use items::{is_plain_key, is_valid_bounds};
pub(crate) use rename_draft::{RenameDraft, render_rename_field};

const MAX_PROJECT_ID_BYTES: usize = 128;
const RENAME_INPUT_MIN_H_PX: f32 = 28.0;
const CONFIRM_MAX_WIDTH_PX: f32 = 248.0;

/// Longest project name that fits the sidebar (`portal-projects.ts` `PORTAL_PROJECT_NAME_MAX`).
pub const MAX_PROJECT_NAME_CHARS: usize = 25;

/// Active sub-view rendered inside the open project context menu popover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProjectMenuMode {
    #[default]
    Actions,
    /// The actions with the color and icon picker beside them.
    Appearance,
    Rename {
        draft: RenameDraft,
    },
    ConfirmDelete,
}

/// Result of handling a single keystroke while inline project rename is active.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RenameKeyOutcome {
    Changed,
    Ignored,
    Dismiss,
    Submit(SidebarAction),
}

struct ProjectMenuUiState {
    open_for: Option<String>,
    mode: ProjectMenuMode,
    trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

struct MenuBuildCtx<'a> {
    project: &'a ProjectRowModel,
    place: &'a ProjectPlace,
    appearance_open: bool,
    ui: Option<Entity<ProjectMenuUiState>>,
    focus: Option<FocusHandle>,
    theme: &'a Theme,
    handler: &'a SidebarActionHandler,
}

/// Renders a project folder row header with right-click / hover `...` triggers and deferred menu.
pub(crate) fn render_project_header(
    project: &ProjectRowModel,
    index: usize,
    style: SidebarStyle,
    menu_open: bool,
    place: ProjectPlace,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    let chevron = if project.expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let folder_icon = project_row_icon(project.icon.as_deref());
    let folder_color = project_row_icon_color(project.color.as_deref(), theme);
    let (hover_bg, press_bg) = (theme.sidebar_hover(), theme.sidebar_press());
    let id_for_sel = project.id.clone();
    let id_for_count = project.id.clone();

    let rollup = Rollup::of(project);
    let header = div()
        .id(item_id("sidebar-project", &project.id, index))
        .when_some(rollup, |el, live| {
            el.aria_label(format!("{}, {}", project.name, live.spoken()))
        })
        .flex_none()
        .flex()
        .items_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .w_full()
        .min_w_0()
        .min_h(px(crate::density::row_height(
            false,
            style.metrics().chat_row_h,
            theme,
        )))
        .pl(px(spacing::PORTAL_SIDEBAR_CHAT_START))
        .pr(px(spacing::PORTAL_SIDEBAR_CHAT_END))
        .rounded(px(radius::PORTAL_SIDEBAR_ROW_RADIUS))
        .when(menu_open, |el| el.bg(hover_bg))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .debug_selector(move || format!("sidebar-project-row-{id_for_sel}"))
        .on_click(on_click_action(
            handler,
            SidebarAction::ToggleProject(project.id.clone()),
        ))
        .child(icon(folder_icon, FOLDER_ICON_PX, folder_color))
        .child(
            div()
                .id("name")
                .when(!crate::tip::is_quiet(), |el| {
                    el.timed_tooltip(TipKind::Instant, tip(name_tooltip(project), theme))
                })
                .min_w(px(if rollup.is_some() { NAME_FLOOR_PX } else { 0.0 }))
                .flex_1()
                .truncate()
                .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(project_row_name_color(theme))
                .child(SharedString::from(project.name.clone())),
        )
        .children(rollup.map(|live| hidden_on_hover(live.render(theme), menu_open)))
        .children(
            shared_badge(&place.shared_with, &project.id, theme)
                .map(|badge| hidden_on_hover(badge, menu_open)),
        )
        .child(
            hidden_on_hover(div(), menu_open)
                .flex_none()
                .font_features(tabular_nums())
                .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.sidebar_meta())
                .debug_selector(move || format!("sidebar-project-count-{id_for_count}"))
                .children(
                    project
                        .shown_count()
                        .map(|n| SharedString::from(n.to_string())),
                ),
        )
        .child(hidden_on_hover(div(), menu_open).flex_none().child(icon(
            chevron,
            CHEVRON_ICON_PX,
            theme.sidebar_meta(),
        )));
    let header = attach_project_row_actions(header, project, index, menu_open, theme, handler);
    wrap_project_header_with_menu(project, header, menu_open, place, theme, handler)
}

/// The count and caret make room for the row's buttons.
fn hidden_on_hover<E: InteractiveElement + Styled>(el: E, menu_open: bool) -> E {
    if menu_open {
        el.opacity(0.0)
    } else {
        el.group_hover(PROJECT_ROW_GROUP, |s| s.opacity(0.0))
    }
}

fn name_tooltip(project: &ProjectRowModel) -> SharedString {
    match project.path.as_deref() {
        Some(path) => format!("{} \u{2014} {path}", project.name).into(),
        None => project.name.clone().into(),
    }
}

/// Returns `true` when `raw` identifies an explicit stored project (not a path or Home bucket).
pub(crate) fn is_editable_project_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_PROJECT_ID_BYTES
        && raw != "."
        && !raw.contains("..")
        && raw != NO_PROJECT_ID
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Validates and trims a project display name (`1..=80` non-control scalar values).
pub(crate) fn validate_project_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    ((1..=MAX_PROJECT_NAME_CHARS).contains(&len) && !trimmed.chars().any(char::is_control))
        .then(|| trimmed.to_owned())
}

/// Opens the project context menu for `project_id`, dismissing sibling sidebar menus.
pub(crate) fn open(state: &mut SidebarState, project_id: &str) -> bool {
    if !is_editable_project_id(menu_key_id(project_id)) {
        return false;
    }
    let closed_filter = state.close_filter_menu();
    let closed_ctx = state.context_menu.take().is_some();
    let closed_sub = state.active_submenu.take().is_some();
    let closed_gw = state.gateway_menu.take().is_some();
    let next = Some(project_id.to_owned());
    if state.project_menu == next {
        closed_filter | closed_ctx | closed_sub | closed_gw
    } else {
        state.project_menu = next;
        true
    }
}

/// Attaches right-click and the `+` and `...` buttons shown on hover or keyboard focus.
pub(crate) fn attach_project_row_actions(
    header: Stateful<Div>,
    project: &ProjectRowModel,
    index: usize,
    menu_open: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    if !is_editable_project_id(&project.id) {
        return header;
    }
    let header = crate::project_drag::attach(header, project, theme, handler);
    let row_group = SharedString::new_static(PROJECT_ROW_GROUP);
    let key = project.menu_key();
    let right_handler = Rc::clone(handler);
    let right_key = key.clone();
    let hover_bg = theme.sidebar_press();
    let icon_color = theme.text_secondary();
    let ring = theme.focus_ring();
    // Opacity rather than `invisible()`: an invisible button loses its tab stop.
    let small_button = |id: &'static str, glyph: Icon| {
        let group = row_group.clone();
        div()
            .id(item_id(id, &project.id, index))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(PROJECT_MORE_BUTTON_PX))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.transparent())
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .when(!menu_open, |el| {
                el.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
            })
            .role(Role::Button)
            .tab_index(0)
            .focus(move |s| s.opacity(1.0).bg(hover_bg).border_color(ring))
            .debug_selector(move || id.to_owned())
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .child(icon(glyph, PROJECT_MORE_ICON_PX, icon_color))
    };
    let new_handler = Rc::clone(handler);
    let target = project.target();
    let new_label = text_with(
        "redesign.portalProjects.newChatIn",
        &[("project", &project.name)],
    );
    let new_button = small_button("sidebar-project-new-chat", Icon::Plus)
        .aria_label(new_label.clone())
        .timed_tooltip(TipKind::Instant, tip(new_label, theme))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let action = ProjectAction::NewChat(target.clone());
            new_handler(SidebarAction::Project(action), window, cx);
        });
    let more_handler = Rc::clone(handler);
    let more_button = small_button("sidebar-project-more", Icon::MoreVertical)
        .aria_label(project.name.clone())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            more_handler(SidebarAction::OpenProjectMenu(key.clone()), window, cx);
        });

    // Zero-width slot, so the buttons cover the count and chevron without `.absolute()`.
    let trailing = div()
        .flex_none()
        .w_0()
        .flex()
        .items_center()
        .justify_end()
        .child(new_button)
        .child(more_button);

    header
        .group(row_group)
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            right_handler(
                SidebarAction::OpenProjectMenu(right_key.clone()),
                window,
                cx,
            );
        })
        .child(trailing)
}

/// Wraps a project row header with its deferred menu host when `menu_open` is `true`.
pub(crate) fn wrap_project_header_with_menu(
    project: &ProjectRowModel,
    header: Stateful<Div>,
    menu_open: bool,
    place: ProjectPlace,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    if !menu_open || !is_editable_project_id(&project.id) {
        return header.into_any_element();
    }
    ProjectRowMenuHost {
        project: project.without_chats(),
        place,
        header,
        theme: *theme,
        handler: Rc::clone(handler),
    }
    .into_any_element()
}

#[derive(Default)]
struct ProjectMenuUiRegistry(HashMap<WindowId, WeakEntity<ProjectMenuUiState>>);
impl Global for ProjectMenuUiRegistry {}

/// Zero-size helper owning window-scoped project menu state and resetting it when hidden.
#[derive(IntoElement)]
pub(crate) struct ProjectMenuReset(bool);

impl ProjectMenuReset {
    pub(crate) const fn new(shown: bool) -> Self {
        Self(shown)
    }
}

impl RenderOnce for ProjectMenuReset {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui = init_menu_ui_state(window, cx);
        let wid = window.window_handle().window_id();
        let reg = cx.default_global::<ProjectMenuUiRegistry>();
        reg.0.retain(|_, v| v.upgrade().is_some());
        reg.0.insert(wid, ui.downgrade());
        if !self.0 && ui.read(cx).open_for.is_some() {
            reset_and_restore_focus(&ui, window, cx);
        }
        Empty
    }
}

#[derive(IntoElement)]
struct ProjectRowMenuHost {
    project: ProjectRowModel,
    place: ProjectPlace,
    header: Stateful<Div>,
    theme: Theme,
    handler: SidebarActionHandler,
}

fn init_menu_ui_state(window: &mut Window, cx: &mut App) -> Entity<ProjectMenuUiState> {
    window.use_keyed_state(PROJECT_MENU_STATE_KEY, cx, |_, cx| ProjectMenuUiState {
        open_for: None,
        mode: ProjectMenuMode::Actions,
        trigger_bounds: Rc::new(Cell::new(None)),
        focus: cx.focus_handle(),
        previous_focus: None,
    })
}

fn use_menu_ui_state(window: &mut Window, cx: &mut App) -> Entity<ProjectMenuUiState> {
    let wid = window.window_handle().window_id();
    cx.try_global::<ProjectMenuUiRegistry>()
        .and_then(|r| r.0.get(&wid))
        .and_then(WeakEntity::upgrade)
        .unwrap_or_else(|| init_menu_ui_state(window, cx))
}

fn reset_and_restore_focus(ui: &Entity<ProjectMenuUiState>, window: &mut Window, cx: &mut App) {
    let (focus, prev) = ui.update(cx, |s, _| {
        s.open_for = None;
        s.mode = ProjectMenuMode::Actions;
        s.trigger_bounds.set(None);
        (s.focus.clone(), s.previous_focus.take())
    });
    if focus.is_focused(window)
        && let Some(target) = prev
    {
        window.defer(cx, move |w, cx| {
            w.focus(&target, cx);
            w.refresh();
        });
    }
}

/// Returns `true` when the sidebar project context menu holds focus in `window`.
pub fn is_focused(window: &Window, cx: &App) -> bool {
    let wid = window.window_handle().window_id();
    cx.try_global::<ProjectMenuUiRegistry>()
        .and_then(|r| r.0.get(&wid))
        .and_then(WeakEntity::upgrade)
        .is_some_and(|ui| ui.read(cx).focus.is_focused(window))
}

fn submit_rename_action(
    target: &ProjectTarget,
    original: &str,
    draft: &str,
) -> Option<SidebarAction> {
    let clean = validate_project_name(draft)?;
    if clean == original.trim() {
        Some(SidebarAction::DismissContextMenu)
    } else {
        Some(SidebarAction::Project(ProjectAction::Rename {
            target: target.clone(),
            name: clean,
        }))
    }
}

/// Applies one keystroke to the inline rename draft and returns the resulting transition.
pub(crate) fn apply_rename_key(
    draft: &mut RenameDraft,
    original: &str,
    target: &ProjectTarget,
    event: &KeyDownEvent,
    read_clip: impl FnOnce() -> Option<String>,
    write_clip: impl FnOnce(String),
) -> RenameKeyOutcome {
    if is_plain_key(event, "escape") {
        return RenameKeyOutcome::Dismiss;
    }
    if is_plain_key(event, "enter") {
        return match submit_rename_action(target, original, draft.as_str()) {
            Some(SidebarAction::DismissContextMenu) => RenameKeyOutcome::Dismiss,
            Some(action) => RenameKeyOutcome::Submit(action),
            None => RenameKeyOutcome::Ignored,
        };
    }
    if draft.apply_key_for(
        event,
        cfg!(target_os = "macos"),
        MAX_PROJECT_NAME_CHARS,
        read_clip,
        write_clip,
    ) {
        RenameKeyOutcome::Changed
    } else {
        RenameKeyOutcome::Ignored
    }
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

fn dismiss_menu(
    ui: &Option<Entity<ProjectMenuUiState>>,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(state) = ui {
        reset_and_restore_focus(state, window, cx);
    }
    handler(SidebarAction::DismissContextMenu, window, cx);
}

fn set_mode(
    ui: &Option<Entity<ProjectMenuUiState>>,
    mode: ProjectMenuMode,
    focus: &Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(state) = ui {
        state.update(cx, |s, _| s.mode = mode);
    }
    if let Some(handle) = focus {
        let target = handle.clone();
        window.defer(cx, move |w, cx| w.focus(&target, cx));
    }
    window.refresh();
}

fn menu_panel_column() -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(CONFIRM_MAX_WIDTH_PX))
        .px(px(MENU_ROW_PX))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .gap(px(spacing::PORTAL_SPACE_COMPACT))
}

fn build_cancel_button(id: &'static str, ctx: &MenuBuildCtx<'_>) -> Stateful<Div> {
    let (ui, focus) = (ctx.ui.clone(), ctx.focus.clone());
    button(
        id,
        strings::COMMON_CANCEL,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        ctx.theme,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        set_mode(&ui, ProjectMenuMode::Actions, &focus, window, cx);
    })
}

fn button_footer(cancel: Stateful<Div>, primary: Stateful<Div>) -> Div {
    div()
        .flex()
        .flex_row()
        .justify_end()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .child(cancel)
        .child(primary)
}

fn build_rename_surface(ctx: &MenuBuildCtx<'_>, draft: &RenameDraft) -> Div {
    let valid = validate_project_name(draft.as_str()).is_some();
    let field = render_rename_field(
        draft,
        strings::SIDEBAR_PROJECTS_NAME_PLACEHOLDER,
        RENAME_INPUT_MIN_H_PX,
        ctx.theme,
    );

    let cancel_btn = build_cancel_button("sidebar-project-rename-cancel", ctx);
    let save_ui = ctx.ui.clone();
    let save_handler = Rc::clone(ctx.handler);
    let save_action =
        submit_rename_action(&ctx.project.target(), &ctx.project.name, draft.as_str());
    let save_btn = button(
        "sidebar-project-rename-save",
        strings::COMMON_SAVE,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        ctx.theme,
    )
    .when(!valid, |el| el.opacity(0.5))
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        if let Some(action) = save_action.clone() {
            if let Some(state) = &save_ui {
                reset_and_restore_focus(state, window, cx);
            }
            save_handler(action, window, cx);
        }
    });

    menu_panel_column()
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(ctx.theme.text_secondary())
                .child(strings::SIDEBAR_PROJECTS_RENAME_TITLE),
        )
        .child(field)
        .child(button_footer(cancel_btn, save_btn))
}

fn build_project_menu_surface(ctx: &MenuBuildCtx<'_>, mode: &ProjectMenuMode) -> Div {
    let body = match mode {
        ProjectMenuMode::Actions | ProjectMenuMode::Appearance => items::build_actions_surface(ctx),
        ProjectMenuMode::Rename { draft } => build_rename_surface(ctx, draft),
        ProjectMenuMode::ConfirmDelete => items::build_confirm_delete_surface(ctx),
    };
    let dismiss_ui = ctx.ui.clone();
    let dismiss_handler = Rc::clone(ctx.handler);
    let menu = menu_surface(ctx.theme)
        .min_w(px(MENU_MIN_WIDTH))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "sidebar-project-menu".to_owned())
        .child(body);
    let menu: AnyElement = match mode {
        ProjectMenuMode::Actions | ProjectMenuMode::Appearance => {
            wings_ui::menu_nav::shell(items::PROJECT_MENU_ID, menu).into_any_element()
        }
        ProjectMenuMode::ConfirmDelete => {
            wings_ui::menu_nav::shell(items::PROJECT_DELETE_MENU_ID, menu).into_any_element()
        }
        ProjectMenuMode::Rename { .. } => menu.into_any_element(),
    };
    div()
        .flex()
        .items_start()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_mouse_down(MouseButton::Right, stop_mouse_down)
        .on_mouse_down_out(move |_, window, cx| {
            dismiss_menu(&dismiss_ui, &dismiss_handler, window, cx);
        })
        .child(menu)
        .when(ctx.appearance_open, |el| {
            let (ui, focus) = (ctx.ui.clone(), ctx.focus.clone());
            el.child(
                wings_ui::menu_nav::shell(
                    items::PROJECT_APPEARANCE_MENU_ID,
                    items::build_appearance_panel(ctx),
                )
                .submenu(move |window, cx| {
                    set_mode(&ui, ProjectMenuMode::Actions, &focus, window, cx);
                }),
            )
        })
}

fn wrap_project_menu_deferred(
    ctx: &MenuBuildCtx<'_>,
    mode: &ProjectMenuMode,
    trigger_bounds: Bounds<Pixels>,
    focus: &FocusHandle,
    ui: &Entity<ProjectMenuUiState>,
) -> Deferred {
    let surface = build_project_menu_surface(ctx, mode);
    let key_ui = ui.clone();
    let key_handler = Rc::clone(ctx.handler);
    let target = ctx.project.target();
    let orig = ctx.project.name.clone();
    let keyed = div()
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            if !matches!(key_ui.read(cx).mode, ProjectMenuMode::Rename { .. }) {
                cx.stop_propagation();
                if is_plain_key(event, "escape") {
                    dismiss_menu(&Some(key_ui.clone()), &key_handler, window, cx);
                } else {
                    wings_ui::menu_nav::handle_key(event, window, cx);
                }
                return;
            }
            let mut written: Option<String> = None;
            let clip_in = cx.read_from_clipboard().and_then(|c| c.text());
            let outcome = key_ui.update(cx, |s, _| match &mut s.mode {
                ProjectMenuMode::Rename { draft } => {
                    let mut clip_in = clip_in;
                    apply_rename_key(
                        draft,
                        &orig,
                        &target,
                        event,
                        || clip_in.take(),
                        |s| written = Some(s),
                    )
                }
                _ => RenameKeyOutcome::Ignored,
            });
            if let Some(text) = written {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            match outcome {
                RenameKeyOutcome::Changed => {
                    cx.stop_propagation();
                    window.refresh();
                }
                RenameKeyOutcome::Dismiss => {
                    cx.stop_propagation();
                    dismiss_menu(&Some(key_ui.clone()), &key_handler, window, cx);
                }
                RenameKeyOutcome::Submit(action) => {
                    cx.stop_propagation();
                    reset_and_restore_focus(&key_ui, window, cx);
                    key_handler(action, window, cx);
                }
                RenameKeyOutcome::Ignored => cx.stop_propagation(),
            }
        })
        .child(surface);
    deferred_attached_menu(
        trigger_bounds,
        Anchor::BottomRight,
        Anchor::TopRight,
        Some(point(px(0.0), px(PROJECT_MENU_OFFSET_Y_PX))),
        keyed,
        z_order::POPOVER,
    )
}

impl RenderOnce for ProjectRowMenuHost {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui = use_menu_ui_state(window, cx);
        let key = self.project.menu_key();
        let switched = ui.read(cx).open_for.as_deref() != Some(key.as_str());
        let (bounds_cell, focus, mode) = if switched {
            let current_focus = window.focused(cx);
            ui.update(cx, |s, _| {
                s.open_for = Some(key);
                s.mode = ProjectMenuMode::Actions;
                s.trigger_bounds.set(None);
                if s.previous_focus.is_none() {
                    s.previous_focus = current_focus.filter(|h| h != &s.focus);
                }
                (s.trigger_bounds.clone(), s.focus.clone(), s.mode.clone())
            })
        } else {
            let guard = ui.read(cx);
            (
                guard.trigger_bounds.clone(),
                guard.focus.clone(),
                guard.mode.clone(),
            )
        };
        if switched && !focus.is_focused(window) {
            let target = focus.clone();
            window.defer(cx, move |w, cx| w.focus(&target, cx));
        }
        let current_bounds = bounds_cell.get();
        let record_bounds = bounds_cell;
        let ctx = MenuBuildCtx {
            project: &self.project,
            place: &self.place,
            appearance_open: mode == ProjectMenuMode::Appearance,
            ui: Some(ui.clone()),
            focus: Some(focus.clone()),
            theme: &self.theme,
            handler: &self.handler,
        };
        // Wait for the header's first prepaint rather than laying an unanchored menu in flow.
        let popover = current_bounds
            .filter(is_valid_bounds)
            .map(|target| wrap_project_menu_deferred(&ctx, &mode, target, &focus, &ui));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .on_children_prepainted(move |children, window, cx| {
                let next = children.first().copied().filter(is_valid_bounds);
                let prev = record_bounds.replace(next);
                if prev != next {
                    window.defer(cx, |w, _| w.refresh());
                }
            })
            .child(self.header)
            .children(popover)
    }
}

#[cfg(test)]
#[path = "project_menu_tests.rs"]
mod tests;
