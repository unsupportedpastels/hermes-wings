use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, px, size,
};
use std::rc::Rc;
use wings_ui::Theme;

use crate::approval_state::ApprovalCardModel;
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::view::render_transcript;

struct ApprovalRig {
    state: TranscriptState,
}

impl Render for ApprovalRig {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::dark();
        div()
            .size_full()
            .child(render_transcript(&self.state, &theme, |_, _, _| {}))
    }
}

#[gpui::test]
fn approval_card_mounts_below_assistant_footer_band(cx: &mut TestAppContext) {
    let mut msg = TranscriptMessage {
        id: "a1".into(),
        role: MessageRole::Assistant,
        content: "Please allow this command.".into(),
        approval: Some(ApprovalCardModel::command_card(
            "req-1",
            "cargo test",
            "Run tests",
        )),
        ..TranscriptMessage::default()
    };
    msg.facts.read_aloud = crate::turn_facts::ReadAloud::Ready;
    let mut state = TranscriptState::default();
    state.messages.push(msg);
    let _ = Rc::new(());

    let win = cx.add_window(|_, _| ApprovalRig { state });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(900.0), px(700.0)));
    vcx.run_until_parked();
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();

    let footer_host = vcx
        .debug_bounds("transcript-assistant-message")
        .expect("assistant message host");
    let card = vcx
        .debug_bounds("approval-command")
        .expect("approval command");
    let gap = card.top() - footer_host.bottom();
    assert!(
        gap >= px(crate::message_actions::ASSISTANT_ACTION_BAR_HEIGHT_PX),
        "approval card top {:?} overlaps assistant footer band bottom {:?} (gap {:?})",
        card.top(),
        footer_host.bottom(),
        gap
    );
}
