//! Applies interface scale, chat text size and chat font to the native views.
//!
//! The factors live in [`wings_ui::scale`] and the font in [`wings_ui::faces`]; this module only
//! sets them, before the first paint and on every change, and refreshes each window once. A
//! change never asks the gateway for anything.

use std::cell::RefCell;

use gpui::{App, BorrowAppContext};
use serde_json::{Map, Value};
use wings_ui::direction::{self, TextDirection};
use wings_ui::{faces, scale};
use wings_webview::{DeferredBridgeOp, PortalBridgeToWeb};

use crate::globals::ProtocolClientGlobal;
use crate::prefs::SharedUiPrefs;
use crate::reading_anchor;
use crate::workspace::WingsWorkspace;

/// Preference key of the chat text size, a whole percentage.
pub(crate) const CHAT_TEXT_KEY: &str = "hermes.desktop.chat-text-scale.v1";
/// Preference key of the text direction: `ltr`, `rtl`, or absent for automatic.
pub(crate) const DIRECTION_KEY: &str = "hermes.desktop.textDirection";

/// Reads a saved chat text size. Anything but one of the presets is the default, as on Desktop.
fn chat_percent(raw: Option<&str>) -> u16 {
    raw.and_then(|text| text.trim().parse::<f64>().ok())
        .and_then(|value| {
            let exact = |p: &u16| f64::from(*p).total_cmp(&value).is_eq();
            scale::CHAT_TEXT_PERCENTS.into_iter().find(exact)
        })
        .unwrap_or(scale::DEFAULT_CHAT_TEXT_PERCENT)
}

/// Sets the saved chat text size and direction before a window first paints.
pub(crate) fn hydrate(shared: &SharedUiPrefs) {
    let raw = shared.get(CHAT_TEXT_KEY).map(String::as_str);
    scale::set_chat_text_percent(chat_percent(raw));
    let raw = shared.get(DIRECTION_KEY).map(String::as_str);
    direction::set_chosen(TextDirection::from_saved(raw));
}

/// Applies a text size or direction written by the Settings page; a cleared value is the default.
pub(crate) fn apply_live(values: &Map<String, Value>, cx: &mut App) {
    if let Some(value) = values.get(CHAT_TEXT_KEY) {
        let percent = chat_percent(value.as_str());
        change(cx, move |_| scale::set_chat_text_percent(percent));
    }
    if let Some(value) = values.get(DIRECTION_KEY) {
        let next = TextDirection::from_saved(value.as_str());
        change(cx, move |_| direction::set_chosen(next));
    }
}

/// Applies an interface size picked on the Settings page. Returns whether `method` was that call.
pub(crate) fn on_call(method: &str, args: &[Value], cx: &mut App) -> bool {
    if method != "zoom.setPercent" {
        return false;
    }
    if let Some(percent) = args.first().and_then(Value::as_f64) {
        crate::bootstrap::window_zoom::set_percent(percent, cx);
    }
    true
}

thread_local! {
    /// The font setting last applied, so an unchanged one costs a comparison.
    static FONT_SETTING: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Follows the selected profile's font once its config has been read.
pub(crate) fn sync_font(cx: &mut App) {
    let client = cx.try_global::<ProtocolClientGlobal>();
    if let Some(setting) = client.and_then(|client| client.0.chat_font_family.clone()) {
        apply_font(setting, cx);
    }
}

/// The font in a config save made by the Settings page for the selected profile, if it has one.
pub(crate) fn font_in_save(ws: &WingsWorkspace, op: &DeferredBridgeOp, cx: &App) -> Option<String> {
    let DeferredBridgeOp::Api { request, .. } = op else {
        return None;
    };
    let text = |key: &str| request[key].as_str().map_or("", str::trim);
    let path = text("path").split('?').next();
    if path != Some("/api/config") || !text("method").eq_ignore_ascii_case("PUT") {
        return None;
    }
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    let connection = ws.workspace.overview.active_connection_id.as_deref();
    let elsewhere = |named: &str, here: &str| !named.is_empty() && named != here;
    if elsewhere(text("profile"), client.profile())
        || elsewhere(text("connectionId"), connection.unwrap_or_default())
    {
        return None;
    }
    let font = request["body"]["config"]["desktop"]["font_family"].as_str()?;
    Some(font.trim().to_owned())
}

/// Follows a font from [`font_in_save`] once the gateway has accepted it; nothing is read again.
pub(crate) fn font_saved(font: Option<String>, reply: &PortalBridgeToWeb, cx: &mut App) {
    let PortalBridgeToWeb::ApiResponse { ok: true, body, .. } = reply else {
        return;
    };
    let refused = body.as_ref().is_some_and(|body| body["ok"] == false);
    if let Some(font) = font.filter(|_| !refused) {
        cx.update_global::<ProtocolClientGlobal, _>(|client, _| {
            client.0.chat_font_family = Some(font.clone());
        });
        apply_font(font, cx);
    }
}

/// Applies a `desktop.font_family` value. A font that is not installed uses the theme's.
pub(crate) fn apply_font(setting: String, cx: &mut App) {
    if FONT_SETTING.with_borrow(|last| *last == setting) {
        return;
    }
    FONT_SETTING.set(setting.clone());
    change(cx, move |cx| {
        let installed = if setting.trim().is_empty() {
            Vec::new()
        } else {
            cx.text_system().all_font_names()
        };
        faces::set_chosen(faces::resolve(&setting, &installed))
    });
}

/// Runs `set` once no window is being updated. When it reports a change, every workspace window
/// repaints once and keeps its place in the chat.
pub(crate) fn change(cx: &mut App, set: impl FnOnce(&mut App) -> bool + 'static) {
    cx.defer(move |cx| {
        let windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<WingsWorkspace>())
            .map(|window| {
                let place = window.read_with(cx, |ws, _| {
                    // Long lists hold their own row before paint. A second, fractional
                    // correction on later frames can fight it and undo a fresh scroll.
                    // Inside a multi-block reply, the line the reader is on (not
                    // the start of that reply) should survive a text-size change.
                    let continuation = ws
                        .workspace
                        .transcript
                        .selection
                        .first_line(ws.transcript_scroll.bounds())
                        .is_some_and(|line| line.is_prose_continuation());
                    if !continuation
                        && ws
                            .transcript_follow
                            .window_metrics
                            .active()
                            .is_some_and(|m| m.last_slice().is_some_and(|s| s.is_virtualized()))
                    {
                        None
                    } else {
                        reading_anchor::capture(ws)
                    }
                });
                (window, place.ok().flatten())
            })
            .collect();
        if !set(cx) {
            return;
        }
        for (window, place) in windows {
            // A window that closed in the meantime has nothing to repaint.
            let _ = window.update(cx, |_, window, cx| {
                window.refresh();
                if let Some(place) = place {
                    reading_anchor::restore(place, window, cx);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::chat_percent;

    #[test]
    fn only_saved_presets_are_used() {
        for preset in [90, 100, 110, 125, 150, 175] {
            assert_eq!(chat_percent(Some(&preset.to_string())), preset);
        }
        for bad in ["", "abc", "109", "0", "-110", "1.1", "NaN", "9999", "110.5"] {
            assert_eq!(chat_percent(Some(bad)), 110, "{bad:?}");
        }
        assert_eq!(chat_percent(None), 110);
    }
}
