//! State transitions, tab-pinning/closing history, and `ShellAction` dispatch
//! for [`ShellState`].

use crate::plugin_contrib::apply_open_plugin_route;

use super::{
    DEFAULT_OVERVIEW_WIDTH_PX, DEFAULT_SIDEBAR_WIDTH_PX, MAX_TOASTS, NavDestination, ShellAction,
    ShellState, TabActivity, TabChat, TabDrop, TabItem, TabList, ToastItem, clamp_overview_width,
    clamp_sidebar_width,
};

/// Maximum number of recently closed tabs retained for reopen (`Mod+Shift+T`).
pub const MAX_CLOSED_TABS: usize = 10;

/// Minimal metadata retained when a workspace tab is closed so it can be reopened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedTabEntry {
    pub id: String,
    pub title: String,
    /// A tab of the right side, named by `id`, rather than a chat.
    pub pane: bool,
}

fn activate_tab(tab: &mut TabItem) {
    tab.active = true;
    tab.unread = false;
    if tab.status == TabActivity::Unread {
        tab.status = TabActivity::Idle;
    }
}

impl ShellState {
    /// Returns `true` when `tab` is pinned either on its own flag or in [`Self::pinned_tab_ids`].
    pub fn is_tab_pinned(&self, tab: &TabItem) -> bool {
        tab.pinned || self.pinned_tab_ids.contains(&tab.id)
    }

    /// Returns open tabs in visual order (pinned tabs before unpinned tabs),
    /// preserving relative order within each group.
    pub fn visual_tabs(&self) -> Vec<&TabItem> {
        let mut pinned = Vec::new();
        let mut unpinned = Vec::new();
        for tab in &self.tabs {
            if self.is_tab_pinned(tab) {
                pinned.push(tab);
            } else {
                unpinned.push(tab);
            }
        }
        pinned.extend(unpinned);
        pinned
    }

    /// Records a non-empty closed tab in [`Self::closed_tabs`] (deduplicated,
    /// capped at [`MAX_CLOSED_TABS`]).
    pub fn record_closed_tab(&mut self, id: String, title: String) {
        if id.trim().is_empty() {
            return;
        }
        self.push_closed(ClosedTabEntry {
            id,
            title,
            pane: false,
        });
    }

    /// Records a closed tab of the right side, so that it reopens before chats closed earlier.
    pub fn record_closed_pane(&mut self, key: &str) {
        self.push_closed(ClosedTabEntry {
            id: key.to_owned(),
            title: String::new(),
            pane: true,
        });
    }

    /// Takes the last closed tab off the list when it belongs to the right side.
    pub fn take_closed_pane(&mut self) -> Option<String> {
        let last = self.closed_tabs.pop_if(|entry| entry.pane);
        last.map(|entry| entry.id)
    }

    fn push_closed(&mut self, entry: ClosedTabEntry) {
        self.closed_tabs
            .retain(|old| (old.pane, &old.id) != (entry.pane, &entry.id));
        if self.closed_tabs.len() >= MAX_CLOSED_TABS {
            let drop_count = self.closed_tabs.len() - MAX_CLOSED_TABS + 1;
            self.closed_tabs.drain(..drop_count);
        }
        self.closed_tabs.push(entry);
    }

    /// Turns the palette to `page`, with an empty search.
    pub fn open_palette_page(&mut self, page: Option<crate::model::PalettePage>) {
        self.command_page = page;
        self.command_query.clear();
        self.command_selected_index = 0;
    }

    /// Clears [`Self::tab_context_menu`] when its target tab is no longer open.
    pub fn prune_tab_context_menu(&mut self) {
        if let Some(id) = self.tab_context_menu.as_deref()
            && !self.tabs.iter().any(|tab| tab.id == id)
        {
            self.tab_context_menu = None;
        }
    }

    /// Opens the right-click context menu for `id` when it names an open tab,
    /// dismissing any other transient shell popover.
    pub fn open_tab_context_menu(&mut self, id: &str) {
        if id.is_empty() || !self.tabs.iter().any(|tab| tab.id == id) {
            self.tab_context_menu = None;
            return;
        }
        self.tab_context_menu = Some(id.to_owned());
        self.tab_menu_open = false;
        self.status_bar_menu = None;
        self.context_usage_panel = None;
        self.notifications_open = false;
    }

    /// Toggles pin membership for the open tab matching `id`, keeping pinned
    /// tabs stably sorted before unpinned tabs.
    pub fn toggle_pin_tab(&mut self, id: &str) -> bool {
        self.tab_context_menu = None;
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        let now_pinned = !self.is_tab_pinned(&self.tabs[pos]);
        if now_pinned {
            self.pinned_tab_ids.insert(id.to_owned());
        } else {
            self.pinned_tab_ids.remove(id);
        }
        self.tabs[pos].pinned = now_pinned;
        let pinned_ids = &self.pinned_tab_ids;
        self.tabs
            .sort_by_key(|tab| !(tab.pinned || pinned_ids.contains(&tab.id)));
        true
    }

    /// Moves tabs before `before`, or to the end, keeping their order.
    pub fn reorder_tabs(&mut self, ids: &[String], before: Option<&str>) {
        if before.is_some_and(|b| ids.iter().any(|id| id == b)) {
            return;
        }
        let tabs = std::mem::take(&mut self.tabs).into_iter();
        let (moving, mut kept): (Vec<_>, Vec<_>) = tabs.partition(|t| ids.contains(&t.id));
        let at = before.and_then(|b| kept.iter().position(|t| t.id == b));
        let at = at.unwrap_or(kept.len());
        kept.splice(at..at, moving);
        self.tabs = kept;
    }

    /// Closes every closeable unpinned tab except `keep_id`, returning the
    /// number of tabs closed. No-op when `keep_id` is not an open tab.
    pub fn close_other_tabs(&mut self, keep_id: &str) -> usize {
        self.tab_context_menu = None;
        if !self.tabs.iter().any(|tab| tab.id == keep_id) {
            return 0;
        }
        let to_close: Vec<String> = self
            .visual_tabs()
            .into_iter()
            .filter(|tab| tab.id != keep_id && tab.closeable && !self.is_tab_pinned(tab))
            .map(|tab| tab.id.clone())
            .collect();
        let mut closed = 0;
        for id in to_close {
            if self.close_tab(&id) {
                closed += 1;
            }
        }
        closed
    }

    /// Closes every closeable unpinned tab strictly after `id` in visual order,
    /// returning the number of tabs closed. No-op when `id` is not found.
    pub fn close_tabs_to_right(&mut self, id: &str) -> usize {
        self.tab_context_menu = None;
        let ordered = self.visual_tabs();
        let Some(pos) = ordered.iter().position(|tab| tab.id == id) else {
            return 0;
        };
        let to_close: Vec<String> = ordered[pos + 1..]
            .iter()
            .filter(|tab| tab.closeable && !self.is_tab_pinned(tab))
            .map(|tab| tab.id.clone())
            .collect();
        let mut closed = 0;
        for target in to_close {
            if self.close_tab(&target) {
                closed += 1;
            }
        }
        closed
    }

    /// Pops and reopens the most recently closed tab entry (LIFO), skipping
    /// blank IDs and focusing the tab if it is already open.
    pub fn reopen_closed_tab(&mut self) -> Option<ClosedTabEntry> {
        self.tab_context_menu = None;
        while let Some(entry) = self.closed_tabs.pop() {
            if entry.pane || entry.id.trim().is_empty() {
                continue;
            }
            if self.tabs.iter().any(|tab| tab.id == entry.id) {
                self.select_tab(&entry.id);
                return Some(entry);
            }
            let mut tab = TabItem::new(entry.id.clone(), entry.title.clone());
            tab.pinned = self.pinned_tab_ids.contains(&tab.id);
            self.open_tab(tab);
            return Some(entry);
        }
        None
    }

    /// Selects a navigation destination and dismisses transient tab menus.
    pub fn select_nav(&mut self, destination: NavDestination) {
        self.active_nav = destination;
        self.active_plugin_route = None;
        self.tab_menu_open = false;
        self.tab_context_menu = None;
        self.status_bar_menu = None;
        self.context_usage_panel = None;
        self.notifications_open = false;
    }

    /// Activates the tab matching `id`, returning `true` if it exists.
    pub fn select_tab(&mut self, id: &str) -> bool {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return false;
        }
        for tab in &mut self.tabs {
            if tab.id == id {
                activate_tab(tab);
            } else {
                tab.active = false;
            }
        }
        self.tab_menu_open = false;
        self.tab_context_menu = None;
        self.context_usage_panel = None;
        true
    }

    /// Appends a tab and activates it (or focuses it if `id` is already open).
    pub fn open_tab(&mut self, mut tab: TabItem) -> &TabItem {
        if let Some(pos) = self.tabs.iter().position(|existing| existing.id == tab.id) {
            let id = self.tabs[pos].id.clone();
            self.select_tab(&id);
            return &self.tabs[pos];
        }
        for existing in &mut self.tabs {
            existing.active = false;
        }
        activate_tab(&mut tab);
        self.tab_context_menu = None;
        self.context_usage_panel = None;
        self.tabs.push(tab);
        self.tabs.last().expect("tab was just pushed")
    }

    /// Closes the tab matching `id` when it is closeable and unpinned.
    /// Records non-empty closed tabs in [`Self::closed_tabs`] (capped at
    /// [`MAX_CLOSED_TABS`]) and activates the nearest remaining neighbor when
    /// the active tab closes.
    pub fn close_tab(&mut self, id: &str) -> bool {
        self.tab_context_menu = None;
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        if !self.tabs[pos].closeable || self.is_tab_pinned(&self.tabs[pos]) {
            return false;
        }
        let removed = self.tabs.remove(pos);
        self.record_closed_tab(removed.id, removed.title);
        if removed.active {
            self.context_usage_panel = None;
        }
        if removed.active && !self.tabs.is_empty() {
            let next = pos.min(self.tabs.len() - 1);
            for (idx, tab) in self.tabs.iter_mut().enumerate() {
                if idx == next {
                    activate_tab(tab);
                } else {
                    tab.active = false;
                }
            }
        }
        true
    }

    /// Returns the currently active tab, if any.
    pub fn active_tab(&self) -> Option<&TabItem> {
        self.tabs.iter().find(|tab| tab.active)
    }

    /// Pushes a toast onto the stack, replacing any existing toast with the same ID.
    /// Evicts the oldest entry when inserting a new toast at [`MAX_TOASTS`].
    pub fn push_toast(&mut self, toast: ToastItem) {
        let id = toast.id.clone();
        if let Some(existing) = self.toasts.iter_mut().find(|item| item.id == toast.id) {
            *existing = toast;
        } else {
            if self.toasts.len() >= MAX_TOASTS {
                self.toasts.drain(..=self.toasts.len() - MAX_TOASTS);
            }
            self.toasts.push(toast);
        }
        self.toast_deck.pushed(&id, &self.toasts);
    }

    /// Removes the toast matching `id`, returning `true` if one was removed.
    pub fn dismiss_toast(&mut self, id: &str) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|toast| toast.id != id);
        self.toast_deck.settle(&self.toasts);
        self.toasts.len() != before
    }

    /// Sets the docked sidebar width after clamping, ignoring non-finite inputs.
    pub fn set_sidebar_width(&mut self, width_px: f32) {
        if width_px.is_finite() {
            self.sidebar_width = clamp_sidebar_width(width_px);
        }
    }

    /// Sets the docked overview width after clamping, ignoring non-finite inputs.
    pub fn set_overview_width(&mut self, width_px: f32) {
        if width_px.is_finite() {
            self.overview_width = clamp_overview_width(width_px);
        }
    }

    /// Restores both docked sidebar and overview widths to their defaults.
    pub fn reset_pane_widths(&mut self) {
        self.sidebar_width = DEFAULT_SIDEBAR_WIDTH_PX;
        self.overview_width = DEFAULT_OVERVIEW_WIDTH_PX;
    }

    /// Flips the user's tab-strip preference, closing menus anchored to the strip.
    pub fn toggle_tab_bar(&mut self) {
        self.tab_bar_hidden = Some(!self.tab_bar_hidden.unwrap_or(false));
        self.tab_menu_open = false;
        self.tab_context_menu = None;
        self.show_tab_bar = self.active_nav.is_native();
        self.enforce_tab_bar_preference();
    }

    /// Re-hides the tab strip after navigation has reset [`Self::show_tab_bar`],
    /// leaving it untouched when the user has not hidden it.
    pub fn enforce_tab_bar_preference(&mut self) {
        if self.tab_bar_hidden == Some(true) {
            self.show_tab_bar = false;
        }
    }

    /// Width the rail is painted at now.
    pub fn rail_width(&self) -> f32 {
        self.rail.painted(self.rail_collapsed)
    }

    /// Applies deterministic local shell-chrome state updates for `action`.
    /// Host-owned actions (`NewTab`, `RunCommand`, `PickChipMenu`, `InvokePluginStatus`,
    /// `InvokePluginTitlebarTool`) are left to the caller.
    pub fn apply_action(&mut self, action: &ShellAction) {
        match action {
            ShellAction::SelectNav(dest) => self.select_nav(*dest),
            ShellAction::SelectTab(id) => {
                self.select_tab(id);
            }
            ShellAction::CloseTab(id) => {
                self.close_tab(id);
            }
            ShellAction::OpenTabMenu(id, at) => {
                self.open_tab_context_menu(id);
                self.tab_context_anchor = *at;
                self.tab_chat = TabChat::default();
            }
            ShellAction::ToggleTabList => {
                let shown = self.tab_menu_open && self.tab_list.is_some();
                self.tab_menu_open = shown;
                self.apply_action(&ShellAction::ToggleTabMenu);
                self.tab_list = self.tab_menu_open.then(TabList::default);
            }
            ShellAction::PointAtTab(at) => {
                if let Some(list) = &mut self.tab_list {
                    (list.at, list.pointed) = (*at, true);
                }
            }
            ShellAction::DismissTabMenu => {
                self.tab_context_menu = None;
                self.tab_chat.open = None;
            }
            ShellAction::OpenEmptyMenu(place, x, y) => self.empty_menu = Some((*place, *x, *y)),
            ShellAction::DismissEmptyMenu => self.empty_menu = None,
            ShellAction::TogglePinTab(id) => {
                self.toggle_pin_tab(id);
            }
            ShellAction::CloseOtherTabs(id) => {
                self.close_other_tabs(id);
            }
            ShellAction::CloseTabsToRight(id) => {
                self.close_tabs_to_right(id);
            }
            ShellAction::ReopenClosedTab => {
                self.reopen_closed_tab();
            }
            ShellAction::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            ShellAction::ToggleOverview => self.overview_open = !self.overview_open,
            ShellAction::ToggleRail => self.rail.toggle(&mut self.rail_collapsed),
            ShellAction::Rail(action) => self.rail.apply(&mut self.rail_collapsed, *action),
            ShellAction::OpenCommandPalette => {
                self.command_palette_open = true;
                self.empty_menu = None;
                self.command_selected_index = 0;
                self.tab_menu_open = false;
                self.tab_context_menu = None;
                self.status_bar_menu = None;
                self.context_usage_panel = None;
                self.notifications_open = false;
            }
            ShellAction::HighlightCommand(row) => self.command_selected_index = *row,
            ShellAction::CommandPaletteBack => self.open_palette_page(None),
            ShellAction::CloseCommandPalette => {
                self.command_palette_open = false;
                self.command_query.clear();
                self.command_selected_index = 0;
                self.command_page = None;
                self.command_mod_held = false;
            }
            ShellAction::ToggleTabMenu => {
                self.tab_menu_open = !self.tab_menu_open;
                self.tab_list = None;
                if self.tab_menu_open {
                    self.tab_context_menu = None;
                    self.status_bar_menu = None;
                    self.context_usage_panel = None;
                    self.notifications_open = false;
                }
            }
            ShellAction::DismissToast(id) => {
                self.dismiss_toast(id);
            }
            ShellAction::ClearToasts => {
                self.toasts.clear();
                self.toast_deck.settle(&self.toasts);
            }
            ShellAction::ToggleToasts => self.toast_deck.expanded = !self.toast_deck.expanded,
            ShellAction::HoverToasts(over) => self.toast_deck.hovered = *over,
            ShellAction::ToggleToastDetail(id) | ShellAction::CopyToastDetail(id) => {
                let toast = self.toasts.iter_mut().find(|t| t.id == *id);
                if let Some(detail) = toast.and_then(|t| t.detail.as_mut()) {
                    if matches!(action, ShellAction::CopyToastDetail(_)) {
                        detail.copied = true;
                    } else {
                        detail.open = !detail.open;
                    }
                }
            }
            ShellAction::ToggleStatusBar => {
                self.status_bar_open = !self.status_bar_open;
                self.status_bar_menu = None;
                self.context_usage_panel = None;
            }
            ShellAction::ToggleTabBar => self.toggle_tab_bar(),
            ShellAction::ToggleContextUsagePanel(anchor) => {
                if self.context_usage_panel.is_some() {
                    self.context_usage_panel = None;
                } else if self.status_bar_open
                    && !self.hidden_items.contains("context-usage")
                    && !self.command_palette_open
                {
                    let pos = anchor
                        .filter(|(x, y)| x.is_finite() && y.is_finite())
                        .map_or((f32::MAX, f32::MAX), |(x, y)| (x.max(0.0), y.max(0.0)));
                    self.context_usage_panel = Some(pos);
                    self.status_bar_menu = None;
                    self.tab_menu_open = false;
                    self.tab_context_menu = None;
                    self.notifications_open = false;
                }
            }
            ShellAction::CloseContextUsagePanel => {
                self.context_usage_panel = None;
            }
            ShellAction::ResizeSidebar(width) => self.set_sidebar_width(*width),
            ShellAction::ResizeOverview(width) => self.set_overview_width(*width),
            ShellAction::ResetPaneWidths => self.reset_pane_widths(),
            ShellAction::OpenPluginRoute(route) => apply_open_plugin_route(self, route),
            ShellAction::HoverChipMenu { index, sub } => {
                if let Some(menu) = &mut self.chip_menu {
                    if *sub {
                        menu.sub_cursor = Some(*index);
                    } else if menu.cursor != Some(*index) || menu.sub_cursor.is_none() {
                        (menu.cursor, menu.sub_cursor) = (Some(*index), None);
                        menu.open_sub();
                    }
                }
            }
            ShellAction::CloseChipMenu => self.close_chip_menu(),
            ShellAction::TouchEdge(side) => self.narrow.touch_edge(*side),
            ShellAction::LeaveSheet => self.narrow.leave(),
            ShellAction::CloseSheet => self.narrow.sheet = None,
            ShellAction::DropTabs { ids, to } => {
                if let TabDrop::Here { before } = to {
                    self.reorder_tabs(ids, before.as_deref());
                }
            }
            ShellAction::NewTab
            | ShellAction::OpenChipMenu(..)
            | ShellAction::PickChipMenu(_)
            | ShellAction::OpenSettingsRoute(_)
            | ShellAction::RunCommand(_)
            | ShellAction::PointAtNav(_)
            | ShellAction::InvokePluginStatus { .. }
            | ShellAction::InvokePluginTitlebarTool { .. } => {}
        }
    }
}

#[cfg(test)]
mod tab_bar_tests {
    use super::*;

    #[test]
    fn toggle_tab_bar_remembers_the_choice_across_navigation() {
        let mut state = ShellState {
            tab_menu_open: true,
            tab_context_menu: Some("t".into()),
            ..ShellState::default()
        };
        state.enforce_tab_bar_preference();
        assert!(state.show_tab_bar);
        state.apply_action(&ShellAction::ToggleTabBar);
        assert!(!state.show_tab_bar && !state.tab_menu_open && state.tab_context_menu.is_none());

        // Hosts reset `show_tab_bar` when returning to a native destination.
        state.show_tab_bar = true;
        state.enforce_tab_bar_preference();
        assert!(!state.show_tab_bar);

        // Unhiding off-Chats keeps the strip hidden until a native view returns.
        state.select_nav(NavDestination::Settings);
        state.apply_action(&ShellAction::ToggleTabBar);
        assert_eq!(
            (state.tab_bar_hidden, state.show_tab_bar),
            (Some(false), false)
        );
    }
}
