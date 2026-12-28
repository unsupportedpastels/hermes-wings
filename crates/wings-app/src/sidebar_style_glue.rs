//! Startup hydration, guest preference writes, and snapshot seeding for [`SidebarStyle`].
//!
//! Mirrors Desktop's `hermes.desktop.portalSidebarStyle.v1` store (`portal-sidebar-style.ts`):
//! `cards` is encoded as key omission/`null`, while `slim` and `rows` are emitted as strings.

use std::path::Path;

use gpui::Context;
use serde_json::Value;
use wings_sidebar::SidebarStyle;

use crate::prefs::prefs_aux::{
    PORTAL_SIDEBAR_STYLE_PREF_KEY, load_sidebar_style, load_sidebar_style_from,
};
use crate::secondary::SecondarySurfaceHost;
use crate::workspace::WingsWorkspace;

/// Loads the persisted [`SidebarStyle`] from `path` (or the default prefs file when `None`).
pub(crate) fn load_at(path: Option<&Path>) -> SidebarStyle {
    path.map_or_else(load_sidebar_style, load_sidebar_style_from)
}

/// Hydrates `ws.workspace.sidebar.sidebar_style` once at startup (skipped under state presets).
pub(crate) fn hydrate_at(ws: &mut WingsWorkspace, path: Option<&Path>) {
    if ws.secondary.sidebar_style_hydrated {
        return;
    }
    ws.secondary.sidebar_style_hydrated = true;
    if ws.options.state_preset.is_some() {
        return;
    }
    let style = load_at(path);
    ws.workspace.sidebar.sidebar_style = style;
    ws.secondary.sidebar_style = style;
}

/// Applies an inbound `hermes.desktop.portalSidebarStyle.v1` write without triggering theme sync.
pub(crate) fn apply_pref(
    ws: &mut WingsWorkspace,
    style: SidebarStyle,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.secondary.sidebar_style = style;
    ws.secondary.sidebar_style_hydrated = true;
    if ws.workspace.sidebar.sidebar_style != style {
        ws.workspace.sidebar.sidebar_style = style;
        cx.notify();
    }
}

/// Seeds `hermes.desktop.portalSidebarStyle.v1` inside a secondary-surface `uiPreferences` snapshot.
///
/// Omits the key for [`SidebarStyle::Cards`] to match Desktop's `encode: v => v === 'cards' ? null : v`.
pub(crate) fn seed_snapshot(snapshot: &mut Value, style: SidebarStyle) {
    let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
        return;
    };
    match style {
        SidebarStyle::Cards => {
            values.remove(PORTAL_SIDEBAR_STYLE_PREF_KEY);
        }
        SidebarStyle::Slim | SidebarStyle::Rows => {
            values.insert(
                PORTAL_SIDEBAR_STYLE_PREF_KEY.to_owned(),
                Value::String(style.as_pref_str().to_owned()),
            );
        }
    }
}

/// Resolves the active style for `host` and seeds `snapshot` before launching a secondary webview.
pub(crate) fn seed_host_snapshot(snapshot: &mut Value, host: &SecondarySurfaceHost) {
    let style = if host.sidebar_style_hydrated {
        host.sidebar_style
    } else {
        load_sidebar_style()
    };
    seed_snapshot(snapshot, style);
}

#[cfg(test)]
#[path = "sidebar_style_tests.rs"]
mod tests;
