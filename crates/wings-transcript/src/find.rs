//! Transcript find-in-page state, bounded case-insensitive search, active-row
//! highlight helper, and deferred floating find bar (`6ecdb1f` `find-in-page.ts`,
//! `components/find-bar.tsx`).

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, AnyElement, App, BoxShadow, ClickEvent, Deferred, Div, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, Point, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, anchored, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::{
    Theme,
    tooltip::{TipKind, TooltipTimingExt as _},
    z_order,
};

use crate::message_actions::action_tooltip_view;
use crate::model::{TranscriptMessage, TranscriptState};
use crate::wait_status::tabular_nums;

#[path = "find_incremental.rs"]
mod incremental;
pub use incremental::FindCache;

#[cfg(test)]
#[path = "find_incremental_tests.rs"]
mod incremental_tests;

#[path = "find_marks.rs"]
pub mod marks;
pub use marks::{
    ActiveFindTarget, FindMark, FindMarkColors, FindOverlaySnapshot, mark_colors, overlay,
};

#[path = "find_search.rs"]
mod search;

pub use search::{
    has_mounted_message_blocks, intra_row_scroll_offset, is_message_reasoning_visible,
    measured_message_height_px, message_searchable_len_in, message_searchable_text,
    message_searchable_text_in, resolve_match_intra_offset_px, search_lines, search_messages,
    search_transcript,
};

/// Hard upper bound on stored find matches so broad queries stay responsive on long chats.
pub const MAX_FIND_MATCHES: usize = 5_000;
/// Inset from the transcript viewport's right edge for the floating find bar.
pub const FIND_BAR_RIGHT_MARGIN_PX: f32 = 16.0;
/// Inset from the transcript viewport's top edge for the floating find bar (flush under the chat
/// bar, matching `portal-shell.css:1751-1753`).
pub const FIND_BAR_TOP_MARGIN_PX: f32 = 0.0;
/// Minimum clearance from the outer window edges when clamping the anchored find bar.
pub const FIND_BAR_VIEWPORT_MARGIN_PX: f32 = 8.0;
/// Width of the single-line query input inside the floating find bar (`10rem` / `160px`).
pub const FIND_BAR_INPUT_WIDTH_PX: f32 = 160.0;
/// Height of the single-line query input row inside the floating find bar (`24px`).
pub const FIND_BAR_INPUT_HEIGHT_PX: f32 = 24.0;
/// Square button size for Prev, Next, and Close controls inside the find bar (`h-7 w-7` / `28px`,
/// `components/find-bar.tsx:304-345`).
pub const FIND_BAR_BUTTON_SIZE_PX: f32 = 28.0;
/// Glyph size for Prev, Next, and Close controls (pixel-art 24x24 SVGs span 14/24 of the viewBox,
/// so 16px renders a ~9.3px crisp glyph matching Desktop's 12x12 strokeWidth=1.5 / 14x14 icons).
pub const FIND_BAR_ICON_SIZE_PX: f32 = 16.0;
/// Deferred draw priority for the floating find bar (above scrollbar/timeline, below popovers).
pub const FIND_BAR_LAYER_PRIORITY: usize = z_order::STAGE_OVERLAY + 2;

/// A single case-insensitive match within a transcript message's searchable text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    /// Zero-based index of the message in `TranscriptState::messages`.
    pub message_index: usize,
    /// Stable message identifier (may be empty for unsaved synthetic rows).
    pub message_id: String,
    /// Inclusive UTF-8 byte start offset in [`message_searchable_text`].
    pub byte_start: usize,
    /// Exclusive UTF-8 byte end offset in [`message_searchable_text`].
    pub byte_end: usize,
}

/// Interactive button actions emitted by the floating find bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindAction {
    Prev,
    Next,
    Clear,
    Close,
}

/// Callback type consumed by [`render_find_bar`] and [`build_find_bar_surface`].
pub type FindActionHandler = Rc<dyn Fn(FindAction, &mut Window, &mut App)>;

/// Computes the floating find-bar right-top anchor matching Desktop `find-bar.tsx:293,300`
/// (`fixed right-4` when the right panel is closed, `filesPaneRight + 12px` when open)
/// and `portal-shell.css:1752` (`top: calc(var(--titlebar-band-height) + var(--portal-chat-bar-height))`).
pub fn find_bar_anchor_in_viewport(
    scroll_right: f32,
    scroll_top: f32,
    viewport_w: f32,
) -> (f32, f32) {
    let right_x = if viewport_w.is_finite() && viewport_w > 0.0 && viewport_w - scroll_right <= 16.0
    {
        viewport_w - FIND_BAR_RIGHT_MARGIN_PX
    } else {
        scroll_right - 12.0
    };
    (
        right_x.max(FIND_BAR_VIEWPORT_MARGIN_PX),
        (scroll_top + FIND_BAR_TOP_MARGIN_PX - 1.0).max(FIND_BAR_VIEWPORT_MARGIN_PX),
    )
}

/// Persisted state for the transcript find-in-page overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindState {
    pub open: bool,
    pub query: String,
    pub matches: Vec<FindMatch>,
    pub active_index: usize,
}

impl FindState {
    /// Opens the find bar, preserving the current query and matches if already open.
    pub fn open(&mut self) {
        self.open = true;
    }

    /// Closes the find bar and clears the query, matches, and active cursor.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.matches.clear();
        self.active_index = 0;
    }

    /// Updates the search query, resetting the active cursor and cached matches when changed.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let next = query.into();
        if self.query == next {
            if next.is_empty() {
                self.matches.clear();
                self.active_index = 0;
            }
            return;
        }
        self.query = next;
        self.matches.clear();
        self.active_index = 0;
    }

    /// Recomputes [`Self::matches`] over `messages`, preserving the active match when still present.
    pub fn recompute(&mut self, messages: &[TranscriptMessage]) {
        if !self.open || self.query.is_empty() {
            self.matches.clear();
            self.active_index = 0;
            return;
        }
        let matches = search_messages(messages, &self.query);
        self.replace_matches(matches);
    }

    /// Recomputes [`Self::matches`] over the lines of a file, as [`search_lines`] reads them.
    pub fn recompute_lines(&mut self, count: usize, line: impl Fn(usize) -> String) {
        let matches = search_lines(count, &self.query, line);
        self.replace_matches(matches);
    }

    fn replace_matches(&mut self, matches: Vec<FindMatch>) {
        let prev = self.matches.get(self.active_index).cloned();
        self.matches = matches;
        self.restore_active(prev);
    }

    fn restore_active(&mut self, prev: Option<FindMatch>) {
        if self.matches.is_empty() {
            self.active_index = 0;
            return;
        }
        if let Some(prev) = prev
            && let Some(pos) = self.matches.iter().position(|m| same_match(m, &prev))
        {
            self.active_index = pos;
        } else {
            self.active_index = self.active_index.min(self.matches.len() - 1);
        }
    }

    /// Advances to the next match, wrapping around to the first match.
    pub fn next_match(&mut self) -> Option<&FindMatch> {
        let len = self.matches.len();
        if len == 0 {
            self.active_index = 0;
            return None;
        }
        self.active_index = (self.active_index + 1) % len;
        self.matches.get(self.active_index)
    }

    /// Moves to the previous match, wrapping around to the last match.
    pub fn prev_match(&mut self) -> Option<&FindMatch> {
        let len = self.matches.len();
        if len == 0 {
            self.active_index = 0;
            return None;
        }
        self.active_index = if self.active_index == 0 {
            len - 1
        } else {
            self.active_index - 1
        };
        self.matches.get(self.active_index)
    }

    /// Returns the currently active match, if any.
    pub fn active_match(&self) -> Option<&FindMatch> {
        self.matches.get(self.active_index)
    }

    /// Returns the active match's message index when the find bar is open.
    pub fn active_message_index(&self) -> Option<usize> {
        self.open
            .then(|| self.active_match().map(|m| m.message_index))
            .flatten()
    }

    /// Formats the counter display (`"3 / 12"`, `"0 / 0"` when unmatched, `""` when empty query).
    pub fn counter_label(&self) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        if self.matches.is_empty() {
            return "0 / 0".to_owned();
        }
        let ordinal = self.active_index.min(self.matches.len() - 1) + 1;
        format!("{ordinal} / {}", self.matches.len())
    }
}

fn same_match(a: &FindMatch, b: &FindMatch) -> bool {
    let same_msg = if !a.message_id.is_empty() && !b.message_id.is_empty() {
        a.message_id == b.message_id
    } else {
        a.message_index == b.message_index
    };
    same_msg && a.byte_start == b.byte_start && a.byte_end == b.byte_end
}

/// Recomputes `state.find` over `state.messages` using effective reasoning visibility and
/// collapsed turn-work span rules matching transcript rendering.
pub fn recompute_transcript(state: &mut TranscriptState) {
    let mut find = std::mem::take(&mut state.find);
    if !find.open || find.query.is_empty() {
        find.matches.clear();
        find.active_index = 0;
    } else {
        let matches = search_transcript(state, &find.query);
        find.replace_matches(matches);
    }
    state.find = find;
}

/// Returns `el` unchanged: inline find highlights are painted by [`marks::FindMarksOverlay`]
/// without adding a row tint, wrapper, or border that would shift row heights or `warm_heights`.
pub(crate) fn highlight_row(el: Div, _idx: usize, _find: &FindState, _theme: &Theme) -> Div {
    el
}

fn on_find_click(
    handler: &FindActionHandler,
    action: FindAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| {
        cx.stop_propagation();
        handler(action, window, cx);
    }
}

struct FindButtonSpec {
    id: &'static str,
    glyph: Icon,
    icon_px: f32,
    tip: &'static str,
    action: FindAction,
    enabled: bool,
}

fn find_nav_button(
    spec: FindButtonSpec,
    theme: &Theme,
    handler: &FindActionHandler,
) -> Stateful<Div> {
    let tip_theme = *theme;
    let id = spec.id;
    let tip = spec.tip;
    if !spec.enabled {
        // GPUI 0.3.0 has no `aria_disabled` / `set_disabled`; omit pointer cursor, hover/active
        // styling, and `on_click` so dimmed 0-match buttons do not look or act clickable.
        return div()
            .id(id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(FIND_BAR_BUTTON_SIZE_PX))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.transparent())
            .cursor_default()
            .opacity(theme.opacity_disabled())
            .role(Role::Button)
            .aria_label(tip)
            .debug_selector(move || id.to_owned())
            .child(icon(spec.glyph, spec.icon_px, theme.text_secondary()));
    }
    icon_button(id, spec.glyph, spec.icon_px, FIND_BAR_BUTTON_SIZE_PX, theme)
        .role(Role::Button)
        .aria_label(tip)
        .debug_selector(move || id.to_owned())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            action_tooltip_view(tip, tip_theme, cx)
        })
        .on_click(on_find_click(handler, spec.action))
}

/// Builds the floating find bar surface containing the search icon, injected input, counter,
/// Prev/Next controls, and Close button using only [`Theme`] tokens and generated icons.
pub fn build_find_bar_surface(
    state: &FindState,
    input: AnyElement,
    theme: &Theme,
    handler: &FindActionHandler,
) -> Stateful<Div> {
    let counter = state.counter_label();
    let has_matches = !state.matches.is_empty();
    let prev_btn = find_nav_button(
        FindButtonSpec {
            id: "transcript-find-prev",
            glyph: Icon::ChevronUp,
            icon_px: FIND_BAR_ICON_SIZE_PX,
            tip: strings::FIND_IN_PAGE_PREVIOUS,
            action: FindAction::Prev,
            enabled: has_matches,
        },
        theme,
        handler,
    );
    let next_btn = find_nav_button(
        FindButtonSpec {
            id: "transcript-find-next",
            glyph: Icon::ChevronDown,
            icon_px: FIND_BAR_ICON_SIZE_PX,
            tip: strings::FIND_IN_PAGE_NEXT,
            action: FindAction::Next,
            enabled: has_matches,
        },
        theme,
        handler,
    );
    let close_btn = find_nav_button(
        FindButtonSpec {
            id: "transcript-find-close",
            glyph: Icon::Close,
            icon_px: FIND_BAR_ICON_SIZE_PX,
            tip: strings::COMMON_CLOSE,
            action: FindAction::Close,
            enabled: true,
        },
        theme,
        handler,
    );
    let has_query = !state.query.is_empty();
    let clear_hover = theme.text_primary();
    let input_slot = div()
        .w(px(FIND_BAR_INPUT_WIDTH_PX))
        .min_w_0()
        .h(px(FIND_BAR_INPUT_HEIGHT_PX))
        .flex()
        .items_center()
        .child(div().w_full().h_full().min_w_0().child(input))
        .when(has_query, |slot| {
            // Mirrors Chromium's native `::-webkit-search-cancel-button` inside `<input type="search">`
            // (`components/find-bar.tsx:316`), seated inside the 2px inset focus ring via negative margin.
            slot.child(
                div()
                    .id("transcript-find-clear")
                    .debug_selector(|| "transcript-find-clear".to_owned())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.0))
                    .ml(px(-20.0))
                    .mr(px(4.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .cursor_pointer()
                    .text_color(theme.text_secondary())
                    .hover(move |s| s.text_color(clear_hover))
                    .role(Role::Button)
                    .aria_label(strings::COMMON_CLEAR)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(on_find_click(handler, FindAction::Clear))
                    .child(icon(Icon::Close, 14.0, theme.text_secondary())),
            )
        });
    div()
        .id("transcript-find-bar")
        .debug_selector(|| "transcript-find-bar".to_owned())
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_primary())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(input_slot)
        .when(!counter.is_empty(), |bar| {
            bar.child(
                div()
                    .debug_selector(|| "transcript-find-counter".to_owned())
                    .min_w(px(48.0))
                    .flex_none()
                    .text_center()
                    .font_features(tabular_nums())
                    .text_size(px(font_size::PORTAL_TYPE_KEYCAP_SIZE))
                    .text_color(theme.text_tertiary())
                    .whitespace_nowrap()
                    .child(SharedString::from(counter)),
            )
        })
        .child(prev_btn)
        .child(next_btn)
        .child(close_btn)
}

/// Wraps the find-bar input with Desktop's `2px` inset `outline-ring` when focused
/// (`components/find-bar.tsx:311`: `focus-visible:outline-2 focus-visible:-outline-offset-2`).
pub fn wrap_find_input(input: AnyElement, focused: bool, theme: &Theme) -> AnyElement {
    find_input_wrapper(input, focused, theme).into_any_element()
}

pub(crate) fn find_input_wrapper(input: AnyElement, focused: bool, theme: &Theme) -> Div {
    div()
        .w_full()
        .h_full()
        .min_w_0()
        .flex()
        .items_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .when(focused, |el| {
            el.shadow(vec![BoxShadow {
                color: theme.focus_ring(),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(2.0),
                inset: true,
            }])
        })
        .child(input)
}

fn sanitize_anchor(anchor: Point<Pixels>) -> Point<Pixels> {
    let x = design(anchor.x);
    let y = design(anchor.y);
    let sx = if x.is_finite() {
        x.max(FIND_BAR_VIEWPORT_MARGIN_PX)
    } else {
        FIND_BAR_VIEWPORT_MARGIN_PX
    };
    let sy = if y.is_finite() {
        y.max(FIND_BAR_VIEWPORT_MARGIN_PX)
    } else {
        FIND_BAR_VIEWPORT_MARGIN_PX
    };
    point(px(sx), px(sy))
}

/// Renders the floating find bar anchored at the top-right `anchor` point via
/// [`z_order::deferred_layer`] with `.occlude()` and zero absolute-positioning calls.
pub fn render_find_bar(
    state: &FindState,
    input: AnyElement,
    anchor: Point<Pixels>,
    theme: &Theme,
    on_action: impl Fn(FindAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: FindActionHandler = Rc::new(on_action);
    let surface = build_find_bar_surface(state, input, theme, &handler);
    let overlay = anchored()
        .anchor(Anchor::TopRight)
        .position(sanitize_anchor(anchor))
        .snap_to_window_with_margin(px(FIND_BAR_VIEWPORT_MARGIN_PX))
        .child(div().occlude().child(surface));
    z_order::deferred_layer(overlay, FIND_BAR_LAYER_PRIORITY)
}

#[cfg(test)]
#[path = "find_look_tests.rs"]
mod look_tests;
#[cfg(test)]
#[path = "find_tests.rs"]
mod tests;
