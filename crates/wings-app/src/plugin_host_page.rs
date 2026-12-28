//! Full pages drawn by plugins: `routes` contributions and plugin settings pages.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, Div, InteractiveElement, ParentElement, Pixels, Styled, Window, canvas,
    div,
};
use serde_json::{Value, json};
use wings_shell::model::{NavDestination, ShellAction};
use wings_shell::sanitize_plugin_route;
use wings_ui::Theme;

use super::{get, with};
use crate::secondary_fallback::{
    measure_bounds, workspace_blocks_secondary_cx, workspace_blocks_secondary_in,
};
use crate::workspace::WingsWorkspace;

/// Native address of a plugin's settings page; it never reaches the document.
const SETTINGS_ROUTE: &str = "/plugin-settings/";

/// A settings page to open.
#[derive(Clone, Debug)]
pub(super) struct Settings {
    pub(super) key: String,
    /// The page below it to show first.
    pub(super) child: Option<String>,
    /// Whether it was opened from the settings, which are then what leaving it leads to.
    pub(super) listed: bool,
}

pub(super) struct Page {
    route: String,
    /// The settings page to return to.
    back_to: Option<String>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

fn show(
    ws: &mut WingsWorkspace,
    route: &str,
    page: Value,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    // Leaves the settings page or another native page first, which hides its web view.
    ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    ws.shell.select_nav(NavDestination::Plugins);
    ws.shell.show_tab_bar = false;
    ws.shell
        .apply_action(&ShellAction::OpenPluginRoute(route.to_owned()));
    let route = ws.shell.active_plugin_route.clone();
    with(cx, |host| {
        host.post("page", &page);
        host.page = route.map(|route| Page {
            route,
            back_to: None,
            bounds: Rc::default(),
        });
    });
    cx.notify();
}

/// Opens `route` when a plugin draws it. Returns `false` for every other page.
pub(crate) fn open_page(
    ws: &mut WingsWorkspace,
    route: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(host) = get(cx).filter(|h| h.is_running() && h.contributions.draws(route)) else {
        return false;
    };
    if host.owned_by(cx) {
        show(ws, route, json!({ "route": route }), window, cx);
    } else if let Some(owner) = host.owner.as_ref().map(|(id, _)| *id) {
        let route = route.to_owned();
        in_owner(owner, cx, move |ws, window, cx| {
            open_page(ws, &route, window, cx);
        });
    }
    true
}

/// The document lives in one window, so its pages open there.
fn in_owner(
    owner: gpui::WindowId,
    cx: &mut App,
    open: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) + 'static,
) {
    cx.defer(move |cx| {
        let mut windows = cx.windows().into_iter();
        let window = windows
            .find(|w| w.window_id() == owner)
            .and_then(|w| w.downcast::<WingsWorkspace>());
        if let Some(window) = window {
            let _ = window.update(cx, |ws, window, cx| {
                window.activate_window();
                open(ws, window, cx);
            });
        }
    });
}

/// Opens a settings page of a plugin.
pub(super) fn open_settings(
    ws: &mut WingsWorkspace,
    page: Settings,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(page) = super::rest::wake_for(page, window, cx) else {
        return;
    };
    let Some(host) = get(cx) else { return };
    if !host.owned_by(cx) {
        if let Some(owner) = host.owner.as_ref().map(|(id, _)| *id) {
            in_owner(owner, cx, move |ws, window, cx| {
                open_settings(ws, page, window, cx);
            });
        }
        return;
    }
    let route = format!("{SETTINGS_ROUTE}{}", page.key);
    if sanitize_plugin_route(&route).is_none() {
        return;
    }
    let told = json!({ "settings": page.key, "child": page.child, "back": page.listed });
    show(ws, &route, told, window, cx);
    with(cx, |host| {
        if let Some(open) = &mut host.page {
            open.back_to = page.listed.then_some(page.key);
        }
    });
}

/// Leaves the plugin's page for what was open before it.
pub(super) fn close(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let back_to = get(cx).and_then(|h| h.page.as_ref()?.back_to.clone());
    ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    if let Some(key) = back_to {
        super::settings::back(ws, key, window, cx);
    }
}

/// Tells the document its page is no longer shown once `ws` moved on.
pub(super) fn close_if_left(ws: &WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some(host) = get(cx).filter(|h| h.owned_by(cx)) else {
        return;
    };
    let Some(page) = &host.page else { return };
    let here = ws.shell.active_nav == NavDestination::Plugins
        && ws.shell.active_plugin_route.as_ref() == Some(&page.route);
    if !here {
        with(cx, |host| {
            host.page = None;
            host.post("page", &Value::Null);
            if let Some(running) = host.running.as_mut().filter(|r| !r.floats) {
                running.view.place(None, 1.0, false);
            }
        });
        super::rest::try_renew(cx);
    }
}

/// Whether a plugin's page is on screen in `ws`.
pub(super) fn is_open(ws: &WingsWorkspace, cx: &App) -> bool {
    let here = ws.shell.active_nav == NavDestination::Plugins;
    here && get(cx).is_some_and(|h| h.page.is_some()) && !workspace_blocks_secondary_cx(ws, cx)
}

/// Where `ws` shows a plugin's page, once it was drawn.
pub(crate) fn page_area(
    ws: &WingsWorkspace,
    cx: &Context<WingsWorkspace>,
) -> Option<Bounds<Pixels>> {
    let page = get(cx).filter(|h| h.owned_by(cx))?.page.as_ref()?;
    let here = ws.shell.active_nav == NavDestination::Plugins;
    page.bounds.get().filter(|_| here)
}

/// The document as the window's main content while it shows a page.
pub(crate) fn page_surface(
    dest: NavDestination,
    window_id: Option<gpui::WindowId>,
    theme: &Theme,
    cx: &App,
) -> Option<Div> {
    let host = get(cx).filter(|_| dest == NavDestination::Plugins)?;
    let owns = match (window_id, host.owner.as_ref().map(|(id, _)| *id)) {
        (Some(win), Some(owner)) => win == owner,
        (None, Some(_)) => false,
        (_, None) => true,
    };
    if !owns {
        return None;
    }
    let page = host.page.as_ref()?;
    let running = host.running.as_ref()?;
    let surface = div()
        .debug_selector(|| "plugin-page".to_owned())
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(theme.stage());
    if let Some(native) = running.view.native_view() {
        return Some(surface.child(div().size_full().overflow_hidden().child(native.clone())));
    }
    let bounds = Rc::clone(&page.bounds);
    let probe = canvas(
        move |now, window, cx| place(measure_bounds(&bounds, now), window, cx),
        |_, (), _, _| {},
    );
    Some(surface.child(probe.size_full()))
}

/// Synchronizes native layer corner clipping on a non-floating plugin-host webview.
pub(crate) fn sync_corner_clip(radius_pt: f32, mask: wings_webview::events::CornerMask, cx: &App) {
    if let Some(running) = get(cx)
        .and_then(|host| host.running.as_ref())
        .filter(|r| !r.floats)
    {
        running.view.set_corner_clip(radius_pt, mask);
    }
}

/// Moves a child-window web view over the page area, or hides it under native menus.
fn place(bounds: Option<Bounds<Pixels>>, window: &mut Window, cx: &mut App) {
    let root = window.root::<WingsWorkspace>().flatten();
    let blocked =
        root.is_some_and(|ws| workspace_blocks_secondary_in(ws.read(cx), window, cx, bounds));
    let scale = window.scale_factor();
    with(cx, |host| {
        let shown = host.page.is_some() && !blocked && bounds.is_some();
        // The layer above the chat follows `page_area` once the frame is drawn.
        if let Some(running) = host.running.as_mut().filter(|r| !r.floats) {
            running.view.place(bounds, scale, shown);
        }
    });
}
