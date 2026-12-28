//! Lets the starter lines take turns in the message box of an untouched, empty chat
//! (`placeholderStopped` in `portal-composer.tsx`). The input itself keeps the time.

use gpui::Context;
use wings_i18n::templates;

use crate::live_project::session_switch::is_landing_stage;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

pub(crate) fn sync(ws: &WingsWorkspace, cx: &mut Context<'_, WingsWorkspace>) {
    let composer = &ws.workspace.composer;
    let resting = is_landing_stage(&ws.workspace.transcript, false)
        && ws.options.state_preset.is_none()
        && composer.text.is_empty()
        && composer.attachments.is_empty()
        && !composer.busy
        && !composer.voice_active
        && !composer.transcribing
        && composer.voice.talk.is_none()
        && composer.active_prompt_suggestion().is_none();
    let name = ws.workspace.transcript.agent_name.trim();
    let unnamed = name.is_empty() || name.eq_ignore_ascii_case("default");
    let name = if unnamed { "Hermes" } else { name };
    let view = displayed_view_id(ws).unwrap_or(0);
    let scope = resting.then_some((view, name));
    if ws.composer_input.read(cx).hints_differ(scope) {
        ws.composer_input.update(cx, |input, cx| {
            input.cycle_hints(scope, templates::starter_lines, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{AppContext, TestAppContext};
    use wings_composer::ComposerInput;
    use wings_i18n::templates::starter_lines;

    #[gpui::test]
    fn lines_take_turns_until_the_box_is_touched(cx: &mut TestAppContext) {
        let input = cx.new(|cx| ComposerInput::new("Ask Ada anything", false, cx));
        let set = |view: Option<u64>, cx: &mut TestAppContext| {
            let scope = view.map(|view| (view, "Ada"));
            input.update(cx, |input, cx| input.cycle_hints(scope, starter_lines, cx));
        };
        let after = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_millis(9_600));
            cx.run_until_parked();
            input.read_with(cx, |input, _| input.hint_text().to_string())
        };
        let (first, second) = ("Ask Ada anything", "Give Ada a task");
        set(Some(1), cx);
        assert_eq!(after(cx), second);
        assert_eq!(after(cx), "Automate something with Ada");
        assert_eq!(after(cx), first);
        assert_eq!(after(cx), second);
        set(None, cx);
        assert_eq!(after(cx), first);
        // The same chat never starts again; another one does.
        set(Some(1), cx);
        assert_eq!(after(cx), first);
        set(Some(2), cx);
        assert_eq!(after(cx), second);
        // A prompt suggestion takes the place of the lines.
        input.update(cx, |input, cx| input.set_placeholder("Next step", cx));
        assert_eq!(after(cx), "Next step");
    }
}
