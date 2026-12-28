//! Declarative desktop-plugin chrome contribution models, sanitization,
//! deterministic ordering, and native GPUI rendering helpers.
//!
//! When a contribution list is empty (or contains only rejected entries), every
//! render helper emits zero extra GPUI elements and clones zero action handlers.

use std::collections::BTreeSet;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::model::{ShellAction, ShellActionHandler, ShellState, StatusBarModel};
use crate::nav_rail::text_tooltip;
use crate::status_bar::{status_bar_items::STATUS_ITEM_ICON_SIZE, status_chip};
use crate::tab_bar::CHROME_TOGGLE_SIZE;

/// Maximum number of sanitized plugin chrome items retained per shell slot.
pub const MAX_PLUGIN_CHROME_ITEMS: usize = 32;
/// Maximum UTF-8 scalar count retained for plugin and item identifiers.
pub const MAX_PLUGIN_ID_CHARS: usize = 64;
/// Maximum UTF-8 scalar count retained for nav labels, status text, and tool labels.
pub const MAX_PLUGIN_LABEL_CHARS: usize = 48;
/// Maximum UTF-8 scalar count retained for a compact nav badge string.
pub const MAX_PLUGIN_BADGE_CHARS: usize = 8;
/// Maximum UTF-8 scalar count retained for a hover tooltip string.
pub const MAX_PLUGIN_TOOLTIP_CHARS: usize = 200;
/// Maximum UTF-8 scalar count accepted for a plugin route path.
pub const MAX_PLUGIN_ROUTE_CHARS: usize = 128;

/// Horizontal gap between plugin titlebar tools (matches `tab_bar` tool strip gap).
const PLUGIN_TITLEBAR_TOOLS_GAP: f32 = 4.0;
/// Maximum fraction of the tab bar width claimed by plugin titlebar tools so tabs stay visible.
const PLUGIN_TITLEBAR_TOOLS_MAX_WIDTH_FRACTION: f32 = 0.35;

/// Horizontal placement of a [`PluginStatusItem`] within the bottom status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginStatusSide {
    /// Leading (left-aligned) section before built-in status chips.
    Left,
    /// Trailing (right-aligned) section alongside built-in status chips.
    #[default]
    Right,
}

/// Declarative navigation entry contributed by a desktop plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginNavItem {
    /// Plugin-local stable identifier.
    pub id: String,
    /// Owning desktop plugin identifier.
    pub plugin_id: String,
    /// Display label rendered in the expanded rail and collapsed tooltip.
    pub label: String,
    /// Optional icon from `wings-icons` (defaults to [`Icon::Blocks`]).
    pub icon: Option<Icon>,
    /// Leading-slash destination route emitted via [`ShellAction::OpenPluginRoute`].
    pub route: String,
    /// Ascending sort key (ties broken by `id`, then `plugin_id`).
    pub order: i32,
    /// Optional short badge rendered in expanded rows (or as a dot while collapsed).
    pub badge: Option<String>,
}

/// Declarative status-bar readout or button contributed by a desktop plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginStatusItem {
    /// Plugin-local stable identifier.
    pub id: String,
    /// Owning desktop plugin identifier.
    pub plugin_id: String,
    /// Horizontal slot side inside the status bar.
    pub side: PluginStatusSide,
    /// Short text displayed inside the status chip.
    pub text: String,
    /// Optional hover tooltip text.
    pub tooltip: Option<String>,
    /// Optional leading 12px icon from `wings-icons`.
    pub icon: Option<Icon>,
    /// Ascending sort key (ties broken by `id`, then `plugin_id`).
    pub order: i32,
    /// When `true`, clicking emits [`ShellAction::InvokePluginStatus`].
    pub clickable: bool,
}

/// Declarative titlebar/tab-bar tool button contributed by a desktop plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginTitlebarTool {
    /// Plugin-local stable identifier.
    pub id: String,
    /// Owning desktop plugin identifier.
    pub plugin_id: String,
    /// Accessible/display label (used as tooltip fallback for icon buttons).
    pub label: String,
    /// Optional explicit hover tooltip.
    pub tooltip: Option<String>,
    /// Optional icon from `wings-icons` (renders a square chrome toggle when set).
    pub icon: Option<Icon>,
    /// Ascending sort key (ties broken by `id`, then `plugin_id`).
    pub order: i32,
    /// Highlights the button using the active chrome toggle surface when `true`.
    pub active: bool,
}

/// Stably sorts items by `(order, id, plugin_id)`.
pub fn sort_by_order_then_id<T>(items: &mut [T], key: impl Fn(&T) -> (i32, &str, &str)) {
    items.sort_by(|a, b| {
        let (ao, ai, ap) = key(a);
        let (bo, bi, bp) = key(b);
        ao.cmp(&bo)
            .then_with(|| ai.cmp(bi))
            .then_with(|| ap.cmp(bp))
    });
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

const fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn sanitize_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || is_bidi_control(ch) || ch == '/')
    {
        return None;
    }
    let clean = truncate_chars(trimmed, MAX_PLUGIN_ID_CHARS);
    (!clean.is_empty()).then_some(clean)
}

fn sanitize_text(raw: &str, max_chars: usize) -> Option<String> {
    let stripped: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() && !is_bidi_control(*ch))
        .collect();
    let bounded = truncate_chars(stripped.trim(), max_chars);
    let final_str = bounded.trim_end();
    (!final_str.is_empty()).then(|| final_str.to_owned())
}

fn has_forbidden_percent_encoding(route: &str) -> bool {
    if !route.contains('%') {
        return false;
    }
    let lower = route.to_ascii_lowercase();
    [
        "%2e%2e", "%2e.", ".%2e", "%2f", "%5c", "%00", "%0d", "%0a", "%25",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
}

/// Validates and trims a plugin route path.
///
/// Rejects any raw control character (including leading or trailing CR, LF,
/// NUL, or tab) before trimming leading and trailing ASCII spaces (`' '`).
/// Accepts non-empty leading-`/` paths up to [`MAX_PLUGIN_ROUTE_CHARS`] scalars
/// containing no `".."`, `"//"`, backslashes, `#` fragments, whitespace, or
/// percent-encoded traversal/control sequences (`%2e%2e`, `%2e.`, `.%2e`,
/// `%2f`, `%5c`, `%00`, `%0d`, `%0a`, `%25`, case-insensitive). Query strings
/// (`?`) remain allowed because `wings-app` (`overview_actions`) and unit tests
/// explicitly route values such as `/plugins/demo?tab=board`.
pub fn sanitize_plugin_route(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim_matches(' ');
    let valid = trimmed.starts_with('/')
        && trimmed.chars().count() <= MAX_PLUGIN_ROUTE_CHARS
        && !trimmed.contains("..")
        && !trimmed.contains("//")
        && !trimmed.contains(['\\', '#'])
        && !trimmed.chars().any(char::is_whitespace)
        && !has_forbidden_percent_encoding(trimmed);
    valid.then(|| trimmed.to_owned())
}

fn finalize_slot<T>(
    mut items: Vec<T>,
    sort_key: impl Fn(&T) -> (i32, &str, &str),
    dedup_key: impl Fn(&T) -> (String, String),
) -> Vec<T> {
    sort_by_order_then_id(&mut items, sort_key);
    let mut seen = BTreeSet::new();
    items.retain(|item| seen.insert(dedup_key(item)));
    items.truncate(MAX_PLUGIN_CHROME_ITEMS);
    items
}

/// Sanitizes, sorts, deduplicates by `(plugin_id, id)`, and caps plugin nav items
/// at [`MAX_PLUGIN_CHROME_ITEMS`].
pub fn sanitize_plugin_nav_items(items: &[PluginNavItem]) -> Vec<PluginNavItem> {
    if items.is_empty() {
        return Vec::new();
    }
    let clean = items
        .iter()
        .filter_map(|item| {
            Some(PluginNavItem {
                id: sanitize_id(&item.id)?,
                plugin_id: sanitize_id(&item.plugin_id)?,
                label: sanitize_text(&item.label, MAX_PLUGIN_LABEL_CHARS)?,
                icon: item.icon,
                route: sanitize_plugin_route(&item.route)?,
                order: item.order,
                badge: item
                    .badge
                    .as_deref()
                    .and_then(|b| sanitize_text(b, MAX_PLUGIN_BADGE_CHARS)),
            })
        })
        .collect();
    finalize_slot(
        clean,
        |item| (item.order, item.id.as_str(), item.plugin_id.as_str()),
        |item| (item.plugin_id.clone(), item.id.clone()),
    )
}

/// Sanitizes, sorts, deduplicates by `(plugin_id, id)`, and caps plugin status
/// items at [`MAX_PLUGIN_CHROME_ITEMS`].
pub fn sanitize_plugin_status_items(items: &[PluginStatusItem]) -> Vec<PluginStatusItem> {
    if items.is_empty() {
        return Vec::new();
    }
    let clean = items
        .iter()
        .filter_map(|item| {
            Some(PluginStatusItem {
                id: sanitize_id(&item.id)?,
                plugin_id: sanitize_id(&item.plugin_id)?,
                side: item.side,
                text: sanitize_text(&item.text, MAX_PLUGIN_LABEL_CHARS)?,
                tooltip: item
                    .tooltip
                    .as_deref()
                    .and_then(|t| sanitize_text(t, MAX_PLUGIN_TOOLTIP_CHARS)),
                icon: item.icon,
                order: item.order,
                clickable: item.clickable,
            })
        })
        .collect();
    finalize_slot(
        clean,
        |item| (item.order, item.id.as_str(), item.plugin_id.as_str()),
        |item| (item.plugin_id.clone(), item.id.clone()),
    )
}

/// Sanitizes, sorts, deduplicates by `(plugin_id, id)`, and caps plugin titlebar
/// tools at [`MAX_PLUGIN_CHROME_ITEMS`].
pub fn sanitize_plugin_titlebar_tools(items: &[PluginTitlebarTool]) -> Vec<PluginTitlebarTool> {
    if items.is_empty() {
        return Vec::new();
    }
    let clean = items
        .iter()
        .filter_map(|item| {
            Some(PluginTitlebarTool {
                id: sanitize_id(&item.id)?,
                plugin_id: sanitize_id(&item.plugin_id)?,
                label: sanitize_text(&item.label, MAX_PLUGIN_LABEL_CHARS)?,
                tooltip: item
                    .tooltip
                    .as_deref()
                    .and_then(|t| sanitize_text(t, MAX_PLUGIN_TOOLTIP_CHARS)),
                icon: item.icon,
                order: item.order,
                active: item.active,
            })
        })
        .collect();
    finalize_slot(
        clean,
        |item| (item.order, item.id.as_str(), item.plugin_id.as_str()),
        |item| (item.plugin_id.clone(), item.id.clone()),
    )
}

pub(crate) fn apply_open_plugin_route(state: &mut ShellState, route: &str) {
    if let Some(clean) = sanitize_plugin_route(route) {
        state.active_plugin_route = Some(clean);
        state.tab_menu_open = false;
        state.status_bar_menu = None;
        state.context_usage_panel = None;
        state.notifications_open = false;
    }
}

pub(crate) fn has_active_plugin_route(state: &ShellState) -> bool {
    state
        .active_plugin_route
        .as_deref()
        .and_then(sanitize_plugin_route)
        .is_some()
}

pub(crate) fn render_plugin_status_chip(
    idx: usize,
    item: &PluginStatusItem,
    chip_fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let selector = format!("portal-plugin-status-{}-{}", item.plugin_id, item.id);
    let element_id = SharedString::from(format!(
        "portal-plugin-status-{idx}-{}-{}",
        item.plugin_id, item.id
    ));
    let tip_theme = *theme;
    let tooltip = item.tooltip.clone().map(SharedString::from);

    let mut chip = status_chip(theme, chip_fg)
        .id(element_id)
        .debug_selector(move || selector.clone())
        .when_some(tooltip, |el, tip| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                text_tooltip(tip.clone(), tip_theme, cx)
            })
        })
        .when_some(item.icon, |el, kind| {
            el.child(icon(kind, STATUS_ITEM_ICON_SIZE, chip_fg))
        })
        .child(item.text.clone());

    if item.clickable {
        let handler = on_action.clone();
        let hover_bg = theme.control_hover();
        let plugin_id = item.plugin_id.clone();
        let item_id = item.id.clone();
        chip = chip
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                handler(
                    ShellAction::InvokePluginStatus {
                        plugin_id: plugin_id.clone(),
                        item_id: item_id.clone(),
                    },
                    window,
                    cx,
                );
            });
    }
    chip
}

/// Renders sanitized left and right plugin status-bar chips.
///
/// Returns `(None, Vec::new())` when `model.plugin_status_items` yields no valid
/// entries so callers emit zero extra wrapper nodes.
pub(crate) fn plugin_status_chips(
    model: &StatusBarModel,
    chip_fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
    min_width: impl Fn(&str) -> Option<f32>,
) -> Vec<(String, String, AnyElement)> {
    let chip = |(idx, item): (usize, &PluginStatusItem)| {
        let key = status_key(item);
        let el = render_plugin_status_chip(idx, item, chip_fg, theme, on_action)
            .when_some(min_width(&key), |el, w| el.min_w(wings_ui::scale::px(w)));
        (key, item.text.clone(), el.into_any_element())
    };
    in_bar_order(model).iter().enumerate().map(chip).collect()
}

/// What the plugins' chips are called in the saved order, left ones first.
pub(crate) fn plugin_status_ids(model: &StatusBarModel) -> Vec<String> {
    in_bar_order(model).iter().map(status_key).collect()
}

/// `(id, has_icon, text)` for each sanitized plugin chip, used to measure layout widths.
pub(crate) fn plugin_status_specs(model: &StatusBarModel) -> Vec<(String, bool, String)> {
    in_bar_order(model)
        .into_iter()
        .map(|item| {
            let key = status_key(&item);
            (key, item.icon.is_some(), item.text)
        })
        .collect()
}

fn in_bar_order(model: &StatusBarModel) -> Vec<PluginStatusItem> {
    let mut items = sanitize_plugin_status_items(&model.plugin_status_items);
    items.sort_by_key(|item| item.side == PluginStatusSide::Right);
    items
}

fn status_key(item: &PluginStatusItem) -> String {
    format!("{}/{}", item.plugin_id, item.id)
}

pub(crate) fn render_plugin_titlebar_tool(
    idx: usize,
    item: &PluginTitlebarTool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let handler = on_action.clone();
    let plugin_id = item.plugin_id.clone();
    let item_id = item.id.clone();
    let selector = format!("portal-plugin-tool-{}-{}", item.plugin_id, item.id);
    let element_id = SharedString::from(format!(
        "portal-plugin-tool-{idx}-{}-{}",
        item.plugin_id, item.id
    ));
    let (bg, hover_bg, fg, hover_fg) = if item.active {
        (
            theme.chrome_hover(),
            theme.chrome_hover(),
            theme.text_secondary(),
            theme.text_secondary(),
        )
    } else {
        (
            theme.chrome(),
            theme.chrome_hover(),
            theme.text_chrome(),
            theme.text_secondary(),
        )
    };
    let tooltip = match item.icon {
        Some(_) => Some(SharedString::from(
            item.tooltip.clone().unwrap_or_else(|| item.label.clone()),
        )),
        None => item.tooltip.clone().map(SharedString::from),
    };
    let tip_theme = *theme;

    let base = div()
        .id(element_id)
        .debug_selector(move || selector.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(bg)
        .text_color(fg)
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .when_some(tooltip, |el, tip| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                text_tooltip(tip.clone(), tip_theme, cx)
            })
        })
        .on_click(move |_, window, cx| {
            handler(
                ShellAction::InvokePluginTitlebarTool {
                    plugin_id: plugin_id.clone(),
                    item_id: item_id.clone(),
                },
                window,
                cx,
            );
        });

    match item.icon {
        Some(kind) => {
            base.size(px(CHROME_TOGGLE_SIZE))
                .child(icon(kind, spacing::TITLEBAR_ICON_SIZE, fg))
        }
        None => base
            .h(px(CHROME_TOGGLE_SIZE))
            .px(px(8.0))
            .font_family(wings_ui::faces::body())
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .font_weight(Theme::weight_medium())
            .whitespace_nowrap()
            .child(item.label.clone()),
    }
}

pub(crate) fn render_plugin_titlebar_tools(
    items: &[PluginTitlebarTool],
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Stateful<Div>> {
    let clean = sanitize_plugin_titlebar_tools(items);
    if clean.is_empty() {
        return Vec::new();
    }
    clean
        .iter()
        .enumerate()
        .map(|(idx, item)| render_plugin_titlebar_tool(idx, item, theme, on_action))
        .collect()
}

/// Renders sanitized plugin titlebar tools inside a bounded, shrinking container.
///
/// Returns `None` when `items` yields no valid entries so callers emit zero wrapper nodes.
pub(crate) fn plugin_titlebar_tools_group(
    items: &[PluginTitlebarTool],
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Div> {
    let tools = render_plugin_titlebar_tools(items, theme, on_action);
    (!tools.is_empty()).then(|| {
        div()
            .debug_selector(|| "portal-plugin-titlebar-tools".to_owned())
            .flex()
            .items_center()
            .gap(px(PLUGIN_TITLEBAR_TOOLS_GAP))
            .min_w_0()
            .flex_shrink(1.0)
            .max_w(relative(PLUGIN_TITLEBAR_TOOLS_MAX_WIDTH_FRACTION))
            .overflow_hidden()
            .children(tools)
    })
}

#[cfg(test)]
#[path = "plugin_contrib_tests.rs"]
mod tests;
