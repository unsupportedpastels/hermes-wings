//! Leading status indicators and trailing right-side metadata for sidebar chat rows.
//!
//! Mirrors `6ecdb1f5` `simplified-session-list.tsx:518-572`, `portal-row-indicator.ts:28-67`,
//! and `portal-sidebar-indicators.css:107-121`: when a row has a live turn (or background job),
//! the trailing status label replaces `agent · time` on the right edge on a single line.

use std::sync::{Arc, LazyLock, OnceLock};
use wings_ui::scale::px;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Div, FontFeatures, Hsla, InteractiveElement, IntoElement, ParentElement, Rgba,
    SharedString, Styled, div, hsla, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, letter_spacing_em, line_height_px, spacing};
use wings_ui::icon::{dot, orbit_spinner, spinner};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::{Theme, TrackedDisplayText};

static TIME_TOOLTIP_FN: OnceLock<fn(i64) -> String> = OnceLock::new();

/// Registers the sidebar row timestamp tooltip formatter (`formatMessageTimestamp` with `Today, `).
pub fn set_time_tooltip_formatter(f: fn(i64) -> String) {
    let _ = TIME_TOOLTIP_FN.set(f);
}

fn row_time_ms(row: &ChatRowModel) -> Option<i64> {
    let raw = f64::from_bits(row.updated_at_bits);
    let raw = if raw.is_finite() && raw > 0.0 {
        raw
    } else {
        f64::from_bits(row.created_at_bits)
    };
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    Some(if raw > 1e10 {
        raw.round() as i64
    } else {
        (raw * 1000.0).round() as i64
    })
}

/// Short alias for `with_row_time_tooltip(..., false, theme)`.
pub(crate) fn tip_meta(el: Div, row: &ChatRowModel, theme: &Theme) -> Div {
    with_row_time_tooltip(el, row, false, theme)
}

/// Attaches the lazy absolute-time tooltip to a sidebar trailing metadata block (`session-row.tsx:234`).
pub(crate) fn with_row_time_tooltip(
    mut el: Div,
    row: &ChatRowModel,
    has_live_status: bool,
    theme: &Theme,
) -> Div {
    if has_live_status || row.relative_time.trim().is_empty() {
        return el;
    }
    let Some(fmt) = TIME_TOOLTIP_FN.get().copied() else {
        return el;
    };
    let tip_id = SharedString::from(format!("sidebar-time-tip-{}", row.id));
    let tip_theme = *theme;
    let Some(ms) = row_time_ms(row) else {
        return el;
    };
    // Resolve the percentage against the row, not the tooltip's content-sized wrapper.
    let mut wrapper = div().flex_none();
    wrapper.style().max_size.width = el.style().max_size.width.take();
    wrapper.child(
        el.id(tip_id)
            .timed_tooltip(TipKind::Default, move |w, cx| {
                crate::tip::tip(fmt(ms), &tip_theme)(w, cx)
            })
            .into_any_element(),
    )
}

use super::{AGENT_ROW_META_MARGIN_START_PX, PROJECT_NAME_OPACITY};
use crate::model::{ChatRowModel, SessionDotState, StatusIndicatorKind};

/// Parses a safe `#rgb`, `#rrggbb`, or CSS `hsl(H S% L%)` / `hsl(H, S%, L%)` project icon
/// color into an opaque [`Hsla`]. Returns `None` for malformed, out-of-range, or empty inputs.
pub(crate) fn parse_project_color(raw: &str) -> Option<Hsla> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 6) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let val = u32::from_str_radix(hex, 16).ok()?;
        let (r, g, b) = if hex.len() == 3 {
            ((val >> 8) * 17, ((val >> 4) & 0xf) * 17, (val & 0xf) * 17)
        } else {
            ((val >> 16) & 0xff, (val >> 8) & 0xff, val & 0xff)
        };
        let scale = f32::from(u8::MAX);
        return Some(
            Rgba {
                r: (r as f32) / scale,
                g: (g as f32) / scale,
                b: (b as f32) / scale,
                a: 1.0,
            }
            .into(),
        );
    }
    let body = trimmed
        .get(..4)?
        .eq_ignore_ascii_case("hsl(")
        .then_some(&trimmed[4..])?
        .strip_suffix(')')?;
    let parts: Vec<&str> = if body.contains(',') {
        body.split(',').map(str::trim).collect()
    } else {
        body.split_whitespace().collect()
    };
    let [h_str, s_str, l_str] = *parts.as_slice() else {
        return None;
    };
    let h = h_str.parse::<f32>().ok().filter(|v| v.is_finite())?;
    let parse_pct = |part: &str| {
        part.strip_suffix('%')?
            .parse::<f32>()
            .ok()
            .filter(|v| (0.0..=100.0).contains(v))
    };
    let (s, l) = (parse_pct(s_str)?, parse_pct(l_str)?);
    Some(hsla(
        (h.rem_euclid(360.0) / 360.0) % 1.0,
        s / 100.0,
        l / 100.0,
        1.0,
    ))
}

/// Shared OpenType `tnum` feature list matching `font-variant-numeric: tabular-nums`
/// on `.portal-session-meta` (`519585b:portal-sidebar.css:1034`).
pub(crate) fn tabular_nums() -> FontFeatures {
    static FEATURES: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&FEATURES))
}

/// Applies contextual `margin-inline-start` (`28e866ada7:portal-sidebar.css:790-792,1030,2109-2111`).
pub(crate) fn apply_row_meta_margin(meta: Div, scope: &str, is_branch_child: bool) -> Div {
    match scope {
        "pinned" => meta.ml_auto(),
        _ if is_branch_child => meta.ml(px(spacing::PORTAL_SPACE_TIGHT)),
        _ => meta.ml(px(AGENT_ROW_META_MARGIN_START_PX)),
    }
}

/// Resolves the `.portal-project-icon` ink (`28e866ada7:portal-agent-projects.tsx:310`,
/// `profile-color.ts:47-50`), falling back to `theme.text_secondary()` (`portal-sidebar.css:2584`).
pub(crate) fn project_row_icon_color(color: Option<&str>, theme: &Theme) -> Hsla {
    color
        .and_then(parse_project_color)
        .unwrap_or_else(|| theme.text_secondary())
}

/// Resolves the `.portal-project-name` ink at `opacity: 0.9`
/// (`28e866ada7:portal-sidebar.css:2587-2594`).
pub(crate) fn project_row_name_color(theme: &Theme) -> Hsla {
    theme.sidebar_row_ink().opacity(PROJECT_NAME_OPACITY)
}

pub(crate) const STATUS_SPINNER_PX: f32 = 11.0;
pub(crate) const BACKGROUND_GLYPH_PX: f32 = 11.0;
pub(crate) const ROW_META_GAP_PX: f32 = 6.0;
pub(crate) const ROW_META_TIME_MIN_W_PX: f32 = 24.0;
/// No extra minimum-width padding inside `agent · time` pairs so the dot stays symmetrically spaced.
pub(crate) const ROW_META_PAIR_TIME_MIN_W_PX: f32 = 0.0;
pub(crate) const ROW_META_TRACKING_PX: f32 =
    font_size::PORTAL_SIDEBAR_CAPTION * letter_spacing_em::PORTAL_TRACKING_UI;
/// Adds trailing `letter-spacing` per leading flex child (`agent`, `·`; `portal-sidebar.css:1049-1051`).
pub(crate) const ROW_META_PAIR_GAP_PX: f32 = ROW_META_GAP_PX + ROW_META_TRACKING_PX;

/// Foreground tone for the trailing `.portal-session-meta` segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowMetaTone {
    /// Active running state (`working`, `stalled`, `delegating`, `background`).
    Brand,
    /// Attention-required state (`needs-input`).
    Attention,
    /// Idle timestamp / pinned agent label.
    Muted,
}

impl RowMetaTone {
    /// Resolves the theme foreground color (`portal-sidebar-indicators.css:107-121`).
    pub(crate) fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Attention => status_caption_color(true, false, theme),
            Self::Brand => status_caption_color(false, true, theme),
            Self::Muted => status_caption_color(false, false, theme),
        }
    }
}

/// Live trailing status segment replacing `agent · time` on active sidebar rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowMetaStatus<'a> {
    pub(crate) label: &'a str,
    pub(crate) tone: RowMetaTone,
}

/// Resolved trailing metadata variant for a single sidebar row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrailingMeta<'a> {
    Status(RowMetaStatus<'a>),
    Pair(&'a str, &'a str),
    Agent(&'a str),
    Time(&'a str),
    Empty,
}

/// Selects the trailing metadata payload, suppressing `pinned_meta` and `relative_time` while live.
pub(crate) fn resolve_trailing_meta<'a>(
    pinned_meta: Option<&'a str>,
    relative_time: &'a str,
    status: Option<RowMetaStatus<'a>>,
) -> TrailingMeta<'a> {
    if let Some(live) = status {
        return TrailingMeta::Status(live);
    }
    let trimmed_time = relative_time.trim();
    match (pinned_meta, !trimmed_time.is_empty()) {
        (Some(agent), true) => TrailingMeta::Pair(agent, trimmed_time),
        (Some(agent), false) => TrailingMeta::Agent(agent),
        (None, true) => TrailingMeta::Time(trimmed_time),
        (None, false) => TrailingMeta::Empty,
    }
}

/// Resolves the right-side live status segment for `row` (`portal-row-indicator.ts:28-67`).
///
/// Returns `None` for idle, unread, and draft rows so the caller renders `agent · time` or age.
pub(crate) fn resolve_row_meta_status(row: &ChatRowModel) -> Option<RowMetaStatus<'_>> {
    let effective_dot = row.effective_dot_state();
    if !(effective_dot.has_live_turn() || row.is_background_job) {
        return None;
    }
    let custom = row
        .status_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let label = if let Some(text) = custom {
        text
    } else if row.is_background_job
        || matches!(
            effective_dot,
            SessionDotState::Background | SessionDotState::Delegating
        )
    {
        strings::SIDEBAR_ROW_STATUS_WORKING
    } else {
        row.effective_status_label()?
    };
    let tone = if matches!(effective_dot, SessionDotState::NeedsInput) && !row.is_background_job {
        RowMetaTone::Attention
    } else {
        RowMetaTone::Brand
    };
    Some(RowMetaStatus { label, tone })
}

/// What a screen reader says for a chat: its name, then its state in the words the row shows
/// (`simplified-session-list.tsx:820`, `session-status-dot.tsx:30-92`).
pub(crate) fn spoken_name(row: &ChatRowModel) -> String {
    let state = match row.effective_dot_state() {
        SessionDotState::Idle => None,
        SessionDotState::NeedsInput => Some(strings::SIDEBAR_ROW_NEEDS_INPUT),
        SessionDotState::Unread => Some(strings::SIDEBAR_ROW_FINISHED_UNREAD),
        SessionDotState::Draft => Some(strings::SIDEBAR_ROW_DRAFT_SESSION),
        _ => resolve_row_meta_status(row).map(|status| status.label),
    };
    let title = row.display_title();
    state.map_or_else(|| title.to_owned(), |state| format!("{title}, {state}"))
}

/// Resolves the foreground/fill token for a sidebar status indicator.
pub(crate) fn status_indicator_color(kind: StatusIndicatorKind, theme: &Theme) -> Option<Hsla> {
    match kind {
        StatusIndicatorKind::None => None,
        // portal-status-glyph.css:15: `.portal-indicator-glyph` uses `--portal-text-brand`.
        StatusIndicatorKind::Spinner => Some(theme.text_brand()),
        StatusIndicatorKind::NeedsInputDot => Some(theme.status_warning()),
        // portal-status-glyph.css:48-50: `.portal-indicator-dot--unread` paints `--portal-text-primary`.
        StatusIndicatorKind::UnreadDot => Some(theme.text_primary()),
        // portal-status-glyph.tsx:41-59: `delegating`/`background` share `--portal-text-brand`.
        StatusIndicatorKind::BackgroundGlyph => Some(theme.text_brand()),
        StatusIndicatorKind::DraftDot => Some(theme.status_idle()),
    }
}

/// Resolves the foreground token for a chat row's status label
/// (`portal-row-indicator.ts:48-68`, `portal-sidebar-indicators.css:107-121`).
pub(crate) fn status_caption_color(needs_attention: bool, is_running: bool, theme: &Theme) -> Hsla {
    if needs_attention {
        theme.status_warning()
    } else if is_running {
        theme.text_brand()
    } else {
        theme.sidebar_meta()
    }
}

/// Renders a semantic status indicator glyph/dot for an agent card or chat row.
pub(crate) fn render_status_indicator(
    kind: StatusIndicatorKind,
    theme: &Theme,
) -> Option<AnyElement> {
    let color = status_indicator_color(kind, theme)?;
    let key = kind.key();
    // portal-sidebar.css:1141-1148: `.portal-row-mark` is `--portal-sidebar-dot` (5px) for dots.
    use StatusIndicatorKind as K;
    let d = spacing::PORTAL_SIDEBAR_DOT;
    let (sp, bg) = (STATUS_SPINNER_PX, BACKGROUND_GLYPH_PX);
    let (glyph, slot_px) = match kind {
        K::None => return None,
        K::Spinner => (spinner(sp, color).into_any_element(), sp),
        K::NeedsInputDot | K::UnreadDot | K::DraftDot => (dot(d, color).into_any_element(), d),
        K::BackgroundGlyph => (orbit_spinner(bg, color).into_any_element(), bg),
    };
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(slot_px))
            .debug_selector(move || format!("status-indicator-{key}"))
            .child(glyph)
            .into_any_element(),
    )
}

pub(crate) fn render_row_meta_agent(agent: &str) -> Div {
    let text = TrackedDisplayText::new(agent.to_owned(), ROW_META_TRACKING_PX);
    div().min_w_0().whitespace_nowrap().truncate().child(text)
}

pub(crate) fn render_row_meta_time(relative_time: &str, theme: &Theme) -> Div {
    let text = TrackedDisplayText::new(relative_time.to_owned(), ROW_META_TRACKING_PX);
    div()
        .flex_none()
        .min_w(px(ROW_META_TIME_MIN_W_PX))
        .text_right()
        .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(theme.sidebar_meta())
        .whitespace_nowrap()
        .child(text)
}

/// One subpixel element for `[agent, "·", time]` (avoids triple per-leaf `.ceil()` and gap stretch).
pub(crate) fn render_row_meta_pair(agent: &str, relative_time: &str) -> Div {
    let text = TrackedDisplayText::new(agent.trim().to_owned(), ROW_META_TRACKING_PX)
        .with_trailing(
            "·",
            relative_time.trim().to_owned(),
            ROW_META_PAIR_GAP_PX,
            ROW_META_PAIR_TIME_MIN_W_PX,
        );
    div()
        .min_w_0()
        .whitespace_nowrap()
        .truncate()
        .text_right()
        .child(text)
}

/// Renders the live trailing status label without the `<time>` `24px` minimum-width squeeze.
pub(crate) fn render_row_meta_status(status: RowMetaStatus<'_>, theme: &Theme) -> Div {
    let text = TrackedDisplayText::new(status.label.to_owned(), ROW_META_TRACKING_PX);
    // Cut short, "10 subagents" would name another number of them: the title gives way instead.
    div()
        .debug_selector(|| "sidebar-row-status".into())
        .flex_none()
        .whitespace_nowrap()
        .text_right()
        .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(status.tone.color(theme))
        .child(text)
}

/// Renders the trailing `.portal-session-meta` container, replacing `agent · time` when `status` is `Some`.
pub(crate) fn render_row_meta_with_status(
    pinned_meta: Option<&str>,
    relative_time: &str,
    status: Option<RowMetaStatus<'_>>,
    row_group: gpui::SharedString,
    theme: &Theme,
) -> Div {
    let meta_color = status.map_or(RowMetaTone::Muted, |s| s.tone).color(theme);
    let row_el = div()
        .flex_none()
        .when(status.is_none(), |el| el.max_w(relative(0.5)))
        .flex()
        .items_center()
        // 28e866ada7:portal-sidebar.css:1027,1048-1052: `max-width: 50%`, `gap: 0.375rem` (6px).
        .gap(px(ROW_META_GAP_PX))
        // 28e866ada7:portal-sidebar.css:9,1033-1035: body meta face with tabular numerals.
        .font_family(wings_ui::faces::body())
        .font_features(tabular_nums())
        .font_weight(Theme::weight_regular())
        .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(meta_color)
        .group_hover(row_group, |s| s.opacity(0.0));
    match resolve_trailing_meta(pinned_meta, relative_time, status) {
        TrailingMeta::Status(live) => row_el.child(render_row_meta_status(live, theme)),
        TrailingMeta::Pair(agent, time) => row_el.child(render_row_meta_pair(agent, time)),
        TrailingMeta::Agent(agent) => row_el.child(render_row_meta_agent(agent)),
        TrailingMeta::Time(time) => row_el.child(render_row_meta_time(time, theme)),
        TrailingMeta::Empty => row_el,
    }
}

#[cfg(test)]
pub(crate) fn render_row_meta(
    pinned_meta: Option<&str>,
    relative_time: &str,
    row_group: gpui::SharedString,
    theme: &Theme,
) -> Div {
    render_row_meta_with_status(pinned_meta, relative_time, None, row_group, theme)
}

/// Resolves the `.portal-project-icon` glyph (`28e866ada7:portal-agent-projects.tsx:91,309`,
/// `project-appearance.tsx:14-59`, `pixel-icons.ts:181-433`), defaulting to [`Icon::Folder`].
pub(crate) fn project_row_icon(name: Option<&str>) -> Icon {
    match name.map(str::trim).unwrap_or_default() {
        "beaker" => Icon::TestTube,
        "book" | "book-open" => Icon::BookOpen,
        "broadcast" => Icon::Radio,
        "bug" => Icon::Bug,
        "build" | "tools" | "wrench" => Icon::Tools,
        "cloud" => Icon::Cloud,
        "code" => Icon::Code,
        "dashboard" => Icon::Grid2x22,
        "database" => Icon::Database,
        "device-desktop" => Icon::Monitor,
        "device-mobile" => Icon::Smartphone,
        "flame" => Icon::Fire,
        "folder-library" => Icon::Library,
        "gift" => Icon::Gift,
        "globe" => Icon::Globe,
        "heart" => Icon::Heart,
        "home" => Icon::Home,
        "key" => Icon::Key,
        "layout" => Icon::Layout,
        "lightbulb" => Icon::Lightbulb,
        "organization" => Icon::Users,
        "package" => Icon::Package,
        "plug" => Icon::Plug,
        "repo" => Icon::Notebook,
        "rocket" => Icon::SendPlane,
        "shield" => Icon::Shield,
        "star-full" => Icon::StarFilled,
        "target" => Icon::Target,
        "telescope" => Icon::Search,
        "terminal" => Icon::Terminal,
        "zap" => Icon::Skills,
        _ => Icon::Folder,
    }
}

#[cfg(test)]
#[path = "row_meta_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "row_status_tests.rs"]
mod row_status_tests;
