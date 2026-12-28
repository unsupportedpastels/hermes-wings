//! A scheduled job's report reads as a reply, and pictures keep their place when a reply is stored.
use gpui::{ParentElement, Styled, TestAppContext, VisualTestContext, Window, div, px};
use wings_transcript::model::{MessageRole, TranscriptMessage, TranscriptState};
use wings_transcript::render_transcript_with_scroll;
use wings_ui::Theme;

struct View(TranscriptState);

impl gpui::Render for View {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let view = render_transcript_with_scroll(&self.0, None, &Theme::light(), |_, _, _| {});
        div().w(px(900.0)).h(px(700.0)).child(view)
    }
}

/// Whether `msg` is drawn as a report, and whether as a user bubble.
fn drawn(msg: TranscriptMessage, cx: &mut TestAppContext) -> (bool, bool) {
    let mut state = TranscriptState::default();
    state.messages.push(msg);
    let win = cx.add_window(|_, _| View(state));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    let report = v.debug_bounds("transcript-scheduled-report").is_some();
    (report, v.debug_bounds("transcript-user-message").is_some())
}

fn message(role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: "r1".into(),
        role,
        content: content.into(),
        ..Default::default()
    }
}

#[gpui::test]
fn a_report_is_drawn_as_a_report_and_a_prompt_as_a_prompt(cx: &mut TestAppContext) {
    crate::install_test_guards();
    let sent = message(MessageRole::User, "[Cron delivery: Weather]\n**Sunny**");
    assert_eq!(drawn(sent, cx), (true, false));
    assert_eq!(drawn(message(MessageRole::User, "Hi"), cx), (false, true));
    let mut run = message(MessageRole::System, "background agent work finished");
    run.notice_kind = Some("async_delegation_complete".into());
    let detail =
        "Cron job 'Brief' (j1) finished its manual run.\nResult: ok\n--- JOB OUTPUT ---\n# Hi";
    run.notice_detail = Some(detail.into());
    assert_eq!(drawn(run, cx), (true, false));
}
