//! Keyboard navigation for the active Clarify question card.
//!
//! Mirrors Desktop's `use-clarify-keys.ts`, `use-clarify-keys-handlers.ts`, and
//! `composer-focus-keys.ts`:
//! - Only listens when a Clarify card is visible in the active Chats transcript,
//!   no blocking overlay/menu is open, and focus sits on the workspace root (`ws.focus`)
//!   — never while the composer, Clarify "Other" input, find bar, sidebar search,
//!   rename/connect input, or any other focused control owns keys.
//! - `ArrowDown` / `ArrowUp` move the cursor across `choices` + `Other` (wrapping),
//!   clearing any prior single-select staged pick (`use-clarify-keys.ts:125-127`).
//! - `1..=9` and `a..=z` within `0..choices.len() + 1` pick/toggle that choice or focus
//!   `Other`. Out-of-range keys return `false` so they fall through untouched.
//! - `Enter` picks an unstaged choice, toggles a multi-select choice, focuses `Other`,
//!   or advances/confirms once a single-select row is already staged.

use gpui::{Context, Focusable, KeyDownEvent, Window};
use wings_protocol::core::ClarifyQuestionItem;
use wings_shell::model::NavDestination;
use wings_transcript::clarify_slot::{
    clarify_submit_answer, decode_clarify_state, encode_clarify_pick, sync_single_other_selection,
};
use wings_transcript::model::{ClarifyCardModel, TranscriptAction};

use crate::clarify_input_glue;
use crate::menu_gate;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_glue as gc;

/// Returns the visible, unanswered Clarify card in the active transcript, if any.
fn active_card(ws: &Ws) -> Option<&ClarifyCardModel> {
    if ws.shell.active_nav != NavDestination::Chats || ws.show_connect() || gc::has_active_room(ws)
    {
        return None;
    }
    ws.workspace
        .transcript
        .messages
        .iter()
        .rev()
        .find_map(|m| m.clarify.as_ref())
}

/// Returns the current `(question, row)` cursor when it matches the active card.
pub(crate) fn with_render_cursor<R>(ws: &Ws, f: impl FnOnce() -> R) -> R {
    let cursor = active_card(ws).and_then(|card| {
        ws.clarify_slot
            .cursor
            .as_ref()
            .filter(|(cid, _, _)| cid == &card.id)
            .map(|(_, qi, ri)| (*qi, *ri))
    });
    wings_transcript::clarify_slot::with_cursor(cursor, f)
}

/// Clears the clarify cursor if it belongs to `card_id`.
pub(crate) fn clear_cursor_for(ws: &mut Ws, card_id: &str) {
    if ws
        .clarify_slot
        .cursor
        .as_ref()
        .is_some_and(|(c, _, _)| c == card_id)
    {
        ws.clarify_slot.cursor = None;
    }
}

fn foreign_focus(ws: &Ws, window: &Window, cx: &Context<Ws>) -> bool {
    let inputs = [
        &ws.composer_input,
        &ws.rename_input,
        &ws.gateway_input,
        &ws.token_input,
        &ws.clarify_input,
        &ws.prompts.input,
        &ws.find.input,
        &ws.browser_pane.url_input,
        &ws.group_chats.search_input,
        &ws.group_chats.name_input,
    ];
    if inputs.iter().any(|i| i.focus_handle(cx).is_focused(window))
        || ws.clarify_slot.target.is_some()
        || ws.workspace.sidebar.search_focused
        || ws.workspace.composer.focused
        || menu_gate::any_surface(
            ws,
            window,
            cx,
            menu_gate::BLOCKING | menu_gate::APPROVAL_COVER,
        )
    {
        return true;
    }
    // Match `focusOwnsKeys` (`use-clarify-keys-handlers.ts:10-34`): only listen when
    // focus is on the workspace root (the GPUI equivalent of `document.body`), never
    // when another interactive button, trigger, or split input holds focus.
    window.focused(cx).as_ref() != Some(&ws.focus)
}

fn shortcut_index(key: &str, key_char: Option<&str>) -> Option<usize> {
    let text = key_char.unwrap_or(key);
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ('1'..='9').contains(&ch) {
        return Some((ch as usize) - ('1' as usize));
    }
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return Some((lower as usize) - ('a' as usize));
    }
    None
}

fn staged_choices(ws: &Ws, card: &ClarifyCardModel, q: &ClarifyQuestionItem) -> Vec<String> {
    let Some(raw) = ws.workspace.transcript.clarify_selections.get(&card.id) else {
        return Vec::new();
    };
    match decode_clarify_state(raw) {
        Some(entries) => entries
            .into_iter()
            .find(|(k, _)| k == &q.qid)
            .map_or_else(Vec::new, |(_, v)| v),
        None if card.questions.len() == 1 && !raw.is_empty() => vec![raw.clone()],
        None => Vec::new(),
    }
}

fn is_question_staged(ws: &Ws, card: &ClarifyCardModel, q: &ClarifyQuestionItem) -> bool {
    if !staged_choices(ws, card, q).is_empty() {
        return true;
    }
    ws.workspace
        .transcript
        .clarify_drafts
        .get(&(card.id.clone(), q.qid.clone()))
        .is_some_and(|d| !d.trim().is_empty())
}

fn is_row_staged(ws: &Ws, card: &ClarifyCardModel, q: &ClarifyQuestionItem, row: usize) -> bool {
    match q.choices.get(row) {
        Some(choice) => staged_choices(ws, card, q).iter().any(|s| s == choice),
        None => false,
    }
}

fn is_open_question(ws: &Ws, card: &ClarifyCardModel, q: &ClarifyQuestionItem) -> bool {
    !q.multi_select && !is_question_staged(ws, card, q)
}

fn pick_action(card: &ClarifyCardModel, q: &ClarifyQuestionItem, choice: &str) -> TranscriptAction {
    let structured = q.multi_select || card.questions.len() > 1;
    let payload = if structured {
        encode_clarify_pick(&q.qid, choice, q.multi_select)
    } else {
        choice.to_owned()
    };
    TranscriptAction::SelectClarify(card.id.clone(), payload)
}

fn next_unstaged(ws: &Ws, card: &ClarifyCardModel, from: usize) -> Option<usize> {
    let len = card.questions.len();
    (1..len)
        .map(|off| (from + off) % len)
        .find(|&idx| is_open_question(ws, card, &card.questions[idx]))
}

fn apply_pick(
    ws: &mut Ws,
    card: &ClarifyCardModel,
    qi: usize,
    ci: usize,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let Some(q) = card.questions.get(qi) else {
        return;
    };
    let Some(choice) = q.choices.get(ci) else {
        return;
    };
    let act = pick_action(card, q, choice);
    ws.handle_transcript_action(act, cx);
    let next = if q.multi_select {
        None
    } else {
        next_unstaged(ws, card, qi)
    };
    if let Some(n) = next
        && card.questions[n].choices.is_empty()
    {
        ws.clarify_slot.cursor = Some((card.id.clone(), n, 0));
        clarify_input_glue::focus(
            ws,
            card.id.clone(),
            card.questions[n].qid.clone(),
            Some(window),
            cx,
        );
        return;
    }
    ws.clarify_slot.cursor = Some(match next {
        Some(n) => (card.id.clone(), n, 0),
        None => (card.id.clone(), qi, ci),
    });
}

fn advance(ws: &mut Ws, card: &ClarifyCardModel, window: &mut Window, cx: &mut Context<Ws>) {
    if let Some(next) = card
        .questions
        .iter()
        .position(|q| is_open_question(ws, card, q))
    {
        ws.clarify_slot.cursor = Some((card.id.clone(), next, 0));
        if card.questions[next].choices.is_empty() {
            clarify_input_glue::focus(
                ws,
                card.id.clone(),
                card.questions[next].qid.clone(),
                Some(window),
                cx,
            );
        }
        return;
    }
    let selected = ws
        .workspace
        .transcript
        .clarify_selections
        .get(&card.id)
        .map(String::as_str);
    let drafts = &ws.workspace.transcript.clarify_drafts;
    if let Some(answer) = clarify_submit_answer(card, selected, drafts) {
        ws.clarify_slot.cursor = None;
        ws.handle_transcript_action(TranscriptAction::AnswerClarify(card.id.clone(), answer), cx);
    }
}

/// Submits the active Clarify card when `clarify_submit_answer` is ready
/// (`answeredCount > 0`, matching Desktop `clarify/pending.tsx:194-195`).
fn try_submit_card(ws: &mut Ws, card: &ClarifyCardModel, from_input: bool, cx: &mut Context<Ws>) {
    let selected = ws
        .workspace
        .transcript
        .clarify_selections
        .get(&card.id)
        .map(String::as_str);
    let drafts = &ws.workspace.transcript.clarify_drafts;
    let Some(answer) = clarify_submit_answer(card, selected, drafts) else {
        return;
    };
    ws.clarify_slot.cursor = None;
    if from_input {
        clarify_input_glue::deactivate(ws, None, cx);
    }
    ws.handle_transcript_action(TranscriptAction::AnswerClarify(card.id.clone(), answer), cx);
}

/// Handles `Cmd/Ctrl+Enter` (`ComposerInputEvent::Queue`) from the inline Clarify
/// text field, matching Desktop `clarify/submit-shortcut.ts`.
pub(crate) fn submit_from_input(ws: &mut Ws, text: &str, cx: &mut Context<Ws>) {
    let Some((card_id, qid)) = ws.clarify_slot.target.clone() else {
        return;
    };
    clarify_input_glue::apply_draft_change(ws, &card_id, &qid, text);
    let Some(card) = ws
        .workspace
        .transcript
        .messages
        .iter()
        .filter_map(|m| m.clarify.as_ref())
        .find(|c| c.id == card_id)
        .cloned()
    else {
        clarify_input_glue::clear(ws, None, cx);
        return;
    };
    try_submit_card(ws, &card, true, cx);
    cx.notify();
}

/// Handles `ArrowUp`, `ArrowDown`, `1..=9` / `a..=z`, `Enter`, and `Cmd/Ctrl+Enter`
/// for the active Clarify card.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let (key, m) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    let mod_enter = key == "enter"
        && (m.platform || m.control)
        && !m.alt
        && !m.shift
        && !m.function
        && !event.keystroke.is_ime_in_progress();
    if (!mod_enter && (m.platform || m.control || m.alt || m.function))
        || foreign_focus(ws, window, cx)
    {
        return false;
    }
    let Some(card) = active_card(ws).cloned() else {
        return false;
    };
    if card.questions.is_empty() {
        return false;
    }
    if mod_enter {
        if !event.is_held {
            try_submit_card(ws, &card, false, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        return true;
    }
    let (cur_q, cur_r) = match ws.clarify_slot.cursor.as_ref() {
        Some((cid, qi, ri)) if cid == &card.id => (*qi, *ri),
        _ => (0, 0),
    };
    let qi = cur_q.min(card.questions.len() - 1);
    let q = &card.questions[qi];
    let choices_len = q.choices.len();
    let item_count = choices_len + 1; // +1 for the "Other" row (`use-clarify-keys.ts:38`).
    let row = cur_r.min(item_count - 1);
    let key = event.keystroke.key.as_str();

    match key {
        "down" | "up" if !m.shift => {
            if choices_len == 0 {
                return false;
            }
            if !q.multi_select {
                sync_single_other_selection(
                    &mut ws.workspace.transcript,
                    &card.id,
                    &q.qid,
                    "",
                    card.questions.len() > 1,
                );
            }
            let next_row = if key == "down" {
                (row + 1) % item_count
            } else {
                (row + item_count - 1) % item_count
            };
            ws.clarify_slot.cursor = Some((card.id, qi, next_row));
            cx.stop_propagation();
            cx.notify();
            true
        }
        "enter" if !m.shift => {
            if event.is_held {
                cx.stop_propagation();
                return true;
            }
            if q.multi_select && row < choices_len {
                apply_pick(ws, &card, qi, row, window, cx);
            } else if is_row_staged(ws, &card, q, row) {
                advance(ws, &card, window, cx);
            } else if row < choices_len {
                apply_pick(ws, &card, qi, row, window, cx);
            } else {
                ws.clarify_slot.cursor = Some((card.id.clone(), qi, choices_len));
                clarify_input_glue::focus(ws, card.id, q.qid.clone(), Some(window), cx);
            }
            cx.stop_propagation();
            cx.notify();
            true
        }
        _ => {
            let Some(idx) = shortcut_index(key, event.keystroke.key_char.as_deref()) else {
                return false;
            };
            if idx < choices_len {
                if !event.is_held {
                    apply_pick(ws, &card, qi, idx, window, cx);
                }
            } else if idx == choices_len {
                if !event.is_held {
                    ws.clarify_slot.cursor = Some((card.id.clone(), qi, choices_len));
                    clarify_input_glue::focus(ws, card.id, q.qid.clone(), Some(window), cx);
                }
            } else {
                return false;
            }
            cx.stop_propagation();
            cx.notify();
            true
        }
    }
}

#[cfg(test)]
#[path = "clarify_keys_tests.rs"]
mod tests;
