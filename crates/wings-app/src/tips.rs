//! Tips: a small bubble that points at one part of the window (Desktop `components/tips`,
//! `store/tips.ts`, `lib/tips`).
//!
//! The app shows its own at most once each, the first minutes after the start and then hours
//! apart, and only while nothing is going on. An agent can point at something with `tip.show`.
//! One switch in Settings turns both off. A bubble never takes the focus, and steps back while a
//! menu, a dialog, an approval or a password prompt is on screen.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{App, Context, SharedString, Task, Window};
use serde_json::{Map, Value, json};

use super::Ws;
use super::tour::{Area, STOPS, area, selector};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::draft_store::displayed_view_id;

#[path = "tips_ledger.rs"]
mod ledger;
#[path = "tips_view.rs"]
mod view;

use ledger::{Ledger, now_ms, save};
pub(crate) use view::attach;

const TICK: Duration = Duration::from_secs(30);
const SETTLE_MS: u64 = 5 * 60_000;
const COOLDOWN_MS: u64 = 6 * 60 * 60_000;
const TYPING_GRACE: Duration = Duration::from_secs(5);
const LINGER: Duration = Duration::from_secs(22);

struct Words {
    title: SharedString,
    text: SharedString,
    keys: Vec<String>,
}

struct Shown {
    id: String,
    target: &'static str,
    side: String,
    words: Words,
    /// Where the target was when last drawn; `None` while something covers it.
    at: Option<Area>,
    view: (f32, f32),
    _linger: Task<()>,
}

/// The tips of one window.
#[derive(Default)]
pub(crate) struct TipUi {
    shown: Option<Shown>,
    typed: Option<Instant>,
    clock: Option<Task<()>>,
    /// The preference file, when it is not the user's own.
    file: Option<PathBuf>,
}

fn ui(ws: &mut Ws) -> &mut TipUi {
    &mut ws.live.secret_prompts.tips
}

/// Starts the clock of a new window.
pub(crate) fn start(ws: &mut Ws, cx: &mut Context<Ws>) {
    if ws.options.state_preset.is_some() || wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    let settle = SETTLE_MS + now_ms() % SETTLE_MS;
    wind(ws, Duration::from_millis(settle), cx);
}

fn wind(ws: &mut Ws, first: Duration, cx: &mut Context<Ws>) {
    ui(ws).clock = Some(cx.spawn(async move |ws, cx| {
        let mut wait = first;
        while ws.upgrade().is_some() {
            cx.background_executor().timer(wait).await;
            // Only the window in front talks to the user.
            let window = cx.update(|cx| cx.active_window());
            let window = window.and_then(|window| window.downcast::<Ws>());
            let window = window.filter(|w| {
                w.entity(cx)
                    .is_ok_and(|view| view.entity_id() == ws.entity_id())
            });
            let next = window.and_then(|window| window.update(cx, offer).ok());
            wait = next.unwrap_or(TICK);
        }
    }));
}

pub(crate) fn note_key(ws: &mut Ws) {
    ui(ws).typed = Some(Instant::now());
}

/// Something is on screen a bubble must not talk over.
fn covered(ws: &Ws, cx: &App) -> bool {
    let asked = cx.try_global::<Pcg>().is_some_and(|g| {
        displayed_tab(&g.0, displayed_view_id(ws)).is_some_and(|tab| tab.attention())
    });
    asked
        || ws.live.secret_prompts.is_open()
        || crate::approval_glue::is_asking(ws)
        || crate::device_consent::is_shown(ws, cx)
        || crate::plugin_overlay::is_menu_open(ws)
        || crate::status_card::dialogs::is_open(ws)
        || ws.workspace.composer.status_ui.menu.is_some()
        || ws.workspace.composer.completion_open
        || crate::prompt_suggestion_glue::has_blocking_overlay(ws)
}

/// Shows the next tip if one is due and the app is quiet. Returns when to ask again.
fn offer(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) -> Duration {
    let file = ui(ws).file.clone();
    let mut ledger = Ledger::read(file.as_ref());
    let now = now_ms();
    ledger.check_lifetime(now, file.as_ref());
    let wait = ledger.next_at.map_or(0, |at| at.saturating_sub(now));
    if !ledger.enabled || wait > 0 {
        // Turning tips on winds the clock again.
        return Duration::from_millis(wait).max(TICK);
    }
    let typing = ui(ws).typed.is_some_and(|at| at.elapsed() < TYPING_GRACE);
    let busy = ws.workspace.composer.busy || !window.is_window_active();
    if typing || busy || ui(ws).shown.is_some() || covered(ws, cx) {
        return TICK;
    }
    let Some(tip) = ledger.next(|tip| area(ws, tip.target, window).is_some()) else {
        return TICK;
    };
    let mut labels = crate::keymap_glue::with_keymap(cx, crate::keymap::Keymap::labels);
    let words = Words {
        title: tip.title.into(),
        text: tip.text.into(),
        keys: labels.remove(tip.keybind).unwrap_or_default(),
    };
    ledger.note_shown(tip.id, now, file.as_ref());
    put(ws, tip.id.to_owned(), tip.target, tip.side, words, cx);
    TICK
}

/// Puts a tip on screen in the place of the one before. Any tip starts the long pause.
fn put(
    ws: &mut Ws,
    id: String,
    target: &'static str,
    side: &str,
    words: Words,
    cx: &mut Context<Ws>,
) {
    let next = (now_ms() + COOLDOWN_MS).to_string();
    save(ui(ws).file.as_ref(), vec![(ledger::NEXT_KEY, next)]);
    let linger = cx.spawn(async move |ws, cx| {
        cx.background_executor().timer(LINGER).await;
        let _ = ws.update(cx, close);
    });
    ui(ws).shown = Some(Shown {
        id,
        target,
        side: side.to_owned(),
        words,
        at: None,
        view: (0.0, 0.0),
        _linger: linger,
    });
    cx.notify();
}

fn close(ws: &mut Ws, cx: &mut Context<Ws>) {
    if ui(ws).shown.take().is_some() {
        cx.notify();
    }
}

/// `tip.show` for the chat this window shows.
pub(crate) fn from_agent(ws: &mut Ws, payload: &Value, cx: &mut Context<Ws>) {
    let field = |key: &str| payload[key].as_str().unwrap_or_default().trim().to_owned();
    let (wanted, text) = (field("selector"), field("text"));
    let mut parts = STOPS.iter().map(|(id, ..)| *id);
    let Some(target) = parts.find(|id| selector(id) == wanted && !text.is_empty()) else {
        return;
    };
    let ledger = Ledger::read(ui(ws).file.as_ref());
    let id = ledger::agent_id(&wanted, &text);
    if !ledger.enabled || ledger.retired.contains(&id) {
        return;
    }
    let words = Words {
        title: field("title").into(),
        text: text.into(),
        keys: Vec::new(),
    };
    // Without a side it sits above, which is what an unknown one means too.
    put(ws, id, target, &field("side"), words, cx);
}

/// The ✕: this tip never comes back.
fn retire(ws: &mut Ws, cx: &mut Context<Ws>) {
    let file = ui(ws).file.clone();
    if let Some(shown) = &ui(ws).shown {
        Ledger::read(file.as_ref()).retire(&shown.id, file.as_ref());
    }
    close(ws, cx);
}

/// Follows the switch in Settings.
pub(crate) fn apply_live(ws: &mut Ws, values: &Map<String, Value>, cx: &mut Context<Ws>) {
    let Some(value) = values.get(ledger::ENABLED_KEY) else {
        return;
    };
    if value.as_str() == Some("false") || *value == json!(false) {
        close(ws, cx);
    } else if ui(ws).clock.is_some() {
        // Whoever asks for tips does not wait for the first one.
        wind(ws, Duration::ZERO, cx);
    }
}

/// Finds the target before each render, and draws again when it turned out to move.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(target) = ui(ws).shown.as_ref().map(|shown| shown.target) else {
        return;
    };
    let size = window.viewport_size();
    let hidden = covered(ws, cx);
    let at = area(ws, target, window).filter(|_| !hidden);
    if let Some(shown) = &mut ui(ws).shown {
        (shown.at, shown.view) = (at, (size.width.into(), size.height.into()));
    }
    cx.on_next_frame(window, move |ws, window, cx| {
        if covered(ws, cx) {
            return;
        }
        let now = area(ws, target, window);
        let drawn = ui(ws).shown.as_ref().map(|shown| shown.at);
        if now.is_none() {
            // What it was about is gone.
            close(ws, cx);
        } else if drawn.is_some_and(|drawn| drawn != now) {
            cx.notify();
        }
    });
}

#[cfg(test)]
#[path = "tips_tests.rs"]
mod tests;
