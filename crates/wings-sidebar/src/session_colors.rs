//! Per-session color overrides, `ContextSubmenu`, and `SessionColorSwatches` UI
//! matching Desktop `session-color.ts`, `profile-color.ts:47-50`, `color-swatches.tsx`,
//! `session-actions-menu.tsx:247-262,847-855`, and `portal-live-mark.tsx:66-98`.

use std::collections::HashMap;
use wings_ui::scale::px;

use gpui::{
    AnyElement, BoxShadow, Div, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder,
};
use std::rc::Rc;

use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{dot, icon};
use wings_ui::menu::menu_surface;

use crate::model::{
    ChatRowModel, SidebarAction, SidebarActionHandler, SidebarState, StatusIndicatorKind,
    on_click_action, parse_project_color,
};
use crate::subagent_popover::visit_sidebar_rows;

/// Desktop persistence key for per-session color overrides (`session-color.ts:15`).
pub const SESSION_COLORS_PREF_KEY: &str = "hermes.desktop.sessionColors";
/// Maximum number of session color overrides retained in memory or persisted.
pub const MAX_SESSION_COLORS: usize = 256;
/// Maximum UTF-8 byte length accepted for a session color map key.
pub const MAX_SESSION_COLOR_KEY_BYTES: usize = 128;
/// Number of swatch columns matching `grid-cols-6` (`color-swatches.tsx:24`).
pub const SWATCH_COLUMNS: usize = 6;
/// Diameter of each circular swatch matching `size-5` (`color-swatches.tsx:28`).
pub const SWATCH_SIZE_PX: f32 = 20.0;
/// Gap between swatches matching `gap-1.5` (`color-swatches.tsx:24`).
pub const SWATCH_GAP_PX: f32 = 6.0;
/// Inner padding of the swatch submenu matching `p-2` (`session-actions-menu.tsx:852`).
pub const SWATCH_MENU_PADDING_PX: f32 = 8.0;
/// Top margin above the clear row matching `mt-2` (`color-swatches.tsx:41`).
pub const SWATCH_CLEAR_MT_PX: f32 = 8.0;
/// Icon size for the clear row matching `0.75rem` (`color-swatches.tsx:45`).
pub const SWATCH_CLEAR_ICON_PX: f32 = 12.0;
/// Outer ring spread radius around the `2px` elevated gap (`color-swatches.tsx:33`).
pub const SWATCH_RING_SPREAD_PX: f32 = 1.5;

/// Active submenu opened beside the session row context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContextSubmenu {
    MoveToProject,
    Appearance,
}

/// Curated 12-hue session color palette matching Desktop `PROFILE_SWATCHES`
/// (`profile-color.ts:47-50`: 12 hues at 30-degree steps, 68% saturation, 58% lightness).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionColor {
    Red,
    Orange,
    Yellow,
    Lime,
    Green,
    Emerald,
    Cyan,
    Sky,
    Blue,
    Violet,
    Purple,
    Pink,
}

impl SessionColor {
    /// All twelve curated swatches in Desktop's exact `PROFILE_SWATCHES` order.
    pub const ALL: [Self; 12] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Lime,
        Self::Green,
        Self::Emerald,
        Self::Cyan,
        Self::Sky,
        Self::Blue,
        Self::Violet,
        Self::Purple,
        Self::Pink,
    ];

    /// Exact CSS `hsl(...)` string persisted in `hermes.desktop.sessionColors`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Red => "hsl(0 68% 58%)",
            Self::Orange => "hsl(30 68% 58%)",
            Self::Yellow => "hsl(60 68% 58%)",
            Self::Lime => "hsl(90 68% 58%)",
            Self::Green => "hsl(120 68% 58%)",
            Self::Emerald => "hsl(150 68% 58%)",
            Self::Cyan => "hsl(180 68% 58%)",
            Self::Sky => "hsl(210 68% 58%)",
            Self::Blue => "hsl(240 68% 58%)",
            Self::Violet => "hsl(270 68% 58%)",
            Self::Purple => "hsl(300 68% 58%)",
            Self::Pink => "hsl(330 68% 58%)",
        }
    }

    /// Stable lowercase identifier for element IDs and debug selectors.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Lime => "lime",
            Self::Green => "green",
            Self::Emerald => "emerald",
            Self::Cyan => "cyan",
            Self::Sky => "sky",
            Self::Blue => "blue",
            Self::Violet => "violet",
            Self::Purple => "purple",
            Self::Pink => "pink",
        }
    }

    /// Static element identifier and debug selector for this swatch button.
    pub const fn element_id(self) -> &'static str {
        match self {
            Self::Red => "sidebar-ctx-color-red",
            Self::Orange => "sidebar-ctx-color-orange",
            Self::Yellow => "sidebar-ctx-color-yellow",
            Self::Lime => "sidebar-ctx-color-lime",
            Self::Green => "sidebar-ctx-color-green",
            Self::Emerald => "sidebar-ctx-color-emerald",
            Self::Cyan => "sidebar-ctx-color-cyan",
            Self::Sky => "sidebar-ctx-color-sky",
            Self::Blue => "sidebar-ctx-color-blue",
            Self::Violet => "sidebar-ctx-color-violet",
            Self::Purple => "sidebar-ctx-color-purple",
            Self::Pink => "sidebar-ctx-color-pink",
        }
    }

    /// Parses a persisted `PROFILE_SWATCHES` string; unknown values return `None`.
    pub fn from_id(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        Self::ALL
            .into_iter()
            .find(|c| c.as_str().eq_ignore_ascii_case(trimmed))
    }

    /// Resolves this swatch to an opaque [`Hsla`] via `parse_project_color`,
    /// falling back to `theme.text_secondary()` (matching `project_row_icon_color`).
    pub fn resolve(self, theme: &Theme) -> Hsla {
        parse_project_color(self.as_str()).unwrap_or_else(|| theme.text_secondary())
    }
}

/// Returns `true` when `raw` is a bounded, trimmed, non-empty, control-char-free key.
pub fn is_valid_session_color_key(raw: &str) -> bool {
    !raw.is_empty()
        && raw.trim() == raw
        && raw.len() <= MAX_SESSION_COLOR_KEY_BYTES
        && !raw.chars().any(char::is_control)
}

/// Returns the durable lineage root ID for `row`, falling back to `row.id`
/// (`sessionPinId` in `session-actions-menu.tsx:251`).
pub fn durable_session_id(row: &ChatRowModel) -> &str {
    row.lineage_root_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(row.id.as_str())
}

/// Resolves the durable session ID for `session_id` within `state` (or returns `session_id`).
pub fn resolve_durable_session_id(state: &SidebarState, session_id: &str) -> String {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut found: Option<String> = None;
    visit_sidebar_rows(state, |row| {
        if found.is_none() && (row.id == trimmed || row.matches_stored_id(trimmed)) {
            found = Some(durable_session_id(row).to_owned());
        }
    });
    found.unwrap_or_else(|| trimmed.to_owned())
}

/// Looks up the active color override for `row` (durable lineage key first, then live ID).
pub fn session_color_for_row(
    colors: &HashMap<String, SessionColor>,
    row: &ChatRowModel,
) -> Option<SessionColor> {
    if colors.is_empty() {
        return None;
    }
    colors
        .get(durable_session_id(row))
        .or_else(|| colors.get(&row.id))
        .copied()
}

/// Looks up the active color override for `session_id` inside `state`.
pub fn session_color_for_id(state: &SidebarState, session_id: &str) -> Option<SessionColor> {
    if state.session_colors.is_empty() {
        return None;
    }
    let trimmed = session_id.trim();
    let durable = resolve_durable_session_id(state, trimmed);
    state
        .session_colors
        .get(&durable)
        .or_else(|| state.session_colors.get(trimmed))
        .copied()
}

/// Returns `color` only when the row is idle (`StatusIndicatorKind::None`), so live,
/// unread, and draft indicators always retain the leading mark (`portal-live-mark.tsx:69-81`).
pub(crate) const fn effective_row_mark_color(
    indicator_kind: StatusIndicatorKind,
    color: Option<SessionColor>,
) -> Option<SessionColor> {
    match indicator_kind {
        StatusIndicatorKind::None => color,
        _ => None,
    }
}

/// Merges `current` in-memory overrides and one `(durable, raw_id, updated)` edit into `base`,
/// bounding insertions by [`MAX_SESSION_COLORS`] and removing any stale `raw_id` alias.
pub fn merge_session_colors(
    base: &mut HashMap<String, SessionColor>,
    current: &HashMap<String, SessionColor>,
    durable: &str,
    raw_id: &str,
    updated: Option<SessionColor>,
) {
    for (k, &v) in current {
        if is_valid_session_color_key(k)
            && (base.contains_key(k) || base.len() < MAX_SESSION_COLORS)
        {
            base.insert(k.clone(), v);
        }
    }
    if durable != raw_id {
        base.remove(raw_id);
    }
    match updated {
        Some(c)
            if is_valid_session_color_key(durable)
                && (base.contains_key(durable) || base.len() < MAX_SESSION_COLORS) =>
        {
            base.insert(durable.to_owned(), c);
        }
        None => {
            base.remove(durable);
        }
        _ => {}
    }
}

/// Applies [`SidebarAction::SetSessionColor`] onto `state` and dismisses open menus.
pub(crate) fn apply_set_session_color(
    state: &mut SidebarState,
    session_id: &str,
    color: Option<SessionColor>,
) -> bool {
    let dismissed = state.dismiss_menus();
    let trimmed = session_id.trim();
    if !is_valid_session_color_key(trimmed) {
        return dismissed;
    }
    let durable = resolve_durable_session_id(state, trimmed);
    if !is_valid_session_color_key(&durable) {
        return dismissed;
    }
    let changed = match color {
        Some(c) => {
            let exists = state.session_colors.contains_key(&durable)
                || (durable != trimmed && state.session_colors.contains_key(trimmed));
            if !exists && state.session_colors.len() >= MAX_SESSION_COLORS {
                false
            } else {
                let mut diff = state.session_colors.insert(durable.clone(), c) != Some(c);
                if durable != trimmed {
                    diff |= state.session_colors.remove(trimmed).is_some();
                }
                diff
            }
        }
        None => {
            let mut diff = state.session_colors.remove(&durable).is_some();
            if durable != trimmed {
                diff |= state.session_colors.remove(trimmed).is_some();
            }
            diff
        }
    };
    changed | dismissed
}

/// Renders the compact `5px` tinted leading dot for an idle colored session row.
pub(crate) fn render_session_color_dot(color: SessionColor, theme: &Theme) -> AnyElement {
    let key = color.key();
    let d = spacing::PORTAL_SIDEBAR_DOT;
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(d))
        .debug_selector(move || format!("session-color-dot-{key}"))
        .child(dot(d, color.resolve(theme)))
        .into_any_element()
}

/// Renders one circular swatch button (`color-swatches.tsx:26-37`).
pub(crate) fn render_swatch_button(
    session_id: &str,
    swatch: SessionColor,
    selected: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let fill = swatch.resolve(theme);
    let ring_gap = theme.elevated();
    let id = swatch.element_id();
    div()
        .id(SharedString::new_static(id))
        .flex_none()
        .size(px(SWATCH_SIZE_PX))
        .rounded_full()
        .bg(fill)
        .cursor_pointer()
        .debug_selector(move || id.to_owned())
        .when(selected, |el| {
            el.border_2().border_color(ring_gap).shadow(vec![BoxShadow {
                color: fill,
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(SWATCH_RING_SPREAD_PX),
                inset: false,
            }])
        })
        .when(!selected, |el| {
            el.hover(move |s| s.border_2().border_color(ring_gap))
        })
        .on_click(on_click_action(
            handler,
            SidebarAction::SetSessionColor {
                session_id: session_id.to_owned(),
                color: Some(swatch),
            },
        ))
}

/// Renders the compact `Appearance` (`SessionColorSwatches`) submenu surface
/// (`session-actions-menu.tsx:852-854`, `color-swatches.tsx:14-50`).
pub(crate) fn render_appearance_submenu(
    session_id: &str,
    selected: Option<SessionColor>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let sub_id = "sidebar-ctx-appearance-submenu";
    let hover_bg = theme.control_hover();
    let mut grid = div().flex().flex_col().gap(px(SWATCH_GAP_PX));
    for chunk in SessionColor::ALL.chunks(SWATCH_COLUMNS) {
        let mut row = div().flex().flex_row().gap(px(SWATCH_GAP_PX));
        for &swatch in chunk {
            let btn =
                render_swatch_button(session_id, swatch, selected == Some(swatch), theme, handler);
            let h = Rc::clone(handler);
            let sid = session_id.to_owned();
            row = row.child(
                wings_ui::menu_nav::item(
                    sub_id,
                    format!("{swatch:?}"),
                    hover_bg,
                    move |w, cx| {
                        h(
                            SidebarAction::SetSessionColor {
                                session_id: sid.clone(),
                                color: Some(swatch),
                            },
                            w,
                            cx,
                        )
                    },
                    btn,
                )
                .compact(),
            );
        }
        grid = grid.child(row);
    }

    let hover_fg = theme.text_primary();
    let clear_fg = theme.text_tertiary();
    // Matches `color-swatches.tsx:19` (`circle-slash` -> `pixel-icons.ts:223` `cancel`).
    let clear_btn = div()
        .id("sidebar-ctx-color-clear")
        .mt(px(SWATCH_CLEAR_MT_PX))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(SWATCH_GAP_PX))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(clear_fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .debug_selector(|| "sidebar-ctx-color-clear".to_owned())
        .on_click(on_click_action(
            handler,
            SidebarAction::SetSessionColor {
                session_id: session_id.to_owned(),
                color: None,
            },
        ))
        .child(icon(Icon::Cancel, SWATCH_CLEAR_ICON_PX, clear_fg))
        .child(SharedString::new_static(strings::SIDEBAR_PROJECTS_NO_COLOR));

    let clear_h = Rc::clone(handler);
    let clear_sid = session_id.to_owned();
    let clear_wrapped = wings_ui::menu_nav::item(
        sub_id,
        strings::SIDEBAR_PROJECTS_NO_COLOR,
        hover_bg,
        move |w, cx| {
            clear_h(
                SidebarAction::SetSessionColor {
                    session_id: clear_sid.clone(),
                    color: None,
                },
                w,
                cx,
            )
        },
        clear_btn,
    );
    let surface = menu_surface(theme)
        .min_w(px(0.0))
        .p(px(SWATCH_MENU_PADDING_PX))
        .debug_selector(|| "sidebar-ctx-appearance-submenu".to_owned())
        .child(grid)
        .child(clear_wrapped);
    surface.child(wings_ui::menu_nav::submenu_marker(
        sub_id,
        wings_ui::menu_nav::weak_action(handler, SidebarAction::SetContextSubmenu(None)),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::rc::Rc;

    use gpui::{CursorStyle, IntoElement, point};

    use super::*;
    use crate::model::{
        AgentCardModel, BranchClusterModel, ProjectRowModel, SessionDotState, SidebarContextMenu,
    };
    use crate::rows::render_pinned_row;
    use crate::view::render_sidebar_with_handler;

    #[test]
    fn palette_matches_desktop_profile_swatches_and_rejects_unknown_ids() {
        assert_eq!(SessionColor::ALL.len(), 12);
        let mut keys = HashSet::new();
        let mut ids = HashSet::new();
        for (idx, color) in SessionColor::ALL.into_iter().enumerate() {
            let expected = format!("hsl({} 68% 58%)", idx * 30);
            assert_eq!(color.as_str(), expected);
            assert_eq!(SessionColor::from_id(&expected), Some(color));
            assert_eq!(
                SessionColor::from_id(&format!("  {}  ", expected.to_ascii_uppercase())),
                Some(color)
            );
            assert!(keys.insert(color.key()));
            assert!(ids.insert(color.element_id()));
            assert!(color.element_id().starts_with("sidebar-ctx-color-"));
        }
        let hex_like = format!("{}ff0000", '#');
        for bad in [
            "",
            "   ",
            "red",
            "unknown",
            "hsl(15 68% 58%)",
            "hsl(0 68% 58%) extra",
            "hsl(360 68% 58%)",
            "rgb(255 0 0)",
            hex_like.as_str(),
        ] {
            assert_eq!(SessionColor::from_id(bad), None, "bad={bad:?}");
        }
        for theme in [Theme::dark(), Theme::light()] {
            let resolved: Vec<Hsla> = SessionColor::ALL
                .into_iter()
                .map(|c| c.resolve(&theme))
                .collect();
            for (i, a) in resolved.iter().enumerate() {
                assert_eq!(a.a, 1.0);
                for b in &resolved[i + 1..] {
                    assert_ne!(a, b);
                }
            }
        }
    }

    #[test]
    fn set_session_color_sets_clears_dismisses_uses_lineage_and_caps() {
        let mut state = SidebarState::default();
        let rotated = ChatRowModel {
            id: "compressed".into(),
            lineage_root_id: Some("root".into()),
            ..ChatRowModel::default()
        };
        state.pinned.push(rotated.clone());

        state.context_menu = Some(SidebarContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            archived: false,
            anchor: point(px(4.0), px(8.0)),
        });
        state.active_submenu = Some(ContextSubmenu::Appearance);
        assert!(state.apply(SidebarAction::SetSessionColor {
            session_id: "s-1".into(),
            color: Some(SessionColor::Blue),
        }));
        assert_eq!(state.session_colors.get("s-1"), Some(&SessionColor::Blue));
        assert!(state.context_menu.is_none() && state.active_submenu.is_none());

        // Setting the same color again with menus closed reports unchanged.
        assert!(!state.apply(SidebarAction::SetSessionColor {
            session_id: "s-1".into(),
            color: Some(SessionColor::Blue),
        }));

        // Setting via rotated tip writes under durable lineage root and removes stale live key.
        state
            .session_colors
            .insert("compressed".into(), SessionColor::Red);
        assert!(state.apply(SidebarAction::SetSessionColor {
            session_id: "compressed".into(),
            color: Some(SessionColor::Green),
        }));
        assert_eq!(state.session_colors.get("root"), Some(&SessionColor::Green));
        assert!(!state.session_colors.contains_key("compressed"));
        assert_eq!(
            session_color_for_row(&state.session_colors, &rotated),
            Some(SessionColor::Green)
        );
        assert_eq!(
            session_color_for_id(&state, "compressed"),
            Some(SessionColor::Green)
        );

        // Clearing removes the entry (and returns false when already absent).
        assert!(state.apply(SidebarAction::SetSessionColor {
            session_id: "compressed".into(),
            color: None,
        }));
        assert!(!state.session_colors.contains_key("root"));
        assert!(!state.apply(SidebarAction::SetSessionColor {
            session_id: "compressed".into(),
            color: None,
        }));

        // Invalid keys are rejected while still dismissing an open menu.
        let too_long = "a".repeat(MAX_SESSION_COLOR_KEY_BYTES + 1);
        for bad in ["", "   ", "bad\nid", "bad\0id", too_long.as_str()] {
            state.context_menu = Some(SidebarContextMenu {
                session_id: "s-1".into(),
                pinned: false,
                archived: false,
                anchor: point(px(0.0), px(0.0)),
            });
            assert!(state.apply(SidebarAction::SetSessionColor {
                session_id: bad.into(),
                color: Some(SessionColor::Pink),
            }));
            assert!(state.context_menu.is_none());
            assert!(!state.session_colors.contains_key(bad.trim()));
        }

        // Cap blocks new inserts once full while allowing updates and removals.
        state.session_colors.clear();
        for i in 0..MAX_SESSION_COLORS {
            state
                .session_colors
                .insert(format!("k-{i}"), SessionColor::Red);
        }
        assert!(!state.apply(SidebarAction::SetSessionColor {
            session_id: "overflow".into(),
            color: Some(SessionColor::Cyan),
        }));
        assert!(!state.session_colors.contains_key("overflow"));
        assert!(state.apply(SidebarAction::SetSessionColor {
            session_id: "k-0".into(),
            color: Some(SessionColor::Cyan),
        }));
        assert_eq!(state.session_colors.get("k-0"), Some(&SessionColor::Cyan));
        assert!(state.apply(SidebarAction::SetSessionColor {
            session_id: "k-0".into(),
            color: None,
        }));
        assert_eq!(state.session_colors.len(), MAX_SESSION_COLORS - 1);

        let mut persisted = HashMap::from([
            ("old".into(), SessionColor::Yellow),
            ("tip".into(), SessionColor::Red),
        ]);
        let current = HashMap::from([("new".into(), SessionColor::Blue)]);
        merge_session_colors(
            &mut persisted,
            &current,
            "root",
            "tip",
            Some(SessionColor::Pink),
        );
        assert_eq!(persisted.get("old"), Some(&SessionColor::Yellow));
        assert_eq!(persisted.get("new"), Some(&SessionColor::Blue));
        assert_eq!(persisted.get("root"), Some(&SessionColor::Pink));
        assert!(!persisted.contains_key("tip"));
        merge_session_colors(&mut persisted, &HashMap::new(), "root", "tip", None);
        assert!(!persisted.contains_key("root"));
    }

    #[test]
    fn row_mark_color_yields_to_live_states_and_submenu_renders_ring() {
        assert_eq!(
            effective_row_mark_color(StatusIndicatorKind::None, Some(SessionColor::Orange)),
            Some(SessionColor::Orange)
        );
        for live in [
            StatusIndicatorKind::Spinner,
            StatusIndicatorKind::NeedsInputDot,
            StatusIndicatorKind::UnreadDot,
            StatusIndicatorKind::BackgroundGlyph,
            StatusIndicatorKind::DraftDot,
        ] {
            assert_eq!(
                effective_row_mark_color(live, Some(SessionColor::Red)),
                None
            );
        }
        assert_eq!(strings::SIDEBAR_PROJECTS_NO_COLOR, "No color");

        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            let mut sub =
                render_appearance_submenu("s-1", Some(SessionColor::Violet), &theme, &handler);
            assert_eq!(sub.style().min_size.width, Some(px(0.0).into()));
            assert_eq!(
                sub.style().padding.left,
                Some(px(SWATCH_MENU_PADDING_PX).into())
            );
            let _ = sub.into_any_element();

            let mut active =
                render_swatch_button("s-1", SessionColor::Violet, true, &theme, &handler);
            assert_eq!(active.style().size.width, Some(px(SWATCH_SIZE_PX).into()));
            assert_eq!(active.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(active.style().border_color, Some(theme.elevated()));
            assert!(active.style().box_shadow.is_some());
            let _ = active.into_any_element();

            let mut idle =
                render_swatch_button("s-1", SessionColor::Violet, false, &theme, &handler);
            assert_eq!(idle.style().border_color, None);
            assert!(idle.style().box_shadow.is_none());
            let _ = idle.into_any_element();

            let _ = render_session_color_dot(SessionColor::Emerald, &theme);
            let idle_row = ChatRowModel {
                id: "s-idle".into(),
                dot_state: SessionDotState::Idle,
                ..ChatRowModel::default()
            };
            let _ = render_pinned_row(
                &idle_row,
                0,
                0,
                false,
                Some(SessionColor::Yellow),
                &theme,
                &handler,
            )
            .into_any_element();

            let mut state = SidebarState {
                agents: vec![AgentCardModel {
                    profile: "default".into(),
                    display_name: "Hermes".into(),
                    selected: true,
                    ..AgentCardModel::default()
                }],
                selected_agent: Some("default".into()),
                pinned: vec![idle_row.clone()],
                projects: vec![ProjectRowModel {
                    id: "p-1".into(),
                    name: "Alpha".into(),
                    expanded: true,
                    sessions: vec![ChatRowModel {
                        id: "s-proj".into(),
                        ..ChatRowModel::default()
                    }],
                    ..ProjectRowModel::default()
                }],
                clusters: vec![BranchClusterModel::leaf(ChatRowModel {
                    id: "s-clu".into(),
                    ..ChatRowModel::default()
                })],
                ..SidebarState::default()
            };
            state
                .session_colors
                .insert("s-idle".into(), SessionColor::Red);
            state
                .session_colors
                .insert("s-proj".into(), SessionColor::Blue);
            state
                .session_colors
                .insert("s-clu".into(), SessionColor::Green);
            let _ = render_sidebar_with_handler(&state, &theme, &handler).into_any_element();
        }
    }
}
