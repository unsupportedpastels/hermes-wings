//! Deliver a transcription to the editor that owned the capture. The window's
//! dormant flat composer knows neither the split draft nor its IME marks.
use super::*;

pub(super) fn deliver_words(ws: &mut Ws, t: &str, next: Next, cx: &mut Cx<'_>) {
    if ws.composer_input.read(cx).marked_range().is_some() {
        // New IME composition started in flight; keep both inputs until a fresh Send.
        ws.composer_input
            .update(cx, |i, cx| i.append_dictation_while_marked(t, cx));
    } else {
        let input = ws.composer_input.read(cx).text();
        let cur = &ws.workspace.composer.text;
        let draft = if cur.is_empty() { input } else { cur };
        ws.workspace.composer.text = append_transcript(draft, t);
        ws.flush_live_draft(cx);
        ws.sync_composer_input(cx);
        if next == Next::Send {
            ws.handle_composer_action(ComposerAction::Submit, cx);
        }
    }
    cx.notify();
}

#[cfg(test)]
pub(crate) fn begin_test_dictation(ws: &mut Ws, cx: &mut Cx<'_>) {
    let target = VoiceTarget::capture(ws);
    let _ = begin_in_flight(ws, target, true);
    ws.voice.sync_dictation_guard(cx);
    ws.workspace.composer.voice_active = true;
}

#[cfg(test)]
pub(crate) fn finish_test_dictation(ws: &mut Ws, text: &str, cx: &mut Cx<'_>) {
    let target = ws.voice.target.clone().unwrap();
    ws.voice.next = Next::Send;
    finish_transcription(
        ws,
        ws.voice.generation,
        &target,
        "",
        Some(Ok(text.into())),
        cx,
    );
}
