//! The menus of the chips on the status bar
//! (`workspace-statusbar-item.tsx`, `approval-mode-menu.tsx`).
//!
//! The app fills in the rows. An open menu shares [`ShellState::status_bar_menu`] with the bar's
//! right-click menu, so whatever closes or makes way for that one does the same for this one.

use gpui::{
    Anchor, AnyElement, Deferred, Div, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, anchored, div, point,
    prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_protocol::core::status::local_hardware::LocalHardware;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_CHECK_SIZE_PX, MENU_MIN_WIDTH, MENU_VIEWPORT_MARGIN, deferred_anchored_menu, menu_heading,
    menu_row_base, menu_separator, menu_surface,
};
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::z_order;

use crate::model::{ShellAction, ShellActionHandler, ShellState};
use crate::overlays::transparent_dismiss_backdrop;
use crate::resources_panel::{RESOURCES_WIDTH, render_resources};

mod prompt_cache;

/// `w-72`, the approval menu's width.
const APPROVAL_WIDTH: f32 = 288.0;
/// `sideOffset={8}` between a chip and its menu.
const MENU_GAP: f32 = 8.0;
const DETAIL_LINE: f32 = 1.375;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipMenuKind {
    Workspace,
    Approval,
    Resources,
    PromptCache,
}

/// One entry of a chip's menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChipMenuRow {
    pub id: String,
    pub label: String,
    /// A quiet second line.
    pub detail: Option<&'static str>,
    pub icon: Option<Icon>,
    pub checked: bool,
    pub disabled: bool,
    pub separator_before: bool,
    /// Shown on hover, such as the full path of a folder.
    pub tip: Option<String>,
    /// Entries of the menu this row opens instead of doing something itself.
    pub children: Vec<Self>,
}

/// An open chip menu and the row the keyboard is on.
#[derive(Clone, Debug, PartialEq)]
pub struct ChipMenu {
    pub kind: ChipMenuKind,
    pub title: Option<&'static str>,
    pub note: Option<&'static str>,
    pub rows: Vec<ChipMenuRow>,
    /// What the resources panel shows instead of rows.
    pub hardware: Option<LocalHardware>,
    /// Local clock labels for the last miss and the end of the warm window.
    pub cache_at: Option<String>,
    pub cache_until: Option<String>,
    pub cursor: Option<usize>,
    /// The highlighted entry of the opened submenu.
    pub sub_cursor: Option<usize>,
}

impl ChipMenu {
    pub const fn new(kind: ChipMenuKind) -> Self {
        Self {
            kind,
            title: None,
            note: None,
            rows: Vec::new(),
            hardware: None,
            cache_at: None,
            cache_until: None,
            cursor: None,
            sub_cursor: None,
        }
    }

    /// Takes over the rows of `next`, keeping the highlight while its row is still there.
    pub fn refresh(&mut self, next: Self) {
        let at = |rows: &[ChipMenuRow], id: &str| rows.iter().position(|r| r.id == id);
        let id = self.cursor.and_then(|i| self.rows.get(i)).map(|r| &r.id);
        let cursor = id.and_then(|id| at(&next.rows, id));
        let keep_sub = cursor.is_some_and(|i| !next.rows[i].children.is_empty());
        let sub_cursor = self.sub_cursor.filter(|_| keep_sub);
        *self = Self {
            cursor,
            sub_cursor,
            ..next
        };
    }

    /// The entries the arrow keys walk: the submenu's while one is open.
    fn level(&self) -> &[ChipMenuRow] {
        match (self.cursor, self.sub_cursor) {
            (Some(row), Some(_)) => self.rows.get(row).map_or(&[], |r| &r.children),
            _ => &self.rows,
        }
    }

    fn set_level_cursor(&mut self, to: usize) {
        if self.sub_cursor.is_some() {
            self.sub_cursor = Some(to);
        } else {
            self.cursor = Some(to);
        }
    }

    /// Moves the highlight, going around at the ends and past entries that cannot be used.
    pub fn step(&mut self, down: bool) {
        let level = self.level();
        let len = level.len();
        let from = self.sub_cursor.or(self.cursor);
        let next = (1..=len)
            .map(|n| match (from, down) {
                (None, true) => n - 1,
                (None, false) => len - n,
                (Some(i), true) => (i + n) % len,
                (Some(i), false) => (i + len - n % len) % len,
            })
            .find(|&i| !level[i].disabled);
        if let Some(next) = next {
            self.set_level_cursor(next);
        }
    }

    /// Moves to the first or last entry that can be used.
    pub fn jump(&mut self, last: bool) {
        let level = self.level();
        let to = if last {
            level.iter().rposition(|r| !r.disabled)
        } else {
            level.iter().position(|r| !r.disabled)
        };
        if let Some(to) = to {
            self.set_level_cursor(to);
        }
    }

    /// Opens the highlighted row's submenu on its first usable entry.
    pub fn open_sub(&mut self) -> bool {
        let row = self.cursor.and_then(|i| self.rows.get(i));
        let first = row
            .filter(|r| self.sub_cursor.is_none() && !r.disabled)
            .and_then(|r| r.children.iter().position(|c| !c.disabled));
        self.sub_cursor = self.sub_cursor.or(first);
        first.is_some()
    }

    pub fn close_sub(&mut self) -> bool {
        self.sub_cursor.take().is_some()
    }

    /// Moves to the next enabled entry whose label starts with `ch` (case-insensitive).
    pub fn typeahead(&mut self, ch: char) {
        let level = self.level();
        let from = self.sub_cursor.or(self.cursor);
        let mut ta = wings_ui::menu_nav::Typeahead::default();
        if let Some(to) = ta.push(ch, level.len(), from, std::time::Instant::now(), |i| {
            (level[i].disabled, level[i].label.clone())
        }) {
            self.set_level_cursor(to);
        }
    }

    /// The id of the highlighted entry, if choosing it does something.
    pub fn chosen(&self) -> Option<&str> {
        let row = self.level().get(self.sub_cursor.or(self.cursor)?)?;
        (!row.disabled && row.children.is_empty()).then_some(row.id.as_str())
    }
}

impl ShellState {
    /// The open chip menu, unless its slot was closed or taken.
    pub fn open_chip_menu(&self) -> Option<&ChipMenu> {
        self.chip_menu
            .as_ref()
            .filter(|_| self.status_bar_menu.is_some())
    }

    /// Opens `menu` above the chip whose corner is at `anchor`, closing other popovers.
    pub fn show_chip_menu(&mut self, menu: ChipMenu, anchor: (f32, f32)) {
        self.status_bar_menu = Some(anchor);
        self.chip_menu = Some(menu);
        self.context_usage_panel = None;
        self.tab_menu_open = false;
        self.tab_context_menu = None;
        self.notifications_open = false;
    }

    pub fn close_chip_menu(&mut self) {
        if self.chip_menu.take().is_some() {
            self.status_bar_menu = None;
        }
    }
}

fn detail_line(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(relative(DETAIL_LINE))
        .text_color(theme.text_tertiary())
        .child(text)
}

fn render_row(
    row: &ChipMenuRow,
    index: usize,
    sub: bool,
    lit: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let id = SharedString::from(format!("chip-menu-{}", row.id));
    let selector = id.to_string();
    let (hover, pick) = (on_action.clone(), on_action.clone());
    let row_id = row.id.clone();
    let opens = !row.children.is_empty();
    let words = div()
        .flex_1()
        .min_w_0()
        .child(div().truncate().child(row.label.clone()))
        .children(row.detail.map(|d| detail_line(d, theme)));
    let tip_theme = *theme;
    menu_row_base(theme)
        .id(id)
        .debug_selector(move || selector.clone())
        .when(row.detail.is_some(), Styled::items_start)
        .when(lit, |el| el.bg(theme.floating_hover()))
        .when(row.disabled, |el| el.opacity(theme.opacity_disabled()))
        .children(
            row.icon
                .map(|glyph| icon(glyph, spacing::PORTAL_ICON_SIZE, theme.text_tertiary())),
        )
        .child(words)
        .when(row.checked, |el| {
            el.child(icon(Icon::Check, MENU_CHECK_SIZE_PX, theme.text_primary()))
        })
        .when(opens, |el| {
            el.child(icon(
                Icon::ChevronRight,
                MENU_CHECK_SIZE_PX,
                theme.text_tertiary(),
            ))
        })
        .when_some(row.tip.clone(), |el, tip| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                crate::nav_rail::text_tooltip(tip.clone(), tip_theme, cx)
            })
        })
        .when(!row.disabled, |el| {
            el.cursor_pointer()
                .on_hover(move |over, window, cx| {
                    if *over {
                        hover(ShellAction::HoverChipMenu { index, sub }, window, cx);
                    }
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let action = if opens {
                        ShellAction::HoverChipMenu { index, sub }
                    } else {
                        ShellAction::PickChipMenu(row_id.clone())
                    };
                    pick(action, window, cx);
                })
        })
}

fn render_submenu(
    row: &ChipMenuRow,
    cursor: usize,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> AnyElement {
    let rows = row
        .children
        .iter()
        .enumerate()
        .map(|(i, r)| render_row(r, i, true, i == cursor, theme, on_action));
    let surface = menu_surface(theme)
        .debug_selector(|| "chip-submenu".to_owned())
        .w(px(MENU_MIN_WIDTH))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(rows);
    let menu = anchored()
        .anchor(Anchor::BottomLeft)
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
        .child(surface);
    z_order::deferred_layer(menu, z_order::POPOVER + 2).into_any_element()
}

fn render_surface(
    menu: &ChipMenu,
    state: &ShellState,
    height: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let width = match menu.kind {
        ChipMenuKind::Workspace => MENU_MIN_WIDTH,
        ChipMenuKind::Approval => APPROVAL_WIDTH,
        ChipMenuKind::Resources => RESOURCES_WIDTH,
        ChipMenuKind::PromptCache => 320., // w-80
    };
    let mut surface = menu_surface(theme)
        .debug_selector(|| "chip-menu".to_owned())
        .w(px(width))
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .children(menu.hardware.as_ref().map(|hw| render_resources(hw, theme)))
        .children(menu.title.map(|t| menu_heading(t, theme)))
        .children(
            menu.note
                .map(|t| detail_line(t, theme).px(px(10.0)).pb(px(4.0))),
        )
        .when(menu.title.is_some() && !menu.rows.is_empty(), |el| {
            el.child(menu_separator(theme))
        });
    if menu.kind == ChipMenuKind::PromptCache
        && let Some(miss) = &state.status_bar.cache_miss
    {
        return surface.child(prompt_cache::render(
            &state.status_bar,
            miss,
            menu,
            height,
            theme,
        ));
    }
    for (i, row) in menu.rows.iter().enumerate() {
        if i > 0 && row.separator_before {
            surface = surface.child(menu_separator(theme));
        }
        let open = menu.cursor == Some(i);
        let line = render_row(row, i, false, open, theme, on_action);
        let submenu = menu
            .sub_cursor
            .filter(|_| open && !row.children.is_empty())
            .map(|cursor| render_submenu(row, cursor, theme, on_action));
        // The submenu hangs from the end of its row, level with the row's floor.
        surface = surface.child(
            div()
                .flex()
                .items_end()
                .child(div().flex_1().min_w_0().child(line))
                .children(submenu),
        );
    }
    surface
}

/// The open chip menu with the layer that closes it on a click elsewhere.
pub(crate) fn render_chip_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let (Some(menu), Some((x, y))) = (state.open_chip_menu(), state.status_bar_menu) else {
        return Vec::new();
    };
    let backdrop = transparent_dismiss_backdrop(
        z_order::POPOVER_BACKDROP,
        true,
        ShellAction::CloseChipMenu,
        theme,
        on_action,
    );
    let anchor = match menu.kind {
        ChipMenuKind::Workspace => Anchor::BottomLeft,
        ChipMenuKind::Approval | ChipMenuKind::Resources | ChipMenuKind::PromptCache => {
            Anchor::BottomRight
        }
    };
    let menu = deferred_anchored_menu(
        anchor,
        point(px(x), px(y - MENU_GAP)),
        None,
        render_surface(
            menu,
            state,
            (y - MENU_GAP - MENU_VIEWPORT_MARGIN - 12.).max(32.),
            theme,
            on_action,
        ),
        z_order::POPOVER + 1,
    );
    vec![backdrop, menu]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, disabled: bool) -> ChipMenuRow {
        ChipMenuRow {
            id: id.to_owned(),
            disabled,
            ..ChipMenuRow::default()
        }
    }

    fn menu() -> ChipMenu {
        let more = ChipMenuRow {
            children: vec![row("x", true), row("y", false)],
            ..row("more", false)
        };
        ChipMenu {
            rows: vec![row("home", true), row("a", false), more],
            ..ChipMenu::new(ChipMenuKind::Workspace)
        }
    }

    #[test]
    fn arrows_go_around_and_skip_what_cannot_be_used() {
        let mut m = menu();
        assert_eq!(m.chosen(), None);
        m.step(true);
        assert_eq!(m.chosen(), Some("a"));
        m.step(true);
        assert_eq!((m.cursor, m.chosen()), (Some(2), None));
        m.step(true);
        assert_eq!(m.chosen(), Some("a"));
        m.step(false);
        assert_eq!(m.cursor, Some(2));
        m.jump(false);
        assert_eq!(m.cursor, Some(1));
        let mut empty = ChipMenu::new(ChipMenuKind::Approval);
        empty.step(true);
        assert_eq!(empty.cursor, None);
    }

    #[test]
    fn a_submenu_opens_on_its_first_usable_entry_and_gives_back_the_row() {
        let mut m = menu();
        m.cursor = Some(1);
        assert!(!m.open_sub(), "a plain row has no submenu");
        m.cursor = Some(2);
        assert!(m.open_sub() && m.chosen() == Some("y"));
        m.step(true);
        assert_eq!(m.chosen(), Some("y"));
        assert!(m.close_sub() && m.cursor == Some(2) && !m.close_sub());
    }

    #[test]
    fn new_rows_keep_the_highlight_on_the_same_entry() {
        let mut m = menu();
        m.cursor = Some(1);
        let mut next = menu();
        next.rows.insert(0, row("new", false));
        m.refresh(next);
        assert_eq!(m.chosen(), Some("a"));
        m.refresh(ChipMenu::new(ChipMenuKind::Workspace));
        assert_eq!(m.cursor, None);
    }

    #[test]
    fn closing_the_shared_slot_closes_the_chip_menu() {
        let mut state = ShellState::default();
        state.show_chip_menu(menu(), (10.0, 20.0));
        assert!(state.open_chip_menu().is_some());
        state.status_bar_menu = None;
        assert!(state.open_chip_menu().is_none());
        // The bar's own menu then opens without the old rows.
        assert!(crate::status_bar::apply_status_bar_command(
            &mut state,
            "statusbar:open:5:5"
        ));
        assert!(state.open_chip_menu().is_none() && state.status_bar_menu.is_some());
    }
}
