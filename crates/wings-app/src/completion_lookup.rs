//! Asks the chat's gateway what can follow `/` and `@` in the message box
//! (`use-live-completion-adapter.ts`, `use-slash-completions.ts`, `use-at-completions.ts`).
//!
//! Only typing asks: one request once the typing pauses, none for a text that was already
//! answered, and none while a command's own words are typed that had no suggestions before.
//! Moving the caret, streaming and switching chats cost nothing. Until the answer is here the
//! earlier list stays, narrowed to what was typed.

use std::time::Duration;

#[path = "emoji_names.rs"]
pub(crate) mod emoji_names;

use gpui::{BorrowAppContext, Context};
use wings_composer::model::{CompletionItem, CompletionKind, ComposerState};
use wings_composer::view::completion_popover::detect_trigger;
use wings_protocol::core::mentions::MentionItem;
use wings_protocol::core::{Client, Phase, Tab};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

/// Desktop's `debounceMs`.
pub(crate) const PAUSE: Duration = Duration::from_millis(60);

/// What to ask for the text before `caret`, when the gateway has not answered it yet.
pub(crate) fn question(cp: &ComposerState, caret: usize) -> Option<char> {
    let active = detect_trigger(&cp.text, caret)?;
    let answers = &cp.completion_answers;
    if active.trigger == ':' {
        return None;
    }
    if active.trigger == '@' {
        let known = answers.at.as_ref();
        return known
            .is_none_or(|(query, _)| query != active.query)
            .then_some('@');
    }
    // The gateway completes the whole message, so only at its end.
    if active.range.start > 0 || caret != cp.text.len() {
        return None;
    }
    let known = answers.slash.as_deref();
    let silent = known.is_some_and(|before| {
        cp.slash_catalog.is_empty() && before.contains(' ') && cp.text.starts_with(before)
    });
    (known != Some(cp.text.as_str()) && !silent).then_some('/')
}

/// Retire the outgoing list and debounce even if the drafts match. Projection
/// may already have populated the destination's answers before draft restore.
pub(crate) fn handoff(ws: &mut WingsWorkspace, generation: u64, cx: &Context<WingsWorkspace>) {
    ws.suggestion_sync.2 = None;
    let view = displayed_view_id(ws);
    let cp = &mut ws.workspace.composer;
    cp.dismiss_completions();
    cp.completion_cursor = 0;
    if generation != ws.live.connection_generation || view != Some(cp.completion_answers.view) {
        let emoji = std::mem::take(&mut cp.completion_answers.emoji);
        cp.completion_answers = Default::default();
        cp.completion_answers.emoji = emoji;
        cp.slash_catalog.clear();
        cp.catalog_sync_fp = None;
        if let Some(c) = cx.try_global::<Pcg>()
            && let Some(tab) = displayed_tab(&c.0, view)
        {
            crate::prompt_suggestion_glue::slash_at_glue::project_completion_catalogs(
                &c.0, tab, cp,
            );
        }
    }
}

/// The text of the message box changed. Call before the list is refreshed.
pub(crate) fn edited(ws: &mut WingsWorkspace, cx: &mut Context<'_, WingsWorkspace>) {
    let caret = ws.composer_input.read(cx).cursor_offset();
    let online = ws.is_live_mode()
        && cx.try_global::<Pcg>().is_some_and(|g| {
            let tab = displayed_tab(&g.0, displayed_view_id(ws));
            tab.is_some_and(|tab| g.0.phase_for(tab) == Phase::Online)
        });
    emoji_names::follow(ws, caret, cx);
    let asked = question(&ws.workspace.composer, caret).filter(|_| online);
    let answers = &mut ws.workspace.composer.completion_answers;
    (answers.waiting, answers.sent) = (asked.is_some(), false);
    // Replacing the task cancels the one of the previous key.
    ws.suggestion_sync.2 = asked.map(|trigger| {
        cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = ws.update(cx, |ws, cx| ask(ws, trigger, cx));
        })
    });
}

fn ask(ws: &mut WingsWorkspace, trigger: char, cx: &mut Context<'_, WingsWorkspace>) {
    let displayed = displayed_view_id(ws);
    let caret = ws.composer_input.read(cx).cursor_offset();
    let text = &ws.workspace.composer.text;
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let Some((at, before)) = focus_displayed_view_guard(c, displayed) else {
            return;
        };
        c.tabs[at].draft.clone_from(text);
        if trigger == '@' {
            c.complete_at(caret);
        } else {
            c.complete_slash();
        }
        restore_view_guard(c, before);
    });
    ws.workspace.composer.completion_answers.sent = true;
    ws.project_client_now(cx);
    cx.notify();
}

fn mention(item: &MentionItem) -> CompletionItem {
    let bare = item.insert.strip_prefix("@folder:");
    let bare = bare.or_else(|| item.insert.strip_prefix("@file:"));
    let bare = bare.unwrap_or(item.insert.trim_start_matches('@'));
    let (kind, insert) = if item.is_starter {
        (CompletionKind::Ref, item.insert.clone())
    } else if item.is_folder {
        let folder = bare.trim_end_matches('/');
        (CompletionKind::Folder, format!("@folder:{folder}"))
    } else if item.kind == "file" {
        (CompletionKind::File, format!("@file:{bare}"))
    } else if item.kind == "agent" {
        (CompletionKind::Agent, item.insert.clone())
    } else {
        (CompletionKind::Ref, item.insert.clone())
    };
    CompletionItem {
        trigger: '@',
        insert,
        label: item.label.clone(),
        description: (!item.detail.is_empty()).then(|| item.detail.clone()),
        kind,
    }
}

/// Takes the chat's answers over. `true` when the list may look different now.
pub(crate) fn project(client: &Client, tab: &Tab, cp: &mut ComposerState) -> bool {
    let answers = &mut cp.completion_answers;
    let mut changed = false;
    if answers.view != tab.view_id {
        // A pending request may retain earlier commands only in its own chat.
        cp.slash_catalog.clear();
        let emoji = std::mem::take(&mut answers.emoji);
        *answers = Default::default();
        (answers.view, answers.emoji) = (tab.view_id, emoji);
        changed = true;
    }
    let mentions = &tab.mentions;
    if !tab.slash.waiting() && answers.slash.as_deref() != tab.slash.answered() {
        answers.slash = tab.slash.answered().map(str::to_owned);
        changed = true;
    }
    let current = mentions.binding == tab.binding;
    if mentions.active && current && !mentions.loading {
        let known = answers
            .at
            .as_ref()
            .map(|(query, items)| (query.as_str(), items));
        let found: Vec<_> = mentions.rows.iter().map(mention).collect();
        if known != Some((mentions.query.as_str(), &found)) {
            answers.at = Some((mentions.query.clone(), found));
            changed = true;
        }
    }
    let looking = tab.slash.waiting() || mentions.active && mentions.loading;
    let over = answers.sent && !looking || client.phase_for(tab) != Phase::Online;
    if answers.waiting && over {
        answers.waiting = false;
        changed = true;
    }
    changed
}

#[cfg(test)]
#[path = "completion_lookup_tests.rs"]
mod tests;
