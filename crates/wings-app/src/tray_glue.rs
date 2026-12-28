//! "Minimize to tray" (`electron/minimize-to-tray.ts`): minimizing a window, or closing the last
//! one, puts it behind the tray icon until the icon, a second launch or a notification asks for it.
//!
//! Native window calls send messages back into GPUI, so each runs between two app updates.

use std::time::Duration;

use gpui::{AnyWindowHandle, App, AsyncApp, Global, Window};
use serde_json::{Value, json};
use wings_platform::device_flags::{self, MINIMIZE_TO_TRAY};
use wings_webview::tray::{NativeWindow, SUPPORTED, Tray, TrayChoice};

use crate::globals::WingsAppGlobals;
use crate::live_bridge_helpers::post_bridge_if_mounted;
use crate::workspace::WingsWorkspace;

/// Long enough for the system to finish minimizing before the window is asked about it.
const MINIMIZE_SETTLES: Duration = Duration::from_millis(250);

#[derive(Default)]
struct TrayState {
    enabled: bool,
    tray: Option<Tray>,
    hidden: Vec<(AnyWindowHandle, NativeWindow)>,
}

impl Global for TrayState {}

fn status(cx: &mut App) -> Value {
    let state = cx.default_global::<TrayState>();
    json!({ "enabled": state.enabled, "available": state.tray.is_some() })
}

/// Shows the icon when the app starts with the setting on.
pub(crate) fn start(cx: &mut App) {
    let isolated = cx
        .try_global::<WingsAppGlobals>()
        .is_none_or(|g| g.isolated);
    let running = cx.default_global::<TrayState>().enabled;
    if SUPPORTED && !isolated && !running && device_flags::load(MINIMIZE_TO_TRAY) {
        apply(true, cx);
    }
}

/// What became of the icon, for the log.
pub(crate) fn startup_state(cx: &App) -> &'static str {
    let state = cx.try_global::<TrayState>();
    match state.map(|s| (s.enabled, s.tray.is_some())) {
        _ if !SUPPORTED => "not available on this system",
        Some((true, true)) => "shown",
        Some((true, false)) => "refused by the system",
        _ => "off in Settings",
    }
}

fn apply(on: bool, cx: &mut App) {
    if !on {
        restore(cx);
    }
    let had = cx.default_global::<TrayState>().tray.is_some();
    let tray = match (on, had) {
        (true, false) => new_tray(cx),
        (true, true) => cx.global_mut::<TrayState>().tray.take(),
        (false, _) => None,
    };
    let state = cx.global_mut::<TrayState>();
    (state.enabled, state.tray) = (on, tray);
}

fn new_tray(cx: &mut App) -> Option<Tray> {
    let (tx, rx) = async_channel::unbounded();
    // The icon answers from inside a native menu, where the app may be busy; act afterwards.
    let tray = Tray::new(move |choice| {
        let _ = tx.try_send(choice);
    })?;
    cx.spawn(async move |cx| {
        while let Ok(choice) = rx.recv().await {
            cx.update(|cx| match choice {
                TrayChoice::Show => {
                    let _ = crate::globals::focus_or_open_workspace(cx);
                }
                // Quitting still asks about running work.
                TrayChoice::Quit => crate::bootstrap::quit_guard_glue::request_quit(cx),
            });
        }
    })
    .detach();
    Some(tray)
}

/// Brings back every window behind the icon.
pub(crate) fn restore(cx: &mut App) {
    let hidden = std::mem::take(&mut cx.default_global::<TrayState>().hidden);
    if hidden.is_empty() {
        return;
    }
    cx.spawn(async move |_| {
        NativeWindow::hide_app_icon(false);
        for (_, native) in hidden {
            native.show();
        }
    })
    .detach();
}

fn is_ready(cx: &App) -> bool {
    let state = cx.try_global::<TrayState>();
    state.is_some_and(|s| s.enabled && s.tray.is_some())
}

/// Hides one window, and the Dock icon once no other window is left on screen.
fn hide(handle: AnyWindowHandle, native: NativeWindow, cx: &mut AsyncApp) {
    let all_hidden = cx.update(|cx| {
        if !is_ready(cx) {
            return None;
        }
        let state = cx.global_mut::<TrayState>();
        if !state.hidden.iter().any(|(known, _)| *known == handle) {
            state.hidden.push((handle, native));
        }
        let hidden: Vec<_> = state.hidden.iter().map(|(h, _)| *h).collect();
        Some(cx.windows().iter().all(|w| hidden.contains(w)))
    });
    if let Some(all_hidden) = all_hidden {
        native.hide();
        if all_hidden {
            NativeWindow::hide_app_icon(true);
        }
    }
}

/// Closing the last chat window hides it instead; `true` when it did.
pub(crate) fn hide_on_close(window: &Window, cx: &mut App) -> bool {
    if !is_ready(cx) {
        return false;
    }
    let handle = window.window_handle();
    let another = cx
        .windows()
        .into_iter()
        .any(|w| w != handle && w.downcast::<WingsWorkspace>().is_some());
    let Some(native) = NativeWindow::of(window).filter(|_| !another) else {
        return false;
    };
    cx.spawn(async move |cx| hide(handle, native, cx)).detach();
    true
}

/// A window that lost focus may have been minimized; one that has it is no longer hidden.
pub(crate) fn on_activation(window: &Window, active: bool, cx: &mut App) {
    if !is_ready(cx) {
        return;
    }
    let handle = window.window_handle();
    if active {
        let hidden = &mut cx.global_mut::<TrayState>().hidden;
        let before = hidden.len();
        hidden.retain(|(known, _)| *known != handle);
        if hidden.len() < before {
            cx.spawn(async |_| NativeWindow::hide_app_icon(false))
                .detach();
        }
        return;
    }
    let Some(native) = NativeWindow::of(window) else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(MINIMIZE_SETTLES).await;
        if native.is_minimized() {
            hide(handle, native, cx);
        }
    })
    .detach();
}

/// Answers the page's `minimizeToTray.get` and `.set`.
pub(crate) fn handle(set: Option<bool>, cx: &mut App) -> Value {
    if !SUPPORTED {
        return json!({ "ok": false, "error": "unsupported_in_native_embed" });
    }
    if let Some(on) = set {
        if let Err(e) = device_flags::save(MINIMIZE_TO_TRAY, on) {
            return json!({ "ok": false, "error": e.to_string() });
        }
        apply(on, cx);
        let now = status(cx);
        post_bridge_if_mounted(cx, crate::native_glue::event("minimizeToTray", now));
    }
    json!({ "ok": true, "status": status(cx) })
}
