//! Quick Entry: a small window a system-wide shortcut opens from any app
//! (`electron/quick-entry.ts`, `src/store/quick-entry.ts`).
//!
//! It sends through the same client call as the main composer and leaves that composer's own draft
//! alone. Main's "attach another app's window" button is not here: it needs screen capture.

use std::time::Duration;

use gpui::{App, BorrowAppContext, Global, WindowHandle};
use serde_json::{Value, json};
use wings_i18n::generated::strings as S;
use wings_platform::device_flags;
use wings_protocol::core::queue::delivery::Delivery;
use wings_protocol::core::{Client, Phase};
use wings_webview::hotkey::{Hotkey, SUPPORTED, Shortcut};

use crate::globals::{ProtocolClientGlobal as Pcg, WingsAppGlobals};
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

#[path = "quick_entry_view.rs"]
pub(crate) mod view;

const SETTINGS_FILE: &str = "quick-entry";
const DEFAULT_SHORTCUT: &str = "CommandOrControl+Shift+Space";
/// Hermes Desktop `QUICK_ENTRY_SESSION_OPTIONS`.
const RECENT_CHATS: usize = 5;
/// A chat that is still opening is checked this often, 15 seconds long, before the text comes back.
const OPEN_CHECK: Duration = Duration::from_millis(100);
const OPEN_CHECKS: u32 = 150;
/// How long an answer is waited for, as on Desktop (`electron/quick-entry.ts`: 15 s).
const ANSWER_CHECKS: u32 = 150;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Target {
    #[default]
    Current,
    New,
    /// A saved chat of the focused agent.
    Chat(String),
}

#[derive(Default)]
struct QuickEntry {
    enabled: bool,
    shortcut: String,
    error: Option<&'static str>,
    hotkey: Option<Hotkey>,
    window: Option<WindowHandle<view::QuickEntryView>>,
    /// Text left when its window closed without sending it; the next one starts with it.
    kept: Option<Kept>,
}

/// Text that did not go through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) text: String,
    /// Why, or empty when it was never sent.
    pub(crate) error: &'static str,
    /// The chat it may have reached. Sending it there again unchanged cannot run it twice.
    pub(crate) chat: Option<u64>,
}

impl Global for QuickEntry {}

fn is_isolated(cx: &App) -> bool {
    cx.try_global::<WingsAppGlobals>()
        .is_none_or(|g| g.isolated)
}

/// Reads the saved choice and registers the shortcut when the app starts.
pub(crate) fn start(cx: &mut App) {
    if !SUPPORTED || is_isolated(cx) || cx.has_global::<QuickEntry>() {
        return;
    }
    let saved = device_flags::path(SETTINGS_FILE);
    let saved = saved
        .map(|p| device_flags::read_json(&p))
        .unwrap_or_default();
    let shortcut = saved["shortcut"].as_str().unwrap_or(DEFAULT_SHORTCUT);
    // On until it is turned off, as in Hermes Desktop.
    apply(saved["enabled"] != false, shortcut.to_owned(), cx);
}

fn apply(enabled: bool, shortcut: String, cx: &mut App) {
    // The old registration goes first, or the same shortcut would count as taken.
    cx.default_global::<QuickEntry>().hotkey = None;
    let parsed = Shortcut::parse(&shortcut);
    let hotkey = parsed.as_ref().filter(|_| enabled).and_then(|s| {
        let (tx, rx) = async_channel::unbounded();
        // The system calls this at any moment; the app answers when it is free.
        let hotkey = Hotkey::new(s, move || {
            let _ = tx.try_send(());
        })?;
        cx.spawn(async move |cx| {
            while rx.recv().await.is_ok() {
                cx.update(toggle);
            }
        })
        .detach();
        Some(hotkey)
    });
    let state = cx.global_mut::<QuickEntry>();
    state.error = match (enabled, &parsed, &hotkey) {
        (_, None, _) => Some("invalid"),
        (true, _, None) => Some("taken"),
        _ => None,
    };
    state.shortcut = parsed.map_or(shortcut, |s| s.accelerator);
    (state.enabled, state.hotkey) = (enabled, hotkey);
}

/// What became of the shortcut, for the log.
pub(crate) fn startup_state(cx: &App) -> String {
    let Some(state) = cx.try_global::<QuickEntry>().filter(|_| SUPPORTED) else {
        return "not available on this system".to_owned();
    };
    match (state.enabled, state.error) {
        (_, Some("invalid")) => "refused: the saved shortcut is not a valid one".to_owned(),
        (false, _) => "off in Settings".to_owned(),
        (true, None) => format!("registered: {}", state.shortcut),
        (true, Some(_)) => format!("refused: the system or another app has {}", state.shortcut),
    }
}

fn status(cx: &mut App) -> Value {
    let state = cx.default_global::<QuickEntry>();
    json!({
        "enabled": state.enabled,
        "error": state.error,
        "registered": state.hotkey.is_some(),
        "shortcut": state.shortcut,
    })
}

/// Answers the page's `quickEntry.getSettings` and `.setSettings`.
pub(crate) fn settings(patch: Option<&Value>, cx: &mut App) -> Value {
    if !SUPPORTED {
        return json!({ "ok": false, "error": "unsupported_in_native_embed" });
    }
    if let Some(patch) = patch {
        let state = cx.default_global::<QuickEntry>();
        let enabled = patch["enabled"].as_bool().unwrap_or(state.enabled);
        let shortcut = patch["shortcut"].as_str().unwrap_or(&state.shortcut);
        apply(enabled, shortcut.to_owned(), cx);
        let state = cx.global::<QuickEntry>();
        // A mistyped shortcut is shown as an error and not kept.
        if state.error != Some("invalid")
            && let Some(path) = device_flags::path(SETTINGS_FILE)
        {
            let saved = json!({ "enabled": state.enabled, "shortcut": state.shortcut });
            if let Err(e) = device_flags::write_json(&path, &saved) {
                return json!({ "ok": false, "error": e.to_string() });
            }
        }
    }
    json!({ "ok": true, "status": status(cx) })
}

/// The shortcut opens the window, and closes it when it is already open.
fn toggle(cx: &mut App) {
    // This window floats over the others. A question about this computer goes first.
    let asking = cx.windows().into_iter().find(|window| {
        let window = window.downcast::<WingsWorkspace>();
        window.is_some_and(|w| {
            w.read_with(cx, crate::device_consent::is_shown)
                .unwrap_or(false)
        })
    });
    if let Some(window) = asking {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let open = cx.default_global::<QuickEntry>().window.take();
    let closed = open.is_some_and(|w| w.update(cx, |_, w, _| w.remove_window()).is_ok());
    if !closed {
        let kept = cx.global_mut::<QuickEntry>().kept.take();
        let window = view::open(kept, cx);
        cx.spawn(async move |cx| {
            let window = window.await.ok();
            cx.update(|cx| cx.global_mut::<QuickEntry>().window = window);
        })
        .detach();
    }
}

/// Closes the window, so that it does not lie over a question about this computer. What was
/// written in it is there again the next time.
pub(crate) fn make_way(cx: &mut App) {
    let open = cx.try_global::<QuickEntry>().and_then(|state| state.window);
    let Some(window) = open else {
        return;
    };
    cx.defer(move |cx| {
        let draft = window.update(cx, |view, window, cx| {
            window.remove_window();
            view.draft(cx)
        });
        let state = cx.global_mut::<QuickEntry>();
        state.window = None;
        if let Ok(Some(draft)) = draft {
            state.kept = Some(draft);
        }
    });
}

pub(crate) fn keep(kept: Kept, cx: &mut App) {
    cx.default_global::<QuickEntry>().kept = Some(kept);
}

pub(crate) fn is_connected(cx: &App) -> bool {
    let client = cx.try_global::<Pcg>();
    client.is_some_and(|g| g.0.home_phase() == Phase::Online)
}

/// The newest chats already in the sidebar, as id and title.
pub(crate) fn recent_chats(cx: &App) -> Vec<(String, String)> {
    let Some(client) = cx.try_global::<Pcg>() else {
        return Vec::new();
    };
    let title = |s: &wings_protocol::core::Session| {
        let named = [&s.title, &s.detail, &s.id];
        let first = named.into_iter().find(|t| !t.trim().is_empty());
        first.map(|t| t.trim().to_owned()).unwrap_or_default()
    };
    let recent = client.0.sessions.iter().take(RECENT_CHATS);
    recent.map(|s| (s.id.clone(), title(s))).collect()
}

fn front_workspace(cx: &App) -> Option<WindowHandle<WingsWorkspace>> {
    let stack = cx.window_stack().unwrap_or_default();
    let all = stack.into_iter().chain(cx.windows());
    all.filter_map(|w| w.downcast::<WingsWorkspace>()).next()
}

/// The tab the text goes to. A new or saved chat opens behind the chat in front.
fn open_target(target: &Target, front: Option<u64>, client: &mut Client) -> Option<u64> {
    let shown = client.tabs.get(client.selected).map(|t| t.view_id);
    let opened = match target {
        Target::Current => return front.or(shown),
        Target::New => {
            client.new_tab();
            true
        }
        Target::Chat(id) => {
            let profile = client.profile().to_owned();
            client.open_session_in_new_tab(&profile, id)
        }
    };
    let view = client.tabs.get(client.selected).map(|t| t.view_id);
    restore_view_guard(client, shown);
    view.filter(|_| opened)
}

/// `None` while the chat is still opening, else whether the text was sent. The chat's own draft
/// and files stay as they are; with files staged nothing is sent, because they would go along.
fn try_send(client: &mut Client, view: u64, text: &str) -> Option<bool> {
    let Some((i, before)) = focus_displayed_view_guard(client, Some(view)) else {
        return Some(false);
    };
    let sent = if client.retry || client.opening() {
        None
    } else {
        let tab = &mut client.tabs[i];
        let busy = tab.files.any() || tab.pending_reply().is_some() || tab.queue.editing.is_some();
        if busy {
            Some(false)
        } else {
            let draft = std::mem::replace(&mut tab.draft, text.to_owned());
            let sent = client.send_checked();
            let tab = client.index_of(view).and_then(|i| client.tabs.get_mut(i));
            if let Some(tab) = tab.filter(|t| !draft.is_empty() || t.draft == text) {
                tab.draft = draft;
                tab.clear_held_enter();
            }
            Some(sent)
        }
    };
    restore_view_guard(client, before);
    sent
}

/// Sends `text` to `target`, or to `again` when that chat may already have it, then calls `done`
/// once the outcome is known, with the text when it did not go through for sure.
pub(crate) fn deliver(
    target: Target,
    again: Option<u64>,
    text: String,
    cx: &mut App,
    done: impl FnOnce(Option<Kept>, &mut App) + 'static,
) {
    let front = front_workspace(cx);
    let shown = front.and_then(|w| w.read(cx).ok().and_then(displayed_view_id));
    let view = is_connected(cx)
        .then(|| {
            cx.update_global::<Pcg, _>(|g, _| {
                let still = again.filter(|v| g.0.tabs.iter().any(|t| t.view_id == *v));
                still.or_else(|| open_target(&target, shown, &mut g.0))
            })
        })
        .flatten();
    cx.spawn(async move |cx| {
        let before = view.map(|v| cx.update(|cx| cx.global::<Pcg>().0.delivery_marks(v)));
        let before = before.unwrap_or_default();
        let mut checks = 0;
        let sent = loop {
            checks += 1;
            let sent = match view {
                Some(view) if checks < OPEN_CHECKS => cx.update(|cx| {
                    let ready = is_connected(cx);
                    ready
                        .then(|| cx.update_global::<Pcg, _>(|g, _| try_send(&mut g.0, view, &text)))
                }),
                _ => Some(Some(false)),
            };
            if let Some(sent) = sent.flatten() {
                break sent;
            }
            cx.background_executor().timer(OPEN_CHECK).await;
        };
        let mut outcome = if sent {
            Delivery::Waiting
        } else {
            Delivery::Failed
        };
        cx.update(|cx| {
            if sent && let Some(front) = front {
                let _ = front.update(cx, |ws, w, cx| {
                    let handoffs = cx.global::<Pcg>().0.handoffs.drain();
                    ws.start_handoffs(handoffs, cx);
                    ws.sync_live_after(w, cx);
                    cx.notify();
                });
            }
        });
        let mut checks = 0;
        while let (Delivery::Waiting, Some(view)) = (outcome, view) {
            outcome = cx.update(|cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let outcome = g.0.delivery_of(view, &text, before);
                    if matches!(outcome, Delivery::Failed | Delivery::Unconfirmed) {
                        g.0.take_back(view, &text);
                    }
                    outcome
                })
            });
            if outcome == Delivery::Waiting {
                checks += 1;
                if checks >= ANSWER_CHECKS {
                    outcome = Delivery::Unconfirmed;
                } else {
                    cx.background_executor().timer(OPEN_CHECK).await;
                }
            }
        }
        cx.update(|cx| {
            let error = match outcome {
                Delivery::Sent => return done(None, cx),
                Delivery::Failed => S::SETTINGS_QUICK_ENTRY_SEND_FAILED,
                Delivery::Waiting | Delivery::Unconfirmed => S::SETTINGS_QUICK_ENTRY_UNCONFIRMED,
            };
            let chat = view.filter(|_| outcome != Delivery::Failed);
            done(Some(Kept { text, error, chat }), cx);
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "quick_entry_tests.rs"]
mod tests;
