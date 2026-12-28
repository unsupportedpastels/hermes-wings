//! What the wake word's switch says: the phrase the gateway listens for, or why it does not.

use gpui::{App, Context, Global};

use crate::workspace::WingsWorkspace;

/// Longest phrase shown.
const MAX_CHARS: usize = 40;
/// Simply off, which is no problem to report.
pub(crate) const OFF: &str = "The wake word is turned off on this server";

#[derive(Default)]
struct WakeWords {
    phrase: String,
    notice: String,
}

impl Global for WakeWords {}

/// Remembers what `wake.status` or `wake.start` reported. Silence keeps the last answer.
pub(crate) fn note(phrase: Option<&str>, cx: &mut App) {
    let words: Vec<&str> = phrase.unwrap_or_default().split_whitespace().collect();
    let phrase: String = words.join(" ").chars().take(MAX_CHARS).collect();
    if !phrase.is_empty() {
        cx.default_global::<WakeWords>().phrase = phrase;
    }
}

/// Remembers what is wrong, or with `None` that nothing is, and hands it back.
pub(crate) fn explain(problem: Option<String>, cx: &mut App) -> Option<String> {
    let notice = problem.clone().filter(|why| why != OFF).unwrap_or_default();
    cx.default_global::<WakeWords>().notice = notice;
    problem
}

pub(crate) fn reason_text(reason: Option<&str>, hint: Option<&str>) -> String {
    if let Some(hint) = hint.map(str::trim).filter(|h| !h.is_empty()) {
        return hint.to_owned();
    }
    match reason.map(str::trim).unwrap_or_default() {
        "" | "unavailable" => "The wake word is unavailable on this server",
        "disabled" => OFF,
        "disabled_for_surface" => "The wake word is set to another surface (wake_word.surface)",
        "owned" | "not_owner" => "Another surface owns the listener",
        "disabled_elsewhere" => "The wake word was turned off on another surface",
        "unheard" => "No wake phrase can be heard",
        other => other,
    }
    .to_owned()
}

fn clean_notice(ws: &WingsWorkspace, raw: &str, cx: &Context<'_, WingsWorkspace>) -> String {
    if raw.is_empty() {
        String::new()
    } else {
        ws.sanitize_toast_err(raw, cx).unwrap_or_default()
    }
}

/// Whether a window's projected wake-word state lags the shared app globals.
pub(crate) fn is_stale(
    ws: &WingsWorkspace,
    on: bool,
    pending: bool,
    cx: &Context<'_, WingsWorkspace>,
) -> bool {
    let composer = &ws.workspace.composer;
    if composer.wake_word_enabled != on || composer.wake_word_pending != pending {
        return true;
    }
    let (phrase, raw_notice) = cx
        .try_global::<WakeWords>()
        .map_or(("", ""), |w| (w.phrase.as_str(), w.notice.as_str()));
    composer.wake_phrase != phrase || composer.wake_notice != clean_notice(ws, raw_notice, cx)
}

pub(crate) fn project(
    ws: &mut WingsWorkspace,
    on: bool,
    pending: bool,
    cx: &mut Context<'_, WingsWorkspace>,
) {
    let words = cx.default_global::<WakeWords>();
    let (phrase, raw_notice) = (words.phrase.clone(), words.notice.clone());
    let notice = clean_notice(ws, &raw_notice, cx);
    let composer = &mut ws.workspace.composer;
    composer.wake_word_enabled = on;
    composer.wake_word_pending = pending;
    (composer.wake_phrase, composer.wake_notice) = (phrase, notice);
}
