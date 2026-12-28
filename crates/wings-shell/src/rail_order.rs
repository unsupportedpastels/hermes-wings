//! Which entries the rail lists and in what order. Chats, Agents and the foot stay where they are;
//! a plugin may move or hide the others (`store/sidebar-nav.ts`).

use std::collections::HashSet;
use wings_ui::scale::px;

use gpui::{Div, InteractiveElement, ParentElement, Styled, div};
use gpui::{SharedString, StatefulInteractiveElement};
use wings_icons::generated::Icon;
use wings_tokens::generated::spacing;
use wings_ui::Theme;
use wings_ui::window::drag_region;

use crate::model::{NavDestination, ShellAction, ShellActionHandler, ShellState};
use crate::nav_rail::{
    NavRailItem, RAIL_BODY_BOTTOM_PAD, bottom_nav_items, item_row, render_brand_header,
    top_nav_items,
};
use crate::plugin_contrib::{PluginNavItem, sanitize_plugin_nav_items, sanitize_plugin_route};
use crate::rail_row::{RailLook, RailRow, RailTip, render_row};

/// What one plugin wants of the rail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavPrefs {
    pub hide: Vec<String>,
    pub order: Vec<String>,
}

/// Hosts the Plugins tab, the way to a plugin's own off-switch.
const NEVER_HIDDEN: &str = "capabilities";

/// Desktop's id of a built-in entry, which preferences name.
pub(crate) const fn pref_id(destination: NavDestination) -> &'static str {
    match destination {
        NavDestination::Market => "capabilities",
        NavDestination::Library => "artifacts",
        NavDestination::Routines => "cron",
        other => other.id(),
    }
}

/// Applies `prefs` to rows keyed by id: anything hidden goes, named rows come first in the order
/// the first preference gives them, and the rest keep their places.
pub(crate) fn apply_prefs<T>(rows: Vec<(String, T)>, prefs: &[NavPrefs]) -> Vec<T> {
    let hidden: HashSet<&str> = prefs
        .iter()
        .flat_map(|p| p.hide.iter().map(String::as_str))
        .filter(|id| *id != NEVER_HIDDEN)
        .collect();
    let mut rows: Vec<(String, Option<T>)> = rows
        .into_iter()
        .filter(|(id, _)| !hidden.contains(id.as_str()))
        .map(|(id, row)| (id, Some(row)))
        .collect();
    let mut out = Vec::with_capacity(rows.len());
    for id in prefs.iter().flat_map(|p| &p.order) {
        let named = rows.iter_mut().find(|(row, _)| row == id);
        out.extend(named.and_then(|(_, row)| row.take()));
    }
    out.extend(rows.into_iter().filter_map(|(_, row)| row));
    out
}

pub(crate) struct RailRows {
    pub(crate) core: Vec<RailRow>,
    /// Plugin pages after the last built-in entry; they scroll under a divider.
    pub(crate) plugins: Vec<RailRow>,
    pub(crate) foot: Vec<RailRow>,
}

fn plugin_row(item: &PluginNavItem, open: Option<&str>) -> RailRow {
    let label = SharedString::from(item.label.clone());
    let below = |route: &str| {
        route
            .strip_prefix(item.route.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
    };
    RailRow {
        selector: format!("portal-plugin-nav-{}-{}", item.plugin_id, item.id),
        label: label.clone(),
        tip: RailTip {
            text: label,
            shortcut: None,
            always: false,
        },
        icon: item.icon.unwrap_or(Icon::Plug),
        spinning: false,
        active: open.is_some_and(below),
        alert: false,
        news: item.badge.is_some(),
        count: item.badge.clone().map(SharedString::from),
        action: ShellAction::OpenPluginRoute(item.route.clone()),
    }
}

pub(crate) fn rail_rows(state: &ShellState) -> RailRows {
    let fixed = |item: &NavRailItem| {
        matches!(
            item.destination,
            NavDestination::Chats | NavDestination::Agents
        )
    };
    let (fixed, movable): (Vec<_>, Vec<_>) = top_nav_items(state).into_iter().partition(fixed);
    let plugins = sanitize_plugin_nav_items(&state.plugin_nav_items);
    let open = state
        .active_plugin_route
        .as_deref()
        .and_then(sanitize_plugin_route);
    let built_in = movable.iter().map(|item| {
        let id = pref_id(item.destination).to_owned();
        (id, (false, item_row(item, state)))
    });
    let added = plugins.iter().map(|item| {
        let id = format!("{}:{}", item.plugin_id, item.id);
        (id, (true, plugin_row(item, open.as_deref())))
    });
    let mut rows = apply_prefs(built_in.chain(added).collect(), &state.nav_prefs);
    let split = rows
        .iter()
        .rposition(|(plugin, _)| !plugin)
        .map_or(0, |at| at + 1);
    let plugins = rows.split_off(split);
    let row = |(_, row)| row;
    RailRows {
        core: fixed
            .iter()
            .map(|item| item_row(item, state))
            .chain(rows.into_iter().map(row))
            .collect(),
        plugins: plugins.into_iter().map(row).collect(),
        foot: bottom_nav_items(state)
            .iter()
            .map(|item| item_row(item, state))
            .collect(),
    }
}

fn divider(look: RailLook, theme: &Theme) -> Div {
    let line = div()
        .debug_selector(|| "portal-rail-divider".to_owned())
        .flex_none()
        .h(px(1.0))
        .bg(theme.border_divider());
    if look.folded() {
        line.w(px(24.0)).mx_auto()
    } else {
        line.mx(px(8.0))
    }
}

pub(crate) fn rail_body(
    rows: RailRows,
    look: RailLook,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let group = |rows: Vec<RailRow>| {
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(look.gap()))
            .children(
                rows.into_iter()
                    .map(|row| render_row(row, look, theme, on_action)),
            )
    };
    // A block around the column, or GPUI loses the overflow.
    let scroll = |id: &'static str, inner: Div| {
        div()
            .id(id)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(inner)
    };
    let mut body = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(spacing::PORTAL_RAIL_GAP))
        .pb(px(RAIL_BODY_BOTTOM_PAD))
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .child(render_brand_header(look, theme, on_action));
    let core = group(rows.core);
    if !rows.plugins.is_empty() {
        body = body
            .child(core)
            .child(divider(look, theme))
            .child(scroll("portal-nav-rail-plugins", group(rows.plugins)));
    } else if look.folded() {
        body = body.child(scroll("portal-nav-rail-top-scroll", core));
    } else {
        // The empty part of the rail moves the window.
        body = body
            .child(core)
            .child(drag_region().flex_1().w_full().min_h(px(16.0)));
    }
    body.child(group(rows.foot))
}

#[cfg(test)]
#[path = "rail_order_tests.rs"]
mod tests;
