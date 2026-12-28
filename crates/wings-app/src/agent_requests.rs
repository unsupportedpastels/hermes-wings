//! Requests an agent sends to the window showing its chat (Desktop `gateway-event/
//! server-requests.ts`): change the look, read or work the open page, read the terminal, name
//! the window underneath, and run a tour.
//!
//! The pump takes every request on each wake and answers all of them. Only a window showing the
//! asking chat acts; for a chat nobody is looking at, the agent is told so.
use gpui::{App, BorrowAppContext, Context, Window, WindowHandle};
use serde_json::{Map, Value, json};
use wings_protocol::core::window_requests::{NOT_SHOWN, WindowRequest, WindowRequestKey};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::theme_glue::MODE_PREF_KEY;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::view::agent_preview::{page, shows_session};

#[path = "tips.rs"]
pub(crate) mod tips;
#[path = "agent_tour.rs"]
pub(crate) mod tour;

type Ws = WingsWorkspace;

/// `Ok(None)` is an empty answer, `Err` refuses.
pub(crate) type Answer = Result<Option<Value>, String>;

const NO_PAGE_ACTIONS: &str =
    "The in-app browser only takes actions in the session the user is looking at.";
const NO_THEME: &str = "set_theme only changes the app while the user is looking at this chat.";
const ONE_LAYOUT: &str = "This app has a single layout, so its layout cannot be changed.";
const ACCENT_KEY: &str = "hermes.desktop.portalAccent.v1";

/// Desktop `themes/accents.ts`: id, and its color on light and on dark. Nous blue is the theme's
/// own accent.
const ACCENTS: [(&str, &str, &str); 7] = [
    ("mono", "#000000", "#ffffff"),
    ("green", "#2ea043", "#2ea043"),
    ("cyan", "#00d5ff", "#00d5ff"),
    ("violet", "#8a2be2", "#8a2be2"),
    ("pink", "#e0218a", "#e0218a"),
    ("red", "#ff073a", "#ff073a"),
    ("orange", "#ff6a00", "#ff6a00"),
];
const NOUS: &str = "#0053fd";

/// Takes every waiting request. Call once per wake.
pub(crate) fn take(cx: &mut App) -> Vec<WindowRequest> {
    if !cx.has_global::<Pcg>() {
        return Vec::new();
    }
    cx.update_global::<Pcg, _>(|g, _| g.0.take_window_requests())
}

/// Whether the gateway still waits for `key`.
pub(crate) fn still_wanted(key: &WindowRequestKey, cx: &App) -> bool {
    cx.try_global::<Pcg>()
        .is_some_and(|g| g.0.window_request_open(key))
}

pub(crate) fn respond(key: &WindowRequestKey, answer: Answer, cx: &mut App) {
    if cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| g.0.answer_window_request(key, answer));
    }
}

fn failed(error: impl Into<String>) -> Value {
    json!({"success": false, "error": error.into()})
}

/// Hands each request to the window showing its chat, the active one if several do.
pub(crate) fn run(requests: Vec<WindowRequest>, windows: &[WindowHandle<Ws>], cx: &mut App) {
    for request in requests {
        if request.method == "window.read" {
            // It names other apps' windows, so any chat open here may ask, as on Desktop.
            read_window_below(request.key, cx);
            continue;
        }
        let mut home: Option<(bool, WindowHandle<Ws>)> = None;
        for window in windows {
            let shows = window.update(cx, |ws, window, cx| {
                let key = &request.key;
                (ws.is_live_mode() && shows_session(ws, &key.session, &key.profile, cx))
                    .then(|| window.is_window_active())
            });
            if let Ok(Some(active)) = shows
                && (home.is_none() || active)
            {
                home = Some((active, *window));
            }
        }
        let (key, method) = (request.key.clone(), request.method.clone());
        let handled = home.is_some_and(|(_, window)| {
            window
                .update(cx, |ws, window, cx| handle(ws, request, window, cx))
                .is_ok()
        });
        if !handled {
            respond(&key, not_shown(&method), cx);
        }
    }
}

fn not_shown(method: &str) -> Answer {
    match method {
        "preview.act" => Ok(Some(failed(NO_PAGE_ACTIONS))),
        "theme.apply" => Ok(Some(failed(NO_THEME))),
        "tour" => Ok(Some(failed(tour::NOT_ACTIVE))),
        // The page of a chat in the background is closed.
        "preview.read" => Ok(None),
        _ => Err(NOT_SHOWN.to_owned()),
    }
}

fn handle(ws: &mut Ws, request: WindowRequest, window: &mut Window, cx: &mut Context<Ws>) {
    let answer = match request.method.as_str() {
        "preview.read" => return page::read(ws, request, cx),
        "preview.act" => return page::act(ws, request, cx),
        "tour" => return tour::run(ws, request, window, cx),
        "terminal.read" => {
            let (session, profile) = (&request.key.session, &request.key.profile);
            Ok(ws.read_terminal(session, profile, &request.params, cx))
        }
        "theme.apply" => Ok(Some(apply_theme(ws, &request.params, window, cx))),
        _ => Err(NOT_SHOWN.to_owned()),
    };
    respond(&request.key, answer, cx);
}

fn read_window_below(key: WindowRequestKey, cx: &mut App) {
    let read = cx
        .background_executor()
        .spawn(async { wings_platform::window_below::read() });
    cx.spawn(async move |cx| {
        let answer = read.await;
        cx.update(|cx| respond(&key, Ok(Some(answer)), cx));
    })
    .detach();
}

/// The id to report and the color to save, both `None` for the theme's own accent.
fn accent(name: &str, dark: bool) -> Option<(Option<String>, Option<String>)> {
    if matches!(name, "theme" | "nous") {
        return Some((None, None));
    }
    if let Some((id, on_light, on_dark)) = ACCENTS.iter().find(|(id, ..)| *id == name) {
        let color = if dark { on_dark } else { on_light };
        return Some((Some((*id).to_owned()), Some((*color).to_owned())));
    }
    let raw = name.strip_prefix("custom:").unwrap_or(name);
    let digits = raw.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let color = raw.to_ascii_lowercase();
    if color == NOUS {
        return Some((None, None));
    }
    Some((Some(format!("custom:{color}")), Some(color)))
}

/// Changes accent and light or dark mode through the path a pick in Settings takes. All of it is
/// checked before any of it applies (Desktop `store/appearance-apply.ts`).
fn apply_theme(ws: &mut Ws, params: &Value, window: &mut Window, cx: &mut Context<Ws>) -> Value {
    let text = |key: &str| params[key].as_str().filter(|v| !v.is_empty());
    let mode = text("mode").filter(|m| matches!(*m, "light" | "dark" | "system"));
    let picked = text("accent");
    if let Some(name) = picked
        && accent(name, false).is_none()
    {
        let ids = ACCENTS.iter().map(|(id, ..)| *id).chain(["nous", "theme"]);
        let mut answer = failed(format!("Unknown accent \"{name}\"."));
        answer["available"] = ids.collect();
        return answer;
    }
    if text("layout").is_some() {
        let mut answer = failed(ONE_LAYOUT);
        answer["available"] = json!([]);
        return answer;
    }
    let mut applied = Map::new();
    let save = |ws: &mut Ws, key: &str, value: Value, cx: &mut Context<Ws>| {
        let write = [json!({"values": {key: value}})];
        ws.apply_guest_ui_preferences_at(&write, window, cx, None);
    };
    if let Some(mode) = mode {
        save(ws, MODE_PREF_KEY, json!(mode), cx);
        applied.insert("mode".into(), json!(mode));
    }
    // Mono depends on the surface it lands on, so the mode goes first.
    if let Some((id, color)) = picked.and_then(|name| accent(name, ws.theme.is_dark())) {
        save(ws, ACCENT_KEY, json!(color), cx);
        applied.insert("accent".into(), json!(id));
    }
    json!({"applied": applied, "success": true})
}

#[cfg(test)]
#[path = "agent_requests_tests.rs"]
mod tests;
