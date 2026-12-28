//! Render-time consistency check and workspace-level `Tab` guard shared between
//! [`super`] and [`crate::workspace::WingsWorkspace`].

use std::borrow::Cow;

use gpui::{App, Context, Focusable, Window};
use wings_composer::model::ComposerState;
use wings_protocol::core::{Client, Phase, Tab};

use crate::live_client::LiveState;
use crate::workspace::WingsWorkspace;

/// Evaluates all nine suppression flags for `tab` in the current `client` and `live` state.
pub(crate) fn block_flags(
    client: &Client,
    tab: &Tab,
    live: &LiveState,
    cp: &ComposerState,
) -> super::SuggestionBlockFlags {
    super::SuggestionBlockFlags {
        awaiting_input: tab.secret_waiting || !tab.chat.questions.is_empty(),
        blocking_prompt: tab.attention(),
        compacting: tab.chat.is_compacting(),
        voice_busy: cp.voice_active || cp.transcribing,
        input_disabled: client.phase_for(tab) != Phase::Online || tab.retry,
        queue_edit: tab.queue.editing.is_some(),
        session_loading: client.opening_tab(tab.view_id) || tab.history.is_loading(),
        voice_conversation_active: false,
        autopredict_disabled: live.composer_autopredict_disabled,
    }
}

/// Returns the composer snapshot for rendering, hiding `prompt_suggestion` whenever an overlay
/// blocks it or the live `ComposerInput` cannot currently accept it on `Tab`.
pub(crate) fn composer_for_render_checked<'a>(
    ws: &'a WingsWorkspace,
    cx: &App,
) -> Cow<'a, ComposerState> {
    let mut cp = super::composer_for_render(ws);
    if cp.prompt_suggestion.is_some() && !ws.composer_input.read(cx).can_accept_prompt_suggestion()
    {
        cp.to_mut().prompt_suggestion = None;
    }
    cp
}

/// Guards workspace-level plain `Tab` focus movement so focus never jumps away from the composer
/// while a prompt suggestion or history ghost is visible.
pub(crate) fn handle_fallback_tab(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws
        .composer_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window)
    {
        return false;
    }
    let (ineligible, visible) = {
        let input = ws.composer_input.read(cx);
        let skip = input.is_single_line()
            || input.is_masked()
            || input.completion_open()
            || input.marked_range().is_some();
        let vis = input.painted_prompt_suggestion() || input.history_ghost_acceptable();
        (skip, vis)
    };
    if ineligible {
        return false;
    }
    if super::accept(ws, Some(window), cx) || visible {
        window.prevent_default();
        cx.stop_propagation();
        return true;
    }
    false
}

#[cfg(test)]
#[path = "prompt_suggestion_tab_tests.rs"]
mod tests;
