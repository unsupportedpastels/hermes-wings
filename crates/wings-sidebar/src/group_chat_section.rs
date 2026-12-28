//! Collapsible sidebar `Group chats` section and deferred row actions menu.
//!
//! `portal-group-chats.tsx`, `portal-section-header.tsx` and `portal-sidebar.css`.

use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use crate::context_menu::build_context_menu_separator;
use crate::filter::{decode_sort_f64, encode_sort_f64};
use crate::model::IdCounter;
use gpui::{
    Anchor, AnyView, App, AppContext, Context, Deferred, Div, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::groups::CanonicalRoom;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_MIN_WIDTH, deferred_anchored_menu, menu_row, menu_row_base, menu_surface,
};
use wings_ui::menu_nav;
use wings_ui::tooltip::{TipKind as TK, TooltipTimingExt as _};
use wings_ui::window::drag_spacer;
use wings_ui::z_order::{self, deferred_layer};

#[path = "group_chat_row.rs"]
mod row_view;
/// Maximum height of the scrollable `Group chats` list (`12rem`, `portal-group-chats.tsx:300`).
pub const GROUP_CHATS_MAX_HEIGHT_PX: f32 = 192.0;
/// Icon glyph size inside `.portal-section-action` and `.portal-row-action` (`14px`).
pub const GROUP_ACTION_ICON_PX: f32 = 14.0;
/// Square hit-target size for the hover `...` row action (`1.75rem`, `portal-sidebar.css:1189`).
pub const GROUP_ROW_ACTION_PX: f32 = 28.0;
pub const GROUP_SECTION_ACTION_MARGIN_Y_PX: f32 =
    (line_height_px::PORTAL_SIDEBAR_LABEL_LINE - spacing::PORTAL_TARGET_MIN) * 0.5;
pub const NEW_GROUP_CHAT_LABEL: &str = strings::BOTS_GROUP_NEW_TITLE;
pub const NEW_GROUP_CHAT_TOOLTIP_ID: &str = "sidebar-new-group-chat-tooltip";

const GROUP_ROW_MENU_OFFSET_Y_PX: f32 = 4.0;

/// Shared callback wrapper for [`GroupChatAction`] dispatches.
pub type GroupChatActionHandler = Rc<dyn Fn(GroupChatAction, &mut Window, &mut App)>;

/// Wraps a closure into a cloneable [`GroupChatActionHandler`].
pub fn group_chat_action_handler(
    handler: impl Fn(GroupChatAction, &mut Window, &mut App) + 'static,
) -> GroupChatActionHandler {
    Rc::new(handler)
}

/// Live activity status indicator for a canonical group chat row (`canonical-group-row.tsx:41`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GroupChatLiveState {
    /// Idle room with no active turn or alert.
    #[default]
    Idle,
    /// At least one member agent is working.
    Working,
    /// A member turn failed.
    Failed,
    /// A member is waiting on user input or approval.
    NeedsYou,
}

/// Single group chat entry rendered in the sidebar `Group chats` section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupChatRow {
    /// Stable selection and open key (`canonical:<conn>:<profile>:<room_id>` or legacy name).
    pub key: String,
    /// Underlying gateway `room_id` (or legacy group name).
    pub room_id: String,
    /// Display name shown in the sidebar row.
    pub name: String,
    /// Number of member agents in the group chat.
    pub member_count: usize,
    /// Optional compact relative timestamp label (e.g. `"2m"`).
    pub relative_time: String,
    /// Encoded last-updated timestamp in seconds for `updated_at DESC, key ASC` sorting.
    pub updated_at_bits: u64,
    /// Live activity state badge rendered beside the title.
    pub live_state: GroupChatLiveState,
    /// Whether the room is gateway-hosted (`true`) or a legacy client-driven group (`false`).
    pub is_canonical: bool,
}

impl GroupChatRow {
    /// Builds a canonical sidebar row from a protocol [`CanonicalRoom`].
    pub fn from_canonical(
        key: impl Into<String>,
        room: &CanonicalRoom,
        relative_time: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            room_id: room.room_id.clone(),
            name: room.name.clone(),
            member_count: room.members.len(),
            relative_time: relative_time.into(),
            updated_at_bits: encode_sort_f64(room.updated_at.unwrap_or(0.0)),
            live_state: GroupChatLiveState::Idle,
            is_canonical: true,
        }
    }

    /// Returns the decoded last-updated timestamp in Unix seconds.
    pub const fn updated_at(&self) -> f64 {
        decode_sort_f64(self.updated_at_bits)
    }

    /// Returns the trimmed room name, falling back to `room_id` or the untitled placeholder.
    pub fn display_name(&self) -> &str {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed;
        }
        let id = self.room_id.trim();
        if !id.is_empty() {
            id
        } else {
            strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER
        }
    }

    /// Formats the trailing member-count label (e.g. `"1 agent"` or `"3 agents"`).
    pub fn member_count_label(&self) -> String {
        format_member_count(self.member_count)
    }

    /// Returns `true` when `query` (trimmed, lowercased) matches this row's name
    /// (`portal-group-chats.tsx:103-107`).
    pub fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        needle.is_empty() || self.name.to_lowercase().contains(&needle)
    }
}

/// Formats a member count using generated `wings-i18n` `bots.*` singular/plural labels,
/// matching `redesign-wording.ts:198` (`"${count} agent${count === 1 ? '' : 's'}"`).
pub fn format_member_count(count: usize) -> String {
    wings_i18n::generated::format_plural("bots.group.memberCount", count).unwrap_or_else(|| {
        let noun =
            [strings::BOTS_ROSTER_TITLE, strings::BOTS_AVATAR_TAB_BOT][usize::from(count == 1)];
        format!("{count} {}", noun.to_ascii_lowercase())
    })
}

/// Compact member-avatar descriptor rendered inside a canonical sidebar row's stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupChatMemberFace {
    /// Stable member identifier used for GPUI image identity.
    pub id: String,
    /// Deterministic seed (profile or handle) selecting the default orb and color.
    pub seed: String,
    /// Optional resolved image URL or data URL.
    pub photo_url: Option<String>,
    /// Optional orb shape spec (e.g. `"orb:12"`).
    pub shape: Option<String>,
    /// Optional orb color token/name (e.g. `"violet"`).
    pub color: Option<String>,
}

/// Builds up to four fallback [`GroupChatMemberFace`] descriptors from a [`CanonicalRoom`].
pub fn member_faces_from_canonical(room: &CanonicalRoom) -> Vec<GroupChatMemberFace> {
    room.members
        .iter()
        .take(4)
        .map(|m| {
            let seed = [m.profile.as_str(), m.handle.as_str(), m.member_id.as_str()]
                .into_iter()
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("member")
                .to_owned();
            GroupChatMemberFace {
                id: m.member_id.clone(),
                seed,
                photo_url: None,
                shape: None,
                color: None,
            }
        })
        .collect()
}

/// Pure-data state for the sidebar `Group chats` section (`portal-group-chats.tsx:246-334`).
///
/// Stored beside [`crate::model::SidebarState`] so callers mount group chats through
/// [`crate::render_sidebar_with_groups`] without mutating the core sidebar state layout.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupChatSidebarState {
    /// Whether Bot Mode is loaded (`true` by default; `portal-sidebar.tsx:715,759`).
    pub bot_mode_loaded: bool,
    /// Whether the section is expanded (`$portalGroupChatsSectionOpen`).
    pub open: bool,
    /// Loaded group chat rows sorted by `updated_at DESC, key ASC`.
    pub rooms: Vec<GroupChatRow>,
    /// Optional member avatar stacks keyed by [`GroupChatRow::key`].
    pub member_faces: HashMap<String, Vec<GroupChatMemberFace>>,
    /// Currently open room key (matched against [`GroupChatRow::key`]).
    pub selected_key: Option<String>,
    /// Room identifier whose deferred row actions menu is open.
    pub menu_room_id: Option<String>,
    /// Optional window-space anchor point for the open row actions menu.
    pub menu_anchor: Option<Point<Pixels>>,
    /// Suppresses the header `+` tooltip while a root modal occludes the sidebar.
    pub tooltip_suppressed: bool,
}

impl Default for GroupChatSidebarState {
    fn default() -> Self {
        Self {
            bot_mode_loaded: true,
            open: true,
            rooms: Vec::new(),
            member_faces: HashMap::new(),
            selected_key: None,
            menu_room_id: None,
            menu_anchor: None,
            tooltip_suppressed: false,
        }
    }
}

impl GroupChatSidebarState {
    /// Returns references to rooms matching `search_query` in their existing display order.
    pub fn visible_rooms(&self, search_query: &str) -> Vec<&GroupChatRow> {
        let needle = search_query.trim().to_lowercase();
        if needle.is_empty() {
            return self.rooms.iter().collect();
        }
        self.rooms
            .iter()
            .filter(|room| room.name.to_lowercase().contains(&needle))
            .collect()
    }

    /// Returns `true` when the `Group chats` section should mount for `search_query`.
    pub fn is_visible(&self, search_query: &str) -> bool {
        self.bot_mode_loaded
            && !self.rooms.is_empty()
            && !self.visible_rooms(search_query).is_empty()
    }

    /// Applies a local [`GroupChatAction`] transition, returning `true` when state changed.
    pub fn apply(&mut self, action: &GroupChatAction) -> bool {
        match action {
            GroupChatAction::ToggleSection => {
                self.open = !self.open;
                self.dismiss_menu();
                true
            }
            GroupChatAction::NewGroupChat | GroupChatAction::DisbandRoom(_) => self.dismiss_menu(),
            GroupChatAction::EditRoom(key, _) => {
                self.apply(&GroupChatAction::OpenRoom(key.clone()))
            }
            GroupChatAction::OpenRoom(key) => {
                let changed = self.selected_key.as_deref() != Some(key.as_str());
                self.selected_key = Some(key.clone());
                changed | self.dismiss_menu()
            }
            GroupChatAction::OpenRowMenu { room_id, anchor } => {
                let next_anchor = Some(sanitize_anchor(*anchor));
                let changed = self.menu_room_id.as_deref() != Some(room_id.as_str())
                    || self.menu_anchor != next_anchor;
                self.menu_room_id = Some(room_id.clone());
                self.menu_anchor = next_anchor;
                changed
            }
            GroupChatAction::DismissRowMenu => self.dismiss_menu(),
        }
    }

    /// Closes any open row actions menu, returning `true` if one was open.
    pub fn dismiss_menu(&mut self) -> bool {
        let had_id = self.menu_room_id.take().is_some();
        let had_anchor = self.menu_anchor.take().is_some();
        had_id || had_anchor
    }
}

/// What the row menu can change about a group chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomEdit {
    Rename,
    Settings,
}

/// Interactive events emitted by the sidebar `Group chats` section.
#[derive(Clone, Debug, PartialEq)]
pub enum GroupChatAction {
    /// Toggle the `Group chats` disclosure open or closed.
    ToggleSection,
    /// Activate the header `+` button to create a new group chat.
    NewGroupChat,
    /// Open the group chat identified by its stable [`GroupChatRow::key`].
    OpenRoom(String),
    /// Open the group chat with this key and start changing it.
    EditRoom(String, RoomEdit),
    /// Request deletion/disband of the group chat identified by its [`GroupChatRow::room_id`].
    DisbandRoom(String),
    /// Open the deferred hover `...` or right-click menu for a room row.
    OpenRowMenu {
        /// Identifier of the target room (`GroupChatRow::room_id`).
        room_id: String,
        /// Window-space anchor point from the triggering pointer event.
        anchor: Point<Pixels>,
    },
    /// Dismiss any open row actions menu.
    DismissRowMenu,
}

fn sanitize_anchor(anchor: Point<Pixels>) -> Point<Pixels> {
    let finite = |value: Pixels| {
        if design(value).is_finite() {
            value
        } else {
            px(0.0)
        }
    };
    point(finite(anchor.x), finite(anchor.y))
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

/// Builds the floating tooltip surface for the `New group chat` header `+` action.
pub fn new_group_chat_tooltip_surface(theme: &Theme) -> Div {
    div()
        .debug_selector(|| NEW_GROUP_CHAT_TOOLTIP_ID.to_owned())
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(SharedString::new_static(NEW_GROUP_CHAT_LABEL))
}

struct NewGroupChatTooltip {
    theme: Theme,
}

impl Render for NewGroupChatTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        new_group_chat_tooltip_surface(&self.theme)
    }
}

pub(crate) fn new_group_chat_tooltip(theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| NewGroupChatTooltip { theme }).into()
}

/// Builds the block-layout vertical scroll container (`max_h(192px)` = `12rem`,
/// `portal-group-chats.tsx:300`).
///
/// Omits `.flex().flex_col()` so GPUI `0.3.0` preserves vertical scroll overflow.
pub fn group_chats_scroll_container() -> Stateful<Div> {
    div()
        .id("portal-sidebar-group-chats-scroll")
        .flex_shrink(1.0)
        .w_full()
        .min_w_0()
        .min_h_0()
        .max_h(px(GROUP_CHATS_MAX_HEIGHT_PX))
        .overflow_y_scroll()
}

/// Builds the floating `GroupChatRowActions` menu surface (`portal-group-chats.tsx:169-197`):
/// `Open group chat`, `Rename`, `Group chat settings`, a hairline separator, and destructive
/// `Delete group chat`.
pub fn build_group_chat_row_menu_surface(
    row: &GroupChatRow,
    theme: &Theme,
    handler: &GroupChatActionHandler,
) -> Div {
    const MID: &str = "sidebar-group-row-menu";
    let hover = theme.floating_hover();
    let open_handler = Rc::clone(handler);
    let disband_handler = Rc::clone(handler);
    let dismiss_handler = Rc::clone(handler);
    let open_key = row.key.clone();
    let disband_id = row.room_id.clone();
    let danger_fg = theme.text_danger();
    let danger_hover = theme.danger_hover();

    let open_item = menu_nav::item(
        MID,
        strings::BOTS_CANONICAL_OPEN_GROUP,
        hover,
        menu_nav::weak_action(handler, GroupChatAction::OpenRoom(row.key.clone())),
        menu_row(
            "sidebar-group-menu-open",
            strings::BOTS_CANONICAL_OPEN_GROUP,
            Some(Icon::Users),
            false,
            theme,
        )
        .debug_selector(|| "sidebar-group-menu-open".to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            open_handler(GroupChatAction::OpenRoom(open_key.clone()), window, cx);
        }),
    );

    let edits = [
        (
            RoomEdit::Rename,
            "sidebar-group-menu-rename",
            strings::FILE_MENU_RENAME_TITLE,
            Icon::Pencil,
        ),
        (
            RoomEdit::Settings,
            "sidebar-group-menu-settings",
            strings::BOTS_CANONICAL_ROOM_SETTINGS,
            Icon::Settings,
        ),
    ];
    let edit_items = edits.map(|(edit, id, label, glyph)| {
        let (click_h, key) = (Rc::clone(handler), row.key.clone());
        let el = menu_row(id, label, Some(glyph), false, theme)
            .debug_selector(move || id.to_owned())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                click_h(GroupChatAction::EditRoom(key.clone(), edit), window, cx);
            });
        menu_nav::item(
            MID,
            label,
            hover,
            menu_nav::weak_action(handler, GroupChatAction::EditRoom(row.key.clone(), edit)),
            el,
        )
    });

    let disband_item = menu_nav::item(
        MID,
        strings::BOTS_GROUP_DISBAND_ACTION,
        danger_hover,
        menu_nav::weak_action(handler, GroupChatAction::DisbandRoom(row.room_id.clone())),
        menu_row_base(theme)
            .id("sidebar-group-menu-disband")
            .cursor_pointer()
            .text_color(danger_fg)
            .hover(move |s| s.bg(danger_hover))
            .debug_selector(|| "sidebar-group-menu-disband".to_owned())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                disband_handler(GroupChatAction::DisbandRoom(disband_id.clone()), window, cx);
            })
            .child(icon(Icon::Trash, spacing::PORTAL_ICON_SIZE, danger_fg))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .child(SharedString::new_static(strings::BOTS_GROUP_DISBAND_ACTION)),
            ),
    );

    menu_surface(theme)
        .min_w(px(MENU_MIN_WIDTH))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "sidebar-group-row-menu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_mouse_down(MouseButton::Right, stop_mouse_down)
        .on_mouse_down_out(move |_, window, cx| {
            dismiss_handler(GroupChatAction::DismissRowMenu, window, cx);
        })
        .child(open_item)
        .children(edit_items)
        .child(build_context_menu_separator(theme))
        .child(disband_item)
}

/// Renders the deferred hover `...` / right-click row menu via [`deferred_layer`].
pub fn render_group_chat_row_menu(
    row: &GroupChatRow,
    anchor: Option<Point<Pixels>>,
    theme: &Theme,
    handler: &GroupChatActionHandler,
) -> Deferred {
    let surface = menu_nav::shell(
        "sidebar-group-row-menu",
        build_group_chat_row_menu_surface(row, theme, handler),
    );
    match anchor {
        Some(pos) => deferred_anchored_menu(
            Anchor::TopLeft,
            pos,
            Some(point(px(0.0), px(GROUP_ROW_MENU_OFFSET_Y_PX))),
            surface,
            z_order::POPOVER,
        ),
        None => deferred_layer(div().occlude().child(surface), z_order::POPOVER),
    }
}

fn render_new_group_button(tip: bool, theme: &Theme, h: &GroupChatActionHandler) -> Stateful<Div> {
    let rest_ink = theme.sidebar_label();
    let hover_bg = theme.sidebar_hover();
    let hover_ink = theme.text_primary();
    let press_bg = theme.sidebar_press();
    let tip_theme = *theme;
    let click_handler = Rc::clone(h);

    div()
        .id("sidebar-group-chats-new")
        .group("sidebar-group-chats-new")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_TARGET_MIN))
        .my(px(GROUP_SECTION_ACTION_MARGIN_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.transparent())
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .active(move |s| s.bg(press_bg).text_color(hover_ink))
        .debug_selector(|| "sidebar-group-chats-new".to_owned())
        .when(tip, |e| {
            e.timed_tooltip(TK::Instant, move |_, cx| {
                new_group_chat_tooltip(tip_theme, cx)
            })
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            click_handler(GroupChatAction::NewGroupChat, window, cx);
        })
        .child(
            icon(Icon::Plus, GROUP_ACTION_ICON_PX, rest_ink)
                .group_hover("sidebar-group-chats-new", move |s| s.text_color(hover_ink)),
        )
}

fn render_section_header(
    open: bool,
    needs: Option<Stateful<Div>>,
    tip: bool,
    theme: &Theme,
    h: &GroupChatActionHandler,
) -> Div {
    let hover_ink = theme.text_secondary();
    let toggle_handler = Rc::clone(h);
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };

    let toggle = div()
        .id("sidebar-section-group-chats")
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .gap(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(theme.sidebar_label())
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_ink))
        .debug_selector(|| "sidebar-section-group-chats".to_owned())
        .on_click(move |_, window, cx| {
            toggle_handler(GroupChatAction::ToggleSection, window, cx);
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_regular())
                .child(SharedString::new_static(strings::BOTS_ROSTER_GROUP_CHATS)),
        )
        .child(icon(
            chevron,
            spacing::PORTAL_SIDEBAR_LABEL_GLYPH,
            theme.sidebar_label(),
        ));

    div()
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(4.0))
        .pt(px(spacing::PORTAL_SIDEBAR_LABEL_TOP))
        .pb(px(spacing::PORTAL_SIDEBAR_LABEL_BOTTOM))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .pr(px(4.0))
        .debug_selector(|| "sidebar-group-chats-header".to_owned())
        .child(toggle)
        .children(needs)
        .child(drag_spacer().min_h(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE)))
        .child(render_new_group_button(tip, theme, h))
}

/// The collapsible `Group chats` section, or `None` when it has no room to show.
pub fn render_group_chats_section(
    state: &GroupChatSidebarState,
    search_query: &str,
    theme: &Theme,
    handler: &GroupChatActionHandler,
) -> Option<Div> {
    if !state.bot_mode_loaded || state.rooms.is_empty() {
        return None;
    }
    let visible = state.visible_rooms(search_query);
    if visible.is_empty() {
        return None;
    }

    let expanded = state.open || !search_query.trim().is_empty();
    let tip = !state.tooltip_suppressed;
    let needs = crate::waiting::folded_rooms(&visible, expanded, theme);
    let mut section = div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .debug_selector(|| "sidebar-group-chats".to_owned())
        .child(render_section_header(expanded, needs, tip, theme, handler));

    if expanded {
        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(spacing::PORTAL_SIDEBAR_ROW_GAP));
        let mut ids = IdCounter::default();
        for row in &visible {
            let selected = state.selected_key.as_deref() == Some(row.key.as_str());
            let menu_open = state.menu_room_id.as_deref() == Some(row.room_id.as_str());
            let faces = state
                .member_faces
                .get(&row.key)
                .map_or(&[][..], Vec::as_slice);
            list = list.child(row_view::render_group_chat_row(
                row,
                faces,
                ids.next(&row.key),
                selected,
                menu_open,
                theme,
                handler,
            ));
        }
        section = section.child(group_chats_scroll_container().child(list));
    }

    if let Some(menu_id) = state.menu_room_id.as_deref()
        && let Some(target) = visible.iter().copied().find(|row| row.room_id == menu_id)
    {
        section = section.child(render_group_chat_row_menu(
            target,
            state.menu_anchor,
            theme,
            handler,
        ));
    }

    Some(section)
}

#[cfg(test)]
#[path = "group_chat_section_tests.rs"]
mod tests;
