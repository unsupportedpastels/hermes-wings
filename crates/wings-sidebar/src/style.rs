//! Portal sidebar density styles (`cards` / `slim` / `rows`) and layout metrics.
//!
//! Mirrors `apps/desktop/src/store/portal-sidebar-style.ts`,
//! `apps/desktop/src/app/redesign/tokens/sidebar.css` (`243-260`), and
//! `apps/desktop/src/app/chat/sidebar/portal/portal-sidebar.css` (`1856-1935`).

use gpui::{
    AnyElement, BoxShadow, Div, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, spacing};
use wings_ui::Theme;
use wings_ui::scale::px;
use wings_ui::theme::css_shadow_blur;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use crate::agents::{AGENT_CARD_BORDER_PX, AGENT_TEXT_LINE_HEIGHT, render_agent_subtitle};
use crate::avatar::render_agent_avatar_tile;
use crate::model::{
    AgentAvatarSpec, AgentCardModel, HostConnectionState, SidebarActionHandler, StatusIndicatorKind,
};
use crate::rows::{render_status_indicator, tabular_nums};

const SLIM_MACHINE_HEAD_PX: f32 = 32.0;
const SLIM_AGENT_PAD_BLOCK_PX: f32 = 6.0;
const SLIM_AGENT_AVATAR_PX: f32 = 24.0;
const SLIM_AGENT_GAP_PX: f32 = 10.0;
const SLIM_AGENT_ROW_H_PX: f32 = 36.0;

const ROWS_MACHINE_HEAD_PX: f32 = 28.0;
const ROWS_AGENT_PAD_BLOCK_PX: f32 = 4.0;
const ROWS_AGENT_AVATAR_PX: f32 = 20.0;
const ROWS_AGENT_GAP_PX: f32 = 8.0;
const ROWS_AGENT_ROW_H_PX: f32 = 28.0;
const ROWS_CHAT_ROW_H_PX: f32 = 32.0;

const AGENT_PAD_END_INSET_PX: f32 = 8.0;
const CONDENSED_TEXT_GAP_PX: f32 = 8.0;
const CARDS_TEXT_GAP_PX: f32 = 4.0;
const CONDENSED_META_GAP_PX: f32 = 6.0;
const CARDS_ROW_PAD_Y_PX: f32 = 2.0;
const ROWS_ROW_PAD_Y_PX: f32 = 1.0;

/// Visual layout style for the Portal sidebar (`hermes.desktop.portalSidebarStyle.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarStyle {
    /// Two-line agent cards (`Default` in Appearance settings).
    #[default]
    Cards,
    /// One-line `36px` agent cards under a `32px` machine header (`Compact`).
    Slim,
    /// Dense `28px` agent rows under a `28px` header with `32px` chat rows (`Extra compact`).
    Rows,
}

impl SidebarStyle {
    /// Returns the canonical preference string (`"cards"`, `"slim"`, or `"rows"`).
    pub const fn as_pref_str(&self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Slim => "slim",
            Self::Rows => "rows",
        }
    }

    /// Decodes a persisted preference string (`"slim"` / `"rows"`), defaulting to [`Self::Cards`].
    pub fn from_pref_str(raw: &str) -> Self {
        match raw.trim() {
            "slim" => Self::Slim,
            "rows" => Self::Rows,
            _ => Self::Cards,
        }
    }

    /// Returns `true` for condensed single-line styles ([`Self::Slim`] and [`Self::Rows`]).
    pub const fn is_condensed(self) -> bool {
        !matches!(self, Self::Cards)
    }

    /// Returns the exact layout metrics matching the corresponding Desktop stylesheet tokens.
    pub const fn metrics(self) -> SidebarStyleMetrics {
        let pad_x = spacing::PORTAL_SIDEBAR_AGENT_PAD_START;
        let pad_end = spacing::PORTAL_SIDEBAR_AGENT_PAD_END - AGENT_PAD_END_INSET_PX;
        let row_pad_x = spacing::PORTAL_SIDEBAR_CHAT_START;
        let section_gap = spacing::PORTAL_SIDEBAR_SECTION_GAP;
        match self {
            Self::Cards => SidebarStyleMetrics {
                agent_row_h: spacing::PORTAL_SIDEBAR_AGENT_AVATAR
                    + 2.0 * spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK,
                machine_head_h: spacing::PORTAL_SIDEBAR_MACHINE_HEAD,
                chat_row_h: spacing::PORTAL_SIDEBAR_CHAT_ROW,
                avatar_px: spacing::PORTAL_SIDEBAR_AGENT_AVATAR,
                agent_gap: spacing::PORTAL_SIDEBAR_AGENT_GAP,
                show_connected_label: true,
                single_line_agent: false,
                right_align_chat_count: false,
                card_pad_x: pad_x,
                card_pad_end: pad_end,
                card_pad_y: spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK,
                row_pad_x,
                row_pad_y: CARDS_ROW_PAD_Y_PX,
                section_gap,
            },
            Self::Slim => SidebarStyleMetrics {
                agent_row_h: SLIM_AGENT_ROW_H_PX,
                machine_head_h: SLIM_MACHINE_HEAD_PX,
                chat_row_h: spacing::PORTAL_SIDEBAR_CHAT_ROW,
                avatar_px: SLIM_AGENT_AVATAR_PX,
                agent_gap: SLIM_AGENT_GAP_PX,
                show_connected_label: false,
                single_line_agent: true,
                right_align_chat_count: true,
                card_pad_x: pad_x,
                card_pad_end: pad_end,
                card_pad_y: SLIM_AGENT_PAD_BLOCK_PX,
                row_pad_x,
                row_pad_y: CARDS_ROW_PAD_Y_PX,
                section_gap,
            },
            Self::Rows => SidebarStyleMetrics {
                agent_row_h: ROWS_AGENT_ROW_H_PX,
                machine_head_h: ROWS_MACHINE_HEAD_PX,
                chat_row_h: ROWS_CHAT_ROW_H_PX,
                avatar_px: ROWS_AGENT_AVATAR_PX,
                agent_gap: ROWS_AGENT_GAP_PX,
                show_connected_label: false,
                single_line_agent: true,
                right_align_chat_count: true,
                card_pad_x: pad_x,
                card_pad_end: pad_end,
                card_pad_y: ROWS_AGENT_PAD_BLOCK_PX,
                row_pad_x,
                row_pad_y: ROWS_ROW_PAD_Y_PX,
                section_gap,
            },
        }
    }
}

/// Resolved pixel heights, paddings, and feature flags for a [`SidebarStyle`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SidebarStyleMetrics {
    /// Target agent card/row outer height in logical pixels (`56` base, `36` slim, `28` rows).
    pub agent_row_h: f32,
    /// Machine/gateway header row height in logical pixels (`40` cards, `32` slim, `28` rows).
    pub machine_head_h: f32,
    /// Agent chat row minimum height in logical pixels (`40` cards/slim, `32` rows).
    pub chat_row_h: f32,
    /// Agent avatar tile width and height in logical pixels (`32` cards, `24` slim, `20` rows).
    pub avatar_px: f32,
    /// Horizontal gap between avatar tile and text inside an agent card (`12`, `10`, `8`).
    pub agent_gap: f32,
    /// Whether online machine headers display the `"Connected"` status text beside the dot.
    pub show_connected_label: bool,
    /// Whether agent cards lay out name and trailing count on a single horizontal line.
    pub single_line_agent: bool,
    /// Whether condensed agent cards right-align their bare chat count column.
    pub right_align_chat_count: bool,
    /// Leading horizontal padding of an agent card before border compensation (`10px`).
    pub card_pad_x: f32,
    /// Trailing horizontal padding of an agent card before border compensation (`8px`).
    pub card_pad_end: f32,
    /// Vertical block padding of an agent card before border compensation (`12`, `6`, `4`).
    pub card_pad_y: f32,
    /// Leading horizontal padding of a chat row before border compensation (`12px`).
    pub row_pad_x: f32,
    /// Vertical padding applied inside chat rows (`2px` cards/slim, `1px` rows).
    pub row_pad_y: f32,
    /// Vertical gap between sibling sidebar sections and gateway groups (`8px`).
    pub section_gap: f32,
}

impl SidebarStyleMetrics {
    /// Returns `(pad_y, pad_l, pad_r)` compensated for GPUI's `1px` border.
    pub(crate) const fn card_border_padding(self) -> (f32, f32, f32) {
        (
            self.card_pad_y - AGENT_CARD_BORDER_PX,
            self.card_pad_x - AGENT_CARD_BORDER_PX,
            self.card_pad_end - AGENT_CARD_BORDER_PX,
        )
    }

    /// Returns `true` when the machine header's trailing status label should render.
    ///
    /// Condensed styles drop the redundant `"Connected"` label while keeping `"Connecting"` and
    /// `"Offline"` text visible (`portal-sidebar.css:1923-1934`).
    pub(crate) const fn show_host_status_label(self, status: HostConnectionState) -> bool {
        self.show_connected_label || !matches!(status, HostConnectionState::Connected)
    }

    /// Negative vertical margin allowing the `24px` caret target to fit inside `28px` rows.
    pub(crate) const fn caret_margin_y(self) -> f32 {
        if self.single_line_agent && self.avatar_px < spacing::PORTAL_TARGET_MIN {
            -((spacing::PORTAL_TARGET_MIN - self.avatar_px) / 2.0)
        } else {
            0.0
        }
    }
}

/// Formats the bare chat count shown on condensed agent cards (`None` when zero without `more`).
pub(crate) fn condensed_chat_count(active_chat_count: usize, more: bool) -> Option<String> {
    if more {
        Some(format!("{active_chat_count}+"))
    } else {
        (active_chat_count > 0).then(|| active_chat_count.to_string())
    }
}

/// Returns `true` when the filter menu trigger belongs in `.portal-sidebar-head-actions`.
///
/// Mirrors `portal-sidebar-head.tsx:68-73`: condensed styles fold the filter into the search
/// field unless filters are customized or the filter dropdown is already open while search is closed.
pub(crate) const fn show_filter_in_header(
    style: SidebarStyle,
    customized: bool,
    menu_open: bool,
    search_open: bool,
) -> bool {
    !style.is_condensed() || ((customized || menu_open) && !search_open)
}

/// Places the filter trigger in the header or search field for the active [`SidebarStyle`].
pub(crate) fn split_filter_menu(
    state: &crate::model::SidebarState,
    flags: crate::state::render_flags::SidebarRenderFlags<'_>,
    search_visible: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> (Option<AnyElement>, Option<AnyElement>) {
    let in_header = show_filter_in_header(
        state.sidebar_style,
        state.filter.is_customized(flags.has_messaging),
        state.filter.menu_open,
        search_visible,
    );
    let in_search = state.sidebar_style.is_condensed() && search_visible;
    let menu = (in_header || in_search).then(|| {
        crate::filter_menu::render_filter_menu_with_flags(&state.filter, flags, theme, handler)
    });
    if in_header {
        (menu, None)
    } else {
        (None, menu)
    }
}

/// Renders an agent avatar tile sized for `metrics.avatar_px`.
pub(crate) fn render_sized_avatar_tile(
    agent: &AgentCardModel,
    spec: Option<&AgentAvatarSpec>,
    metrics: SidebarStyleMetrics,
    theme: &Theme,
) -> Div {
    let tile = render_agent_avatar_tile(agent, spec, theme);
    if metrics.single_line_agent {
        tile.size(px(metrics.avatar_px))
    } else {
        tile
    }
}

/// Builds an agent card's name + subtitle/count column (two-line for `Cards`, single-line for condensed).
pub(crate) fn render_agent_card_text(
    profile: &str,
    title: String,
    subtitle: Option<String>,
    subtitle_color: Hsla,
    collapsed_indicator: Option<StatusIndicatorKind>,
    metrics: SidebarStyleMetrics,
    theme: &Theme,
) -> Div {
    let name_el = div()
        .min_w_0()
        .when(metrics.single_line_agent, Styled::flex_1)
        .truncate()
        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
        .line_height(relative(AGENT_TEXT_LINE_HEIGHT))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(SharedString::from(title));
    let glyph = collapsed_indicator.and_then(|kind| render_status_indicator(kind, theme));
    if !metrics.single_line_agent {
        let sub = render_agent_subtitle(
            profile.to_owned(),
            subtitle.unwrap_or_default(),
            subtitle_color,
        );
        let subtitle_row: AnyElement = match glyph {
            Some(ind) => div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(CONDENSED_META_GAP_PX))
                .child(ind)
                .child(sub)
                .into_any_element(),
            None => sub.into_any_element(),
        };
        return div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(CARDS_TEXT_GAP_PX))
            .child(name_el)
            .child(subtitle_row);
    }
    let profile_owned = profile.to_owned();
    let count_el = subtitle.filter(|s| !s.is_empty()).map(|text| {
        div()
            .flex_none()
            .whitespace_nowrap()
            .text_right()
            .font_family(wings_ui::faces::body())
            .font_features(tabular_nums())
            .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
            .line_height(relative(AGENT_TEXT_LINE_HEIGHT))
            .font_weight(Theme::weight_regular())
            .text_color(subtitle_color)
            .debug_selector(move || format!("portal-agent-subtitle-{profile_owned}"))
            .child(SharedString::from(text))
    });
    div()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .gap(px(CONDENSED_TEXT_GAP_PX))
        .child(name_el)
        .when(glyph.is_some() || count_el.is_some(), |el| {
            el.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(CONDENSED_META_GAP_PX))
                    .when_some(glyph, ParentElement::child)
                    .when_some(count_el, ParentElement::child),
            )
        })
}

/// Renders the trailing status text slot on a machine header row when visible.
pub(crate) fn render_machine_status_slot(
    label: &'static str,
    color: Hsla,
    selector: String,
    height_px: f32,
    min_width_only: bool,
) -> Div {
    let base = div().flex_none().h(px(height_px));
    let sized = if min_width_only {
        base.min_w(px(spacing::PORTAL_DEVICE_STATUS_SLOT))
            .whitespace_nowrap()
    } else {
        base.w(px(spacing::PORTAL_DEVICE_STATUS_SLOT))
    };
    sized
        .flex()
        .items_center()
        .justify_end()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(1.5))
        .font_weight(Theme::weight_regular())
        .text_color(color)
        .debug_selector(move || selector.clone())
        .child(label)
}

/// Builds the dark-mode `BoxShadow` stack for an agent card (`tokens/sidebar.css:317-320`).
pub(crate) fn agent_card_dark_shadows(theme: &Theme) -> Vec<BoxShadow> {
    let mut shadows = Vec::with_capacity(2);
    if !theme.skin().is_custom_skin() {
        shadows.push(BoxShadow {
            color: theme.color(colors::PORTAL_RAW_AGENT_IDLE_HIGHLIGHT),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: true,
        });
    }
    shadows.push(BoxShadow {
        color: theme.color(colors::PORTAL_RAW_SHADOW_20),
        offset: point(px(0.0), px(1.0)),
        blur_radius: css_shadow_blur(4.0),
        spread_radius: px(0.0),
        inset: false,
    });
    shadows
}

/// Builds the dark-mode `BoxShadow` stack for a selected chat row (`tokens/sidebar.css:293-296`).
pub(crate) fn selected_row_dark_shadows(theme: &Theme) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: theme.color(colors::PORTAL_RAW_SLATE_SELECTED_HIGHLIGHT),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: true,
        },
        BoxShadow {
            color: theme.color(colors::PORTAL_RAW_SLATE_SELECTED_SHADOW),
            offset: point(px(0.0), px(2.0)),
            blur_radius: css_shadow_blur(6.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// Builds the header search toggle square button wrapped in a persistent `FocusHandle`.
pub(crate) fn render_tracked_search_toggle(
    search_visible: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> impl IntoElement {
    crate::view::new_session_keys::track_search_toggle(render_search_toggle(
        search_visible,
        theme,
        handler,
    ))
}

/// Builds the header search toggle square button (`portal-sidebar.css:100-122`).
pub(crate) fn render_search_toggle(
    search_visible: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let press_bg = theme.sidebar_press();
    let (rest_bg, hover_bg, icon_color) = if search_visible {
        (press_bg, press_bg, theme.text_primary())
    } else {
        (
            theme.sidebar_action(),
            theme.sidebar_hover(),
            theme.text_secondary(),
        )
    };
    div()
        .id("sidebar-search-toggle")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON))
        .rounded(px(wings_tokens::generated::radius::PORTAL_RADIUS_CONTROL))
        .bg(rest_bg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .debug_selector(|| "sidebar-search-toggle".to_owned())
        .timed_tooltip(
            TipKind::Instant,
            crate::tip::tip(wings_i18n::generated::strings::SIDEBAR_SEARCH_ARIA, theme),
        )
        .on_click(crate::model::on_click_action(
            handler,
            crate::model::SidebarAction::ToggleSearch,
        ))
        .child(wings_ui::icon::icon(
            Icon::Search,
            spacing::PORTAL_ICON_SIZE,
            icon_color,
        ))
}

#[cfg(test)]
#[path = "style_tests.rs"]
mod tests;
