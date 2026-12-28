//! Drawing of the worktree dialogs' pickers, their lists and the disk-space question.

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, accesskit::Role, anchored, div, point,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row_base, menu_surface};
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_POPOVER, deferred_layer};

use super::dialogs::{Dialog, Kind};
use super::worktree::{self, LowDisk, Picker, Place, Which};
use super::{Cx, Ws};

/// Width of the dialog's column, and so of its pickers.
const COLUMN_PX: f32 = 398.0;
const LIST_PX: f32 = 256.0;
const PICKER_LIST_PX: f32 = 300.0;
const PICKER_GAP_PX: f32 = 4.0;
const PICKER_MARGIN_PX: f32 = 8.0;
const PICKER_SEARCH_PX: f32 = 29.0;
const LIST_SEARCH_PX: f32 = 44.0;
const HINT_PX: f32 = 10.0;
const GLYPH_PX: f32 = 12.8;
const CHEVRON_PX: f32 = 12.0;
const CHECK_PX: f32 = 9.0;
const MENU_ICON_PX: f32 = 16.0;
/// Larger than any window.
const SHIELD_PX: f32 = 20_000.0;

/// Everything the parts of an open worktree dialog are drawn from.
#[derive(Clone, Copy)]
pub(super) struct Pane<'a, 'c> {
    pub(super) ws: &'a Ws,
    pub(super) view: u64,
    pub(super) dialog: &'a Dialog,
    pub(super) place: &'a Place,
    pub(super) theme: &'a Theme,
    pub(super) cx: &'a Cx<'c>,
}

impl Pane<'_, '_> {
    /// The project line, shown when there is another project to choose.
    pub(super) fn project(&self) -> Option<Div> {
        let label = worktree::project_label(self.ws, self.place, self.cx)?;
        let word = s::SIDEBAR_PROJECTS_WORKTREE_PROJECT_LABEL;
        Some(self.trigger(Which::Project, Icon::Folder, word, label))
    }

    /// "branch off main".
    pub(super) fn base(&self) -> Div {
        let name = match (&self.place.bases, &self.place.base) {
            (None, _) => "...".to_owned(),
            (_, base) => base.clone().unwrap_or_default(),
        };
        self.trigger(Which::Base, Icon::GitBranch, templates::BRANCH_OFF, name)
    }

    fn trigger(&self, which: Which, glyph: Icon, word: &'static str, value: String) -> Div {
        let (view, theme) = (self.view, self.theme);
        let id = match which {
            Which::Project => "worktree-project",
            Which::Base => "worktree-base",
        };
        let picker = self.place.picker.as_ref().filter(|p| p.which == which);
        let waits = self.dialog.busy || which == Which::Base && self.place.bases.is_none();
        let (weak, ring) = (self.cx.weak_entity(), theme.focus_ring());
        let quiet = theme.text_tertiary();
        let line = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .group(id)
            .role(Role::Button)
            .aria_label(format!("{word} {value}"))
            .aria_expanded(picker.is_some())
            .tab_index(0)
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .font_weight(Theme::weight_semibold())
            .text_color(quiet)
            .cursor_pointer()
            .focus_visible(move |s| s.bg(ring.opacity(0.2)))
            .child(icon(glyph, GLYPH_PX, quiet))
            .child(div().flex_none().child(word))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_brand())
                    .group_hover(id, |s| s.underline())
                    .child(value),
            )
            .child(icon(Icon::ChevronDown, CHEVRON_PX, quiet))
            .when(waits, |el| el.opacity(theme.opacity_disabled()))
            .when(!waits, |el| {
                el.on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |ws, cx| {
                        worktree::toggle(ws, view, which, window, cx);
                    });
                })
            });
        let open = picker.map(|picker| self.picker(picker));
        div().relative().w_full().child(line).children(open)
    }

    fn picker(&self, picker: &Picker) -> AnyElement {
        let (view, weak) = (self.view, self.cx.weak_entity());
        let search = div()
            .flex_none()
            .h(px(PICKER_SEARCH_PX))
            .mb(px(4.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .border_b_1()
            // The search has the keyboard for as long as its list is open.
            .border_color(self.theme.focus_ring())
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .child(picker.input.clone());
        let list = self
            .list("worktree-picker-list", picker.active)
            .max_h(px(PICKER_LIST_PX))
            .track_scroll(&picker.scroll);
        let surface = menu_surface(self.theme)
            .debug_selector(|| "worktree-picker".to_owned())
            .w(px(COLUMN_PX))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(search)
            .child(list);
        // Like Desktop, a press outside only closes the picker.
        let shield = div()
            .id("worktree-picker-shield")
            .size(px(SHIELD_PX))
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                let _ = weak.update(cx, |ws, cx| worktree::close_picker(ws, view, window, cx));
            });
        let shield = anchored().position(point(px(0.0), px(0.0))).child(shield);
        let menu = anchored()
            .offset(point(px(0.0), px(PICKER_GAP_PX)))
            .snap_to_window_with_margin(px(PICKER_MARGIN_PX))
            .child(surface);
        // A point on the line's corner for the picker to hang from.
        let mount = div().left_0().bottom_0().size_0().child(shield).child(menu);
        deferred_layer(mount.absolute(), MODAL_POPOVER).into_any_element()
    }

    /// The searchable list of "Convert a branch".
    pub(super) fn branches(&self) -> Div {
        let theme = self.theme;
        let search = div()
            .debug_selector(|| "status-dialog-field".to_owned())
            .flex_none()
            .h(px(LIST_SEARCH_PX))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme.focus_ring())
            .child(icon(Icon::Search, MENU_ICON_PX, theme.text_tertiary()))
            .child(div().flex_1().min_w_0().children(self.dialog.input.clone()));
        let list = self
            .list("status-dialog-branches", self.place.active)
            .max_h(px(LIST_PX))
            .p(px(4.0))
            .track_scroll(&self.place.scroll);
        div()
            .flex()
            .flex_col()
            .rounded(px(radius::RADIUS_MD))
            .border_1()
            .border_color(theme.border_hairline())
            .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
            .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
            .when(self.dialog.busy, |el| el.opacity(theme.opacity_disabled()))
            .child(search)
            .child(list)
    }

    fn list(&self, id: &'static str, active: usize) -> Stateful<Div> {
        let rows = worktree::rows(self.ws, self.dialog, self.cx);
        let list = div()
            .id(id)
            .role(Role::ListBox)
            .overflow_y_scroll()
            .flex()
            .flex_col();
        if rows.is_empty() {
            let empty = match self.place.picker.as_ref().map(|picker| picker.which) {
                Some(Which::Project) => s::SIDEBAR_PROJECTS_WORKTREE_PROJECT_NONE,
                Some(Which::Base) => s::SIDEBAR_PROJECTS_BASE_BRANCH_NONE,
                None if self.place.branches.is_none() => s::SIDEBAR_PROJECTS_BRANCHES_LOADING,
                None => s::SIDEBAR_PROJECTS_NO_BRANCHES,
            };
            let empty = div().py(px(24.0)).flex().justify_center().child(empty);
            return list.child(empty.text_color(self.theme.text_tertiary()));
        }
        let active = active.min(rows.len() - 1);
        let rows = rows.into_iter().enumerate();
        list.children(rows.map(|(at, row)| self.row(at, row, at == active)))
    }

    fn row(&self, at: usize, row: worktree::Row, active: bool) -> Stateful<Div> {
        let (view, theme) = (self.view, self.theme);
        let quiet = theme.text_tertiary();
        let small = |text: &'static str| {
            let small = div().flex_none().text_size(px(HINT_PX));
            small.line_height(px(14.0)).text_color(quiet).child(text)
        };
        let (weak, hovered) = (self.cx.weak_entity(), self.cx.weak_entity());
        let name = match &row.pick {
            worktree::Pick::Branch(branch) => format!("status-dialog-branch-{}", branch.name),
            _ => format!("worktree-row-{}", row.label),
        };
        let selector = name.clone();
        let hint = row.hint.map(|hint| small(hint).ml_auto());
        let check = row.checked.then(|| {
            let check = icon(Icon::Check, CHECK_PX, theme.text_primary());
            div().flex_none().ml_auto().pl(px(8.0)).child(check)
        });
        let label = div().min_w_0().truncate().child(row.label.clone());
        menu_row_base(theme)
            .id(SharedString::from(name))
            .debug_selector(move || selector.clone())
            .role(Role::ListBoxOption)
            .aria_label(row.label)
            .aria_selected(active)
            .cursor_pointer()
            .when(active, |el| el.bg(theme.floating_hover()))
            .on_mouse_move(move |_, _, cx| {
                let _ = hovered.update(cx, |ws, cx| worktree::point_at(ws, view, at, cx));
            })
            .child(icon(row.icon, MENU_ICON_PX, quiet))
            .child(label)
            .when(row.star, |el| el.child(small("★")))
            .children(hint)
            .children(check)
            .on_click(move |_, window, cx| {
                let pick = row.pick.clone();
                let _ = weak.update(cx, |ws, cx| worktree::pick(ws, view, pick, window, cx));
            })
    }
}

/// `true` for the two dialogs with a repository.
pub(super) fn is_worktree(kind: &Kind) -> bool {
    matches!(kind, Kind::NewWorktree | Kind::ConvertBranch)
}

/// What the disk has, needs, and where.
pub(super) fn low_disk(low: &LowDisk, theme: &Theme) -> Div {
    let line = |name: &'static str, value: &str| {
        let name = div()
            .flex_none()
            .text_color(theme.text_tertiary())
            .child(name);
        let value = div().min_w_0().truncate().child(value.to_owned());
        let line = div().flex().justify_between().gap(px(12.0));
        line.child(name).child(value)
    };
    div()
        .debug_selector(|| "worktree-low-disk".to_owned())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .child(line(s::SIDEBAR_PROJECTS_LOW_DISK_FREE, &low.free))
        .child(line(s::SIDEBAR_PROJECTS_LOW_DISK_NEEDED, &low.need))
        .child(line(s::SIDEBAR_PROJECTS_LOW_DISK_REPO, &low.path))
}
