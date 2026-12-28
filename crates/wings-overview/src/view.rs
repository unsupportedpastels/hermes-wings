//! Top-level Portal right-hand Overview panel column view.

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, Stateful,
    StatefulInteractiveElement, Styled, Svg, Window, div, fill, point, prelude::FluentBuilder,
    size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::chat_items::ScreenTone;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{icon_button, status_dot};
use wings_ui::icon::icon;
use wings_ui::tracked_text::is_finite_bounds;
use wings_ui::window::drag_spacer;

use crate::model::{ActionHandler, OverviewAction, OverviewState, on_click_action};
use crate::more_menu::render_more_menu;
use crate::needs_you::render_needs_you_section_with_handler;
use crate::sections::{
    render_agent_section_with_handler, render_items_section_with_handler,
    render_routines_section_with_handler, render_screen_subsection,
};

/// Default logical width of the right-hand Overview panel (`380px` / `--portal-tool-panel-width`).
pub const OVERVIEW_PANEL_WIDTH_PX: f32 = spacing::PORTAL_TOOL_PANEL_WIDTH;
/// Leading icon inside the pinned `Overview` tab pill
/// (`519585b:apps/desktop/src/app/contrib/controller.tsx:278` `dashboard`,
/// mapped at `519585b:apps/desktop/src/lib/pixel-icons.ts:242` to `grid-2x2-2`).
pub const OVERVIEW_TAB_ICON: Icon = Icon::Grid2x22;
/// Leading icon size inside the pinned `Overview` tab pill (`0.8125rem` / `13px`).
pub(crate) const OVERVIEW_TAB_ICON_PX: f32 = 13.0;
/// Leading inset inside the pinned `Overview` tab pill (`12px` padding-inline +
/// `4px` `<TabKeyHint>` outer-span margin-left + `8px` inner `ml-2` = `24px`;
/// `28e866ada7:portal-shell.css:1111,1150-1156`, `tab-key-hints.tsx:15`, `tree-group.tsx:1156`).
pub(crate) const OVERVIEW_TAB_PAD_LEFT_PX: f32 = 24.0;
/// Trailing inset inside the pinned `Overview` tab pill (`0.75rem` / `12px`).
pub(crate) const OVERVIEW_TAB_PAD_RIGHT_PX: f32 = 12.0;
/// Overlaid bottom hairline thickness for the 48px header (`28e866ada7:portal-shell.css:51-60`).
pub(crate) const OVERVIEW_HEADER_HAIRLINE_PX: f32 = 1.0;
/// Outer horizontal margin around Overview cards (`--overview-outer: 0.75rem` / `12px`).
pub(crate) const OVERVIEW_OUTER_PX: f32 = 12.0;

pub(crate) fn bottom_hairline_bounds(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let h = px(OVERVIEW_HEADER_HAIRLINE_PX);
    Bounds::new(
        point(bounds.origin.x, bounds.bottom() - h),
        size(bounds.size.width, h),
    )
}

/// Returns `true` when `bounds` has finite origin, size, and far edges covering
/// at least one hairline row, and overlaps `mask` under standard `f32` comparisons
/// (matching `wings-ui` `bounds_intersect` to avoid GPUI `Pixels::cmp` `total_cmp`).
fn should_paint_bottom_hairline(bounds: Bounds<Pixels>, mask: Bounds<Pixels>) -> bool {
    if !is_finite_bounds(bounds) {
        return false;
    }
    let f = design;
    let (ax, ay, aw, ah) = (
        f(bounds.origin.x),
        f(bounds.origin.y),
        f(bounds.size.width),
        f(bounds.size.height),
    );
    let (bx, by, bw, bh) = (
        f(mask.origin.x),
        f(mask.origin.y),
        f(mask.size.width),
        f(mask.size.height),
    );
    aw > 0.0
        && ah >= OVERVIEW_HEADER_HAIRLINE_PX
        && (ax + aw).is_finite()
        && (ay + ah).is_finite()
        && bw >= 0.0
        && bh >= 0.0
        && ax < bx + bw
        && ax + aw > bx
        && ay < by + bh
        && ay + ah > by
}

/// Paints an overlaid 1px bottom hairline over `child`'s bottom pixel row with zero
/// layout inset and without absolute positioning (`28e866ada7:portal-shell.css:51-60` `::after`).
pub(crate) struct BottomHairline {
    pub(crate) child: AnyElement,
    pub(crate) color: Hsla,
}

impl Element for BottomHairline {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if should_paint_bottom_hairline(bounds, window.content_mask().bounds) {
            window.paint_quad(fill(bottom_hairline_bounds(bounds), self.color));
        }
    }
}

pub(crate) fn render_pinned_tab_icon(theme: &Theme) -> Svg {
    icon(
        OVERVIEW_TAB_ICON,
        OVERVIEW_TAB_ICON_PX,
        theme.nav_ink_active(),
    )
}

pub(crate) fn render_pinned_tab(theme: &Theme) -> Div {
    // 28e866ada7:portal-shell.css:44-60,1107-1156,1203-1223; tab-key-hints.tsx:15;
    // tree-group.tsx:1151-1159; controller.tsx:279-281: 32px pill, 24px left inset
    // (12px padding + 4px outer TabKeyHint span margin + 8px inner ml-2), 13px icon,
    // 4px icon-to-label gap (-4px + 8px), 12px right pad, 3px radius.
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .h(px(32.0))
        .pl(px(OVERVIEW_TAB_PAD_LEFT_PX))
        .pr(px(OVERVIEW_TAB_PAD_RIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.nav_fill_selected())
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.nav_ink_active())
        .whitespace_nowrap()
        .debug_selector(|| "overview-pinned-tab".to_owned())
        .child(render_pinned_tab_icon(theme))
        .child(strings::REDESIGN_AGENT_SETTINGS_OVERVIEW)
}

pub(crate) fn render_overview_top_bar(
    more_open: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    // Keep the 48px flex box borderless so its 32px pill centers at `y + 8` and
    // 28px chrome control centers at `y + 10`; `BottomHairline` overlays the 1px
    // divider on the bottom row (`28e866ada7:portal-shell.css:51-60`).
    div()
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .h(px(spacing::PORTAL_CHAT_BAR_HEIGHT))
        .px(px(8.0))
        .gap(px(4.0))
        .bg(theme.stage_fill())
        .child(render_pinned_tab(theme))
        .child(drag_spacer())
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .child(crate::more_menu::track_add_tool_trigger(
                    icon_button(
                        "overview-add-tool",
                        Icon::Plus,
                        13.0,
                        crate::more_menu::PANEL_TOOL_BUTTON_PX,
                        theme,
                    )
                    .debug_selector(|| "overview-add-tool".to_owned())
                    .on_click(on_click_action(handler, OverviewAction::AddTool)),
                ))
                .child(render_more_menu(more_open, theme, handler)),
        )
}

pub(crate) fn overview_header(
    more_open: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> BottomHairline {
    BottomHairline {
        child: render_overview_top_bar(more_open, theme, handler).into_any_element(),
        color: theme.border_divider(),
    }
}

pub(crate) fn overview_scroll_container() -> Stateful<Div> {
    // Keep `overflow_y_scroll()` on a block container wrapping the inner flex column so
    // GPUI 0.3.0 preserves vertical scroll overflow while `min_h_full()` still resolves
    // against the definite `flex_1()` height.
    div()
        .id("overview-scroll-body")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
}

/// Renders the Portal right-hand Overview panel: 48px pinned-tab header strip
/// (`Overview` tab pill + drag spacer + close button) over a scrollable stack
/// of Agent, optional `Needs you`, optional Screen, Routines, and chat-scoped
/// Items sections (`519585b:overview-pane.tsx:543-594`).
pub fn render_overview(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    overview_frame(theme)
        .child(overview_header(state.more_open, theme, &handler))
        .child(render_scroll_body(state, theme, &handler))
}

/// Renders the Overview sections without their header strip, for hosts that supply their own tabs.
pub fn render_overview_body(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    overview_frame(theme).child(render_scroll_body(state, theme, &handler))
}

/// The sections of an Overview, one under another.
pub(crate) fn overview_column() -> Div {
    // `overview-pane.css:1-24`: one top-aligned column, however short.
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .min_h_full()
        .pt(px(28.0))
        .px(px(OVERVIEW_OUTER_PX))
        .pb(px(16.0))
        .gap(px(24.0))
}

fn render_scroll_body(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    overview_scroll_container().child(
        overview_column()
            .child(render_agent_section_with_handler(
                state, theme, handler, false,
            ))
            .when_some(
                render_needs_you_section_with_handler(state, theme, handler),
                |el, needs| el.child(needs),
            )
            .when_some(
                render_screen_subsection(state, theme, handler),
                |el, screen| el.child(screen),
            )
            .child(render_routines_section_with_handler(state, theme, handler))
            .child(render_items_section_with_handler(state, theme, handler)),
    )
}

pub(crate) fn overview_frame(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .h_full()
        .min_w_0()
        .min_h_0()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .bg(theme.stage_fill())
        .text_color(theme.text_primary())
        .overflow_hidden()
        .debug_selector(|| "portal-overview".to_owned())
}

/// Resolved Portal Overview status kind (`519585b:overview-status.ts:4-11`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentStatusKind {
    Offline,
    NeedsYou,
    Working,
    Thinking,
    StillWorking,
    Background,
    Ready,
    Idle,
}

/// Classifies the agent status line following `519585b:overview-status.ts:25-33, 48-74`
/// precedence while preserving explicit `Thinking`, `Still working`, and `Background`
/// labels when `is_busy` is set.
pub(crate) fn classify_agent_status(
    label: &str,
    is_busy: bool,
    has_needs_you: bool,
) -> AgentStatusKind {
    let lower = label.trim().to_ascii_lowercase();
    if lower == "offline" || lower == "disconnected" {
        AgentStatusKind::Offline
    } else if has_needs_you
        || lower.contains("need")
        || lower.contains("wait")
        || lower.contains("attention")
    {
        AgentStatusKind::NeedsYou
    } else if lower.contains("still work") || lower.contains("still-work") {
        AgentStatusKind::StillWorking
    } else if lower.contains("background") || lower.contains("delegat") {
        AgentStatusKind::Background
    } else if lower.contains("think") {
        AgentStatusKind::Thinking
    } else if is_busy || lower.contains("work") {
        AgentStatusKind::Working
    } else if lower.contains("ready") || lower.contains("online") {
        AgentStatusKind::Ready
    } else {
        AgentStatusKind::Idle
    }
}

fn raw_ink_40(theme: &Theme) -> Hsla {
    theme.token_color("portal-raw-ink-40", colors::PORTAL_RAW_INK_40)
}

/// Renders the 6px `.portal-overview-status-dot` matching `519585b:overview-pane.css:172-210`.
pub(crate) fn render_agent_status_dot(kind: AgentStatusKind, theme: &Theme) -> Div {
    let size = spacing::PORTAL_DEVICE_DOT;
    match kind {
        AgentStatusKind::Offline => status_dot(size, theme.text_primary().opacity(0.25)),
        AgentStatusKind::NeedsYou => status_dot(size, theme.status_warning()),
        AgentStatusKind::Working => status_dot(size, theme.brand()),
        AgentStatusKind::Thinking | AgentStatusKind::Idle => status_dot(size, raw_ink_40(theme)),
        AgentStatusKind::StillWorking => status_dot(size, theme.transparent())
            .border_1()
            .border_color(theme.brand()),
        AgentStatusKind::Background => status_dot(size, theme.transparent())
            .border_1()
            .border_color(raw_ink_40(theme)),
        AgentStatusKind::Ready => status_dot(size, theme.color(colors::PORTAL_RAW_GREEN)),
    }
}

pub(crate) fn screen_dot_color(tone: Option<ScreenTone>, running: bool, theme: &Theme) -> Hsla {
    if !running {
        return theme.text_quaternary();
    }
    match tone {
        Some(ScreenTone::Human | ScreenTone::Other) => theme.status_warning(),
        _ => theme.color(colors::PORTAL_RAW_GREEN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentOverviewModel, ItemFilter, RoutineRowModel};
    use wings_protocol::chat_items::{ArtifactKind, ChatItem, ChatItemsSummary, ScreenTone};

    fn make_item(id: &str, kind: ArtifactKind, label: &str, value: &str, badge: &str) -> ChatItem {
        ChatItem {
            id: id.into(),
            kind,
            value: value.into(),
            href: value.into(),
            label: label.into(),
            badge: badge.into(),
            session_id: "chat-1".into(),
            timestamp_ms: 1_797_552_000_000,
        }
    }

    fn plain_one_item_state() -> OverviewState {
        OverviewState {
            agent: AgentOverviewModel {
                profile: "default".into(),
                display_name: "Hermes".into(),
                status_label: "Ready".into(),
                bot_mode_loaded: false,
                owner_connection_id: Some("local".into()),
                ..AgentOverviewModel::default()
            },
            active_connection_id: Some("local".into()),
            items: ChatItemsSummary {
                items: vec![make_item(
                    "c1:1",
                    ArtifactKind::Link,
                    "sample-design-note",
                    "https://docs.example.test/notes/sample-design-note",
                    "LINK",
                )],
                file_count: 0,
                web_count: 1,
            },
            ..OverviewState::default()
        }
    }

    fn plain_thirty_six_items_state() -> OverviewState {
        let mut items = Vec::with_capacity(36);
        for i in 0..6 {
            let (kind, ext, badge) = if i % 2 == 0 {
                (ArtifactKind::File, "json", "JSON")
            } else {
                (ArtifactKind::Image, "png", "PNG")
            };
            items.push(make_item(
                &format!("c1:f{i}"),
                kind,
                &format!("artifact-{i}.{ext}"),
                &format!("/srv/workspaces/out/artifact-{i}.{ext}"),
                badge,
            ));
        }
        for i in 0..30 {
            items.push(make_item(
                &format!("c1:l{i}"),
                ArtifactKind::Link,
                &format!("doc-{i}"),
                &format!("https://docs.example.test/doc-{i}"),
                "LINK",
            ));
        }
        OverviewState {
            agent: AgentOverviewModel {
                profile: "default".into(),
                display_name: "Hermes".into(),
                status_label: "Working".into(),
                is_busy: true,
                bot_mode_loaded: false,
                owner_connection_id: Some("local".into()),
                ..AgentOverviewModel::default()
            },
            active_connection_id: Some("local".into()),
            routines: vec![RoutineRowModel {
                id: "r1".into(),
                name: "Nightly summary".into(),
                schedule_label: "Daily 22:00".into(),
                enabled: true,
                last_run_label: Some("1h ago".into()),
                failed: false,
                overdue: false,
                result: None,
            }],
            items: ChatItemsSummary {
                items,
                file_count: 6,
                web_count: 30,
            },
            item_filter: ItemFilter::All,
            ..OverviewState::default()
        }
    }

    fn bot_screen_off_state() -> OverviewState {
        OverviewState {
            agent: AgentOverviewModel {
                profile: "atlas".into(),
                display_name: "Atlas".into(),
                status_label: "Ready".into(),
                bot_mode_loaded: true,
                screen_tone: Some(ScreenTone::Off),
                screen_status_label: ScreenTone::Off.caption().into(),
                screen_running: false,
                owner_connection_id: Some("local".into()),
                ..AgentOverviewModel::default()
            },
            active_connection_id: Some("local".into()),
            ..OverviewState::default()
        }
    }

    fn empty_and_failure_state() -> OverviewState {
        OverviewState {
            agent: AgentOverviewModel {
                profile: "remote".into(),
                display_name: String::new(),
                status_label: "Offline".into(),
                owner_connection_id: Some("remote-conn".into()),
                ..AgentOverviewModel::default()
            },
            active_connection_id: Some("local".into()),
            routines_failure: true,
            ..OverviewState::default()
        }
    }

    #[test]
    fn overview_renders_all_states_in_dark_and_light_themes() {
        let cases = [
            plain_one_item_state(),
            plain_thirty_six_items_state(),
            bot_screen_off_state(),
            empty_and_failure_state(),
        ];
        assert!(!cases[0].shows_screen());
        assert!(!cases[0].shows_item_filters());
        assert!(!cases[1].shows_screen());
        assert!(cases[1].shows_item_filters());
        assert!(cases[2].shows_screen());
        assert!(!cases[2].agent.screen_running);
        assert!(!cases[3].shows_add_routine());
        assert!(cases[3].items.items.is_empty());

        for theme in [Theme::dark(), Theme::light()] {
            assert_eq!(theme.stage(), theme.overview_background());
            for state in &cases {
                let mut root = render_overview(state, &theme, |_, _, _| {});
                assert_eq!(root.style().background, Some(theme.stage().into()));
                assert_eq!(root.style().text.color, Some(theme.text_primary()));
                let _any = root.into_any_element();
            }
        }
        assert_eq!(OVERVIEW_PANEL_WIDTH_PX, 380.0);
        assert_eq!(crate::sections::SCREEN_PREVIEW_HEIGHT_PX, 207.5);
    }

    #[test]
    fn gated_subsections_follow_visibility_gates() {
        use crate::sections::{
            render_add_routine_button, render_agent_section, render_item_filters,
            render_items_section, render_routines_section, render_screen_subsection,
        };

        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let closed = empty_and_failure_state();
        let dark = Theme::dark();
        assert!(render_screen_subsection(&closed, &dark, &handler).is_none());
        assert!(render_add_routine_button(&closed, &dark, &handler).is_none());
        assert!(render_item_filters(&closed, &dark, &handler).is_none());

        let one = plain_one_item_state();
        assert!(render_screen_subsection(&one, &dark, &handler).is_none());
        assert!(render_add_routine_button(&one, &dark, &handler).is_some());
        assert!(render_item_filters(&one, &dark, &handler).is_none());

        let _ = render_agent_section(&one, &dark, |_, _, _| {}).into_any_element();
        let _ = render_routines_section(&one, &dark, |_, _, _| {}).into_any_element();
        let _ = render_items_section(&one, &dark, |_, _, _| {}).into_any_element();

        let mut open = plain_thirty_six_items_state();
        open.agent.bot_mode_loaded = true;
        open.agent.screen_tone = Some(ScreenTone::Live);
        open.agent.screen_running = true;
        open.agent.screen_status_label = "Watching".into();
        open.item_filter = ItemFilter::Files;
        open.routines.push(RoutineRowModel {
            id: "r2".into(),
            name: "Sync".into(),
            schedule_label: "Hourly".into(),
            enabled: false,
            last_run_label: None,
            failed: true,
            overdue: false,
            result: None,
        });
        let light = Theme::light();
        assert!(render_screen_subsection(&open, &light, &handler).is_some());
        assert!(render_add_routine_button(&open, &light, &handler).is_some());
        assert!(render_item_filters(&open, &light, &handler).is_some());
        let _ = render_overview(&open, &light, |_, _, _| {}).into_any_element();

        open.agent.screen_tone = Some(ScreenTone::Missing);
        open.agent.screen_running = false;
        open.item_filter = ItemFilter::Links;
        let _ = render_overview(&open, &dark, |_, _, _| {}).into_any_element();
    }

    #[test]
    fn overview_pinned_tab_uses_grid_icon_and_shared_mono_font() {
        use gpui::AssetSource;
        use wings_ui::assets::{WingsAssets, icon_path};
        use wings_ui::theme::FONT_MONO;

        assert_eq!(OVERVIEW_TAB_ICON, Icon::Grid2x22);
        assert_eq!(OVERVIEW_TAB_ICON.name(), "grid-2x2-2");
        assert_eq!(OVERVIEW_TAB_ICON_PX, 13.0);
        let asset_path = icon_path(OVERVIEW_TAB_ICON);
        assert_eq!(asset_path.as_ref(), "icons/grid-2x2-2.svg");
        let loaded = WingsAssets::new()
            .load(asset_path.as_ref())
            .expect("asset load succeeds")
            .expect("grid-2x2-2 icon asset resolves");
        assert_eq!(loaded.as_ref(), Icon::Grid2x22.svg_bytes());
        assert_eq!(FONT_MONO, "JetBrains Mono");

        for theme in [Theme::dark(), Theme::light()] {
            let mut glyph = render_pinned_tab_icon(&theme);
            assert_eq!(glyph.style().size.width, Some(px(13.0).into()));
            assert_eq!(glyph.style().size.height, Some(px(13.0).into()));
            assert_eq!(glyph.style().text.color, Some(theme.nav_ink_active()));
            let _ = glyph.into_any_element();

            let mut pill = render_pinned_tab(&theme);
            assert_eq!(pill.style().size.height, Some(px(32.0).into()));
            assert_eq!(pill.style().padding.left, Some(px(24.0).into()));
            assert_eq!(pill.style().padding.right, Some(px(12.0).into()));
            assert_eq!(pill.style().gap.width, Some(px(4.0).into()));
            assert_eq!(
                pill.style().background,
                Some(theme.nav_fill_selected().into())
            );
            assert_eq!(pill.style().text.color, Some(theme.nav_ink_active()));
            let _ = pill.into_any_element();
        }
    }

    #[test]
    fn overview_renders_with_needs_you_in_dark_and_light_themes() {
        use crate::model::NeedsYouItem;
        use crate::needs_you::render_needs_you_section;

        let empty = plain_one_item_state();
        assert!(!empty.shows_needs_you());

        let approval = NeedsYouItem {
            id: "apr_rich_001".into(),
            kind: "approval".into(),
            title: "Run synthetic workspace unit tests to verify filter changes.".into(),
            subtitle: Some("cargo test --workspace".into()),
            session_id: "chat-rich".into(),
        };
        let with_needs = OverviewState {
            needs_you: vec![approval.clone()],
            ..plain_one_item_state()
        };
        let with_needs_and_screen = OverviewState {
            needs_you: vec![approval],
            ..bot_screen_off_state()
        };
        assert!(with_needs.shows_needs_you());
        assert!(with_needs_and_screen.shows_needs_you());
        assert!(with_needs_and_screen.shows_screen());

        for theme in [Theme::dark(), Theme::light()] {
            assert!(render_needs_you_section(&empty, &theme, |_, _, _| {}).is_none());
            assert!(render_needs_you_section(&with_needs, &theme, |_, _, _| {}).is_some());
            let _ = render_overview(&with_needs, &theme, |_, _, _| {}).into_any_element();
            let _ =
                render_overview(&with_needs_and_screen, &theme, |_, _, _| {}).into_any_element();
        }
    }

    #[test]
    fn overview_top_bar_uses_overlaid_bottom_hairline_without_border_inset() {
        assert_eq!(OVERVIEW_TAB_PAD_LEFT_PX, 24.0);
        assert_eq!(OVERVIEW_TAB_PAD_RIGHT_PX, 12.0);
        assert_eq!(OVERVIEW_HEADER_HAIRLINE_PX, 1.0);

        let bar_bounds = Bounds::new(point(px(1053.0), px(7.0)), size(px(380.0), px(48.0)));
        assert_eq!(
            bottom_hairline_bounds(bar_bounds),
            Bounds::new(point(px(1053.0), px(54.0)), size(px(380.0), px(1.0)))
        );

        let view_src = include_str!("view.rs");
        let prod_end = view_src.find("#[cfg(test)]").expect("test module");
        let prod = &view_src[..prod_end];
        assert!(!prod.contains(".border_b_1()"));
        assert!(!prod.contains(".absolute()"));

        for theme in [Theme::dark(), Theme::light()] {
            let handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut bar = render_overview_top_bar(false, &theme, &handler);
            assert_eq!(bar.style().size.height, Some(px(48.0).into()));
            assert_eq!(bar.style().border_widths.bottom, None);
            assert_eq!(bar.style().background, Some(theme.stage().into()));
            assert_eq!(bar.style().padding.left, Some(px(8.0).into()));
            assert_eq!(bar.style().padding.right, Some(px(8.0).into()));
            // The tool and three-dot buttons each hold a handler clone.
            assert_eq!(Rc::strong_count(&handler), 3);

            let wrapped = BottomHairline {
                child: bar.into_any_element(),
                color: theme.border_divider(),
            };
            assert_eq!(wrapped.color, theme.border_divider());
            let _ = wrapped.into_any_element();
        }
    }

    #[test]
    fn bottom_hairline_rejects_non_finite_origin_size_and_mask() {
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let mask = rect(0.0, 0.0, 1440.0, 900.0);
        assert!(should_paint_bottom_hairline(
            rect(1053.0, 7.0, 380.0, 48.0),
            mask
        ));
        assert!(should_paint_bottom_hairline(
            rect(-10.0, 0.0, 20.0, OVERVIEW_HEADER_HAIRLINE_PX),
            mask
        ));
        for bad in [
            rect(f32::NAN, 0.0, 100.0, 48.0),
            rect(-f32::NAN, 0.0, 100.0, 48.0),
            rect(0.0, f32::NAN, 100.0, 48.0),
            rect(f32::INFINITY, 0.0, 100.0, 48.0),
            rect(f32::NEG_INFINITY, 0.0, 100.0, 48.0),
            rect(0.0, f32::INFINITY, 100.0, 48.0),
            rect(0.0, f32::NEG_INFINITY, 100.0, 48.0),
            rect(0.0, 0.0, f32::NAN, 48.0),
            rect(0.0, 0.0, 100.0, f32::NAN),
            rect(0.0, 0.0, f32::INFINITY, 48.0),
            rect(0.0, 0.0, 100.0, f32::INFINITY),
            rect(0.0, 0.0, 0.0, 48.0),
            rect(0.0, 0.0, -10.0, 48.0),
            rect(0.0, 0.0, 100.0, OVERVIEW_HEADER_HAIRLINE_PX - 0.25),
            rect(0.0, 0.0, 100.0, -1.0),
            rect(f32::MAX, 0.0, f32::MAX, 48.0),
            rect(0.0, f32::MAX, 100.0, 1e38),
            rect(1440.0, 0.0, 100.0, 48.0),
            rect(0.0, 900.0, 100.0, 48.0),
        ] {
            assert!(!should_paint_bottom_hairline(bad, mask));
        }
        let valid = rect(10.0, 10.0, 100.0, 48.0);
        for bad_mask in [
            rect(0.0, 0.0, f32::NAN, f32::NAN),
            rect(-f32::NAN, -f32::NAN, 100.0, 100.0),
            rect(f32::NEG_INFINITY, 0.0, f32::INFINITY, 100.0),
            rect(100.0, 100.0, -200.0, -200.0),
        ] {
            assert!(!should_paint_bottom_hairline(valid, bad_mask));
        }
    }

    #[test]
    fn overview_scroll_container_is_block_layout() {
        use gpui::{Display, Overflow, Refineable, Style, relative};
        let mut sc = overview_scroll_container();
        let mut s = Style::default();
        s.refine(sc.style());
        assert_eq!(
            (s.display, s.overflow.y),
            (Display::Block, Overflow::Scroll)
        );
        assert_eq!((s.flex_grow, s.flex_shrink), (1.0, 1.0));
        assert_eq!(s.min_size.height, px(0.0).into());
        assert_eq!(s.size.width, relative(1.0).into());
    }
}
