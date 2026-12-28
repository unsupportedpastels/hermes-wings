//! The git strip at the top of the composer card (`status-stack/coding-row.tsx`): folder, branch,
//! path with a copy button, branch menu and change counts.

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size as fs, line_height_px as lh};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::RevealBar;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;

use super::rows::{ActionButton, BarButton, ROW_META_PX, action_button, button_bar};
use super::status_menu::{MenuItem, MenuPlace, status_menu};
use super::{SECTION_LABEL_OPACITY, fmt_i18n};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{
    ActionHandler, ComposerAction, ComposerState, GitInfo, GitStrip, StatusAction, StatusMenu,
    StatusMenuKind, on_click_action,
};

pub(crate) const CODING_ROW_MIN_HEIGHT_PX: f32 = 28.0;
pub(crate) const CODING_ROW_GAP_PX: f32 = 8.0;
pub(crate) const CODING_ROW_IDENTITY_GAP_PX: f32 = 4.0;
pub(crate) const CODING_ROW_ICON_SLOT_PX: f32 = 14.0;
const CODING_ROW_ICON_SIZE_PX: f32 = 13.0;
const CODING_ROW_FOLDER_MAX_WIDTH_FRACTION: f32 = 0.45;
const CODING_ROW_FOLDER_OPACITY: f32 = 0.80;
const STRIP_GROUP: &str = "coding-status-row";
/// Buttons that appear on hover (`size-4`).
const STRIP_BTN_PX: f32 = 16.0;
/// Ahead and behind counts (`text-[0.68rem]`).
const SYNC_TEXT_PX: f32 = 10.88;
/// Changed lines (`text-[0.72rem]`).
const DELTA_TEXT_PX: f32 = 11.52;

pub(super) fn active_branch_label(state: &ComposerState) -> Option<&str> {
    match &state.status_ui.git {
        GitInfo::NotRepo => return None,
        GitInfo::Repo(strip) if strip.detached => return Some(s::STATUS_STACK_CODING_DETACHED),
        GitInfo::Repo(strip) => {
            let none = s::STATUS_STACK_CODING_NO_BRANCH;
            return Some(strip.branch.as_deref().unwrap_or(none));
        }
        GitInfo::Unknown => {}
    }
    state
        .branch_label
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty() && !b.eq_ignore_ascii_case(s::STATUS_STACK_CODING_NO_BRANCH))
}

pub(super) fn active_workspace_label(state: &ComposerState) -> Option<&str> {
    let label = state.workspace_label.as_deref().map(str::trim);
    label.filter(|w| !w.is_empty())
}

/// `true` when the strip shows: the drawer is open and the chat's folder is in a repository.
pub(crate) fn has_context_header(state: &ComposerState) -> bool {
    state.status_drawer_open && active_branch_label(state).is_some()
}

/// Shortens the usual home folders to `~` (`lib/display-path.ts`). Copying keeps the real path.
pub(crate) fn display_path(raw: &str) -> String {
    let path = raw.trim().replace('\\', "/");
    let path = path.trim_end_matches('/');
    let after_drive = match path.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &path[2..],
        _ => path,
    };
    let home = ["/Users/", "/home/"].into_iter().find_map(|base| {
        let rest = after_drive.strip_prefix(base)?;
        let user = rest.split('/').next().unwrap_or_default();
        (!user.is_empty()).then(|| &rest[user.len()..])
    });
    match home {
        Some(rest) => format!("~{rest}"),
        None if path.is_empty() => raw.trim().to_owned(),
        None => path.to_owned(),
    }
}

fn act(action: StatusAction) -> ComposerAction {
    ComposerAction::Status(action)
}

/// The branch menu, shared by the three dots and the right-click.
pub(crate) fn branch_menu(strip: &GitStrip) -> Vec<MenuItem> {
    let item = |label: String, action: StatusAction| MenuItem::Action {
        icon: None,
        label,
        action: act(action),
        destructive: false,
        enabled: true,
    };
    let from = |base: &str| {
        let label = fmt_i18n("statusStack.coding.branchOffFrom", &[("{base}", base)]);
        let base = Some(base.to_owned());
        item(label, StatusAction::NewWorktree { base })
    };
    let current = strip.branch.as_deref().filter(|_| !strip.detached);
    let trunk = strip.default_branch.as_deref();
    let trunk = trunk.filter(|trunk| Some(*trunk) != current);
    let mut items = vec![MenuItem::Heading(s::STATUS_STACK_CODING_NEW_BRANCH)];
    items.extend(current.map(from));
    items.extend(trunk.map(from));
    if current.is_none() && trunk.is_none() {
        let label = s::STATUS_STACK_CODING_NEW_BRANCH.to_owned();
        items.push(item(label, StatusAction::NewWorktree { base: None }));
    }
    if let (Some(_), Some(trunk)) = (current, trunk) {
        let label = fmt_i18n("statusStack.coding.switchTo", &[("{branch}", trunk)]);
        items.push(item(label, StatusAction::SwitchBranch(trunk.to_owned())));
    }
    items.push(MenuItem::Separator);
    items.push(MenuItem::Heading(s::STATUS_STACK_CODING_WORKTREES));
    let jumps = strip.worktrees.iter().map(|tree| {
        let open = StatusAction::OpenWorktree(tree.path.clone());
        item(tree.branch.clone(), open)
    });
    items.extend(jumps);
    let start = s::SIDEBAR_PROJECTS_START_WORK.to_owned();
    items.push(item(start, StatusAction::NewWorktree { base: None }));
    let convert = s::SIDEBAR_PROJECTS_CONVERT_BRANCH.to_owned();
    items.push(item(convert, StatusAction::ConvertBranch));
    items
}

/// Makes `el` open the Review panel, when there is one.
fn review_link(
    el: Div,
    id: &'static str,
    state: &ComposerState,
    handler: &ActionHandler,
) -> AnyElement {
    if !state.status_ui.can_review || state.status_ui.git.repo().is_none() {
        return el.into_any_element();
    }
    el.id(id)
        .debug_selector(move || id.to_owned())
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(handler, act(StatusAction::OpenReview)))
        .into_any_element()
}

pub(super) fn identity(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<(Div, Div)> {
    let branch = active_branch_label(state)?;
    let glyph = icon(
        Icon::GitBranch,
        CODING_ROW_ICON_SIZE_PX,
        theme.status_success(),
    );
    let leading = div()
        .flex_none()
        .size(px(CODING_ROW_ICON_SLOT_PX))
        .flex()
        .items_center()
        .justify_center();
    let leading = leading.child(review_link(
        div().child(glyph),
        "coding-review-icon",
        state,
        handler,
    ));
    let mut names = div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(CODING_ROW_IDENTITY_GAP_PX));
    if let Some(folder) = active_workspace_label(state) {
        names = names.child(
            div()
                .min_w_0()
                .flex_none()
                .truncate()
                .max_w(relative(CODING_ROW_FOLDER_MAX_WIDTH_FRACTION))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary().opacity(CODING_ROW_FOLDER_OPACITY))
                .child(folder.to_owned()),
        );
    }
    let branch = div()
        .min_w_0()
        .flex_shrink(1.0)
        .truncate()
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_muted().opacity(SECTION_LABEL_OPACITY))
        .child(branch.to_owned());
    let names = names.child(review_link(branch, "coding-review-branch", state, handler));
    Some((leading, names))
}

/// The folder's path with its copy button, out of sight until the strip is hovered or focused.
fn path_and_copy(
    strip: &GitStrip,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> impl IntoElement {
    let ink = theme.text_muted().opacity(0.5);
    let copied = state.status_ui.copied.as_deref() == Some(strip.path.as_str());
    let copy = ActionButton {
        id: SharedString::new_static("coding-copy-path"),
        icon: if copied { Icon::Check } else { Icon::Copy },
        tip: SharedString::new_static(if copied {
            s::COMMON_COPIED
        } else {
            s::FILE_MENU_COPY_PATH
        }),
        selector: "coding-copy-path",
        action: Some(act(StatusAction::Copy(strip.path.clone()))),
        label: None,
        size: STRIP_BTN_PX,
        destructive: false,
    };
    let path = div()
        .min_w_0()
        .truncate()
        .font_family(FONT_MONO)
        .text_size(px(ROW_META_PX))
        .text_color(ink)
        .debug_selector(|| "coding-status-cwd".to_owned())
        .child(display_path(&strip.path));
    let layout = div().flex().flex_1().min_w_0().items_center().gap(px(2.0));
    let bar = RevealBar::new("coding-path", STRIP_GROUP, layout, theme).inset_ring();
    let bar = bar.child(path);
    match action_button(copy, theme, handler) {
        BarButton::Live(button) => bar.button(*button),
        BarButton::Off(face) => bar.child(face),
    }
}

fn branch_button(
    strip: &GitStrip,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> impl IntoElement {
    let kind = StatusMenuKind::Git;
    let open = state.status_ui.menu;
    let open = open.filter(|m| m.kind == kind && m.at.is_none()).is_some();
    let button = ActionButton {
        id: SharedString::new_static("coding-branch-menu"),
        icon: Icon::MoreVertical,
        tip: SharedString::new_static(s::STATUS_STACK_CODING_NEW_BRANCH),
        selector: "coding-branch-menu",
        action: Some(act(StatusAction::OpenMenu(StatusMenu { kind, at: None }))),
        label: None,
        size: STRIP_BTN_PX,
        destructive: false,
    };
    let button = action_button(button, theme, handler);
    // The button stays in sight while its menu is open.
    let hidden_in = (!open).then_some(STRIP_GROUP);
    let slot = div().flex_none().relative();
    slot.child(button_bar(
        "coding-branch-bar",
        vec![button],
        hidden_in,
        theme,
    ))
    .when(open, |el| {
        let items = branch_menu(strip);
        el.child(status_menu(items, MenuPlace::AboveButton, theme, handler))
    })
}

/// Commits ahead and behind, then changed lines, or new files when no line changed.
fn counts(strip: &GitStrip, theme: &Theme) -> Option<Div> {
    let sync = [("↑", strip.ahead), ("↓", strip.behind)];
    let sync: Vec<String> = sync
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(arrow, count)| format!("{arrow}{count}"))
        .collect();
    let lines = strip.added > 0 || strip.removed > 0;
    if sync.is_empty() && !lines && strip.untracked == 0 {
        return None;
    }
    let sync = (!sync.is_empty()).then(|| {
        div()
            .flex()
            .gap(px(6.0))
            .text_size(px(SYNC_TEXT_PX))
            .text_color(theme.text_muted().opacity(super::ROW_MUTED_ALPHA))
            .debug_selector(|| "coding-sync".to_owned())
            .children(sync)
    });
    let changes = div().flex().gap(px(4.0)).text_size(px(DELTA_TEXT_PX));
    let changes = if lines {
        let added = (strip.added > 0).then(|| {
            let text = format!("+{}", strip.added);
            div()
                .text_color(theme.token_color("ui-green", colors::UI_GREEN))
                .child(text)
        });
        let removed = (strip.removed > 0).then(|| {
            let text = format!("−{}", strip.removed);
            div()
                .text_color(theme.token_color("ui-red", colors::UI_RED))
                .child(text)
        });
        Some(changes.children(added).children(removed))
    } else {
        (strip.untracked > 0).then(|| {
            let count = strip.untracked.to_string();
            let label = fmt_i18n("statusStack.coding.changed", &[("{count}", &count)]);
            changes.text_color(theme.status_warning()).child(label)
        })
    };
    let row = div().flex().flex_none().items_center().gap(px(8.0));
    let row = row.debug_selector(|| "coding-counts".to_owned());
    Some(row.children(sync).children(changes))
}

/// Renders the strip.
pub(crate) fn render_context_header(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut el = div()
        .relative()
        .group(STRIP_GROUP)
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(CODING_ROW_GAP_PX))
        .min_h(px(CODING_ROW_MIN_HEIGHT_PX))
        .px(px(14.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(theme.border_hairline())
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .debug_selector(|| "coding-status-bar".to_owned());
    let Some((leading, mut names)) = identity(state, theme, handler) else {
        return el;
    };
    let Some(strip) = state.status_ui.git.repo() else {
        return el.child(leading).child(names);
    };
    names = names
        .child(path_and_copy(strip, state, theme, handler))
        .child(branch_button(strip, state, theme, handler));
    el = el.child(leading).child(names);
    if let Some(counts) = counts(strip, theme) {
        el = el.child(review_link(counts, "coding-review-counts", state, handler));
    }
    let kind = StatusMenuKind::Git;
    let at = state.status_ui.menu.filter(|m| m.kind == kind);
    let menu = at.and_then(|m| m.at).map(|at| {
        let items = branch_menu(strip);
        status_menu(items, MenuPlace::At(at), theme, handler)
    });
    let handler = handler.clone();
    el.on_mouse_down(MouseButton::Right, move |event, window, cx| {
        cx.stop_propagation();
        let at = Some(event.position);
        let open = StatusAction::OpenMenu(StatusMenu { kind, at });
        handler(act(open), window, cx);
    })
    .children(menu)
}

#[cfg(test)]
#[path = "status_stack_git_tests.rs"]
mod tests;
