use crate::model::{MessageRole, ReadingWidth, TranscriptMessage, TranscriptState};
use crate::view::render_transcript;
use gpui::{Context, IntoElement, Render, TestAppContext, VisualTestContext, Window, size};
use wings_ui::{Theme, scale};

#[gpui::test]
fn compact_inset_follows_the_window_not_the_pane(cx: &mut TestAppContext) {
    struct Chat(TranscriptState);
    impl Render for Chat {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            render_transcript(&self.0, &Theme::dark(), |_, _, _| {})
        }
    }

    // The rail can leave the same amount of room in a wider window.
    for (narrow, policy, zoom, edge) in [
        (false, ReadingWidth::Comfortable, 1., 36.),
        (true, ReadingWidth::Comfortable, 1., 28.),
        (true, ReadingWidth::Full, 1.25, 28.),
    ] {
        scale::set_interface_scale(zoom);
        let mut state = TranscriptState {
            reading_width: policy,
            ..Default::default()
        };
        state.prompt_ui.narrow = narrow;
        state.messages.push(TranscriptMessage {
            id: "answer".into(),
            role: MessageRole::Assistant,
            content: "The bridge is open.".into(),
            ..Default::default()
        });
        let pane = size(scale::px(584.), scale::px(400.));
        let win = cx.open_window(pane, |_, _| Chat(state));
        let mut v = VisualTestContext::from_window(win.into(), cx);
        v.run_until_parked();
        let bounds = v.debug_bounds("transcript-assistant-message").unwrap();
        assert_eq!(bounds.left(), scale::px(edge));
        assert_eq!(bounds.right(), pane.width - scale::px(edge));
    }
    scale::set_interface_scale(1.);
}

#[test]
fn equal_stage_width_retires_old_heights_when_the_window_changes_class() {
    use crate::windowing::{BLOCK_THRESHOLD, Viewport, WindowMetrics, begin_window_frame};
    use gpui::ListOffset;
    use scale::px;

    let mut state = TranscriptState::default();
    for i in 0..BLOCK_THRESHOLD {
        state.messages.push(TranscriptMessage {
            role: MessageRole::Assistant,
            id: format!("reply-{i}"),
            content: "Walking along the river bank. ".repeat(8),
            ..Default::default()
        });
    }
    let viewport = Viewport {
        size: size(px(584.), px(280.)),
        anchor: Some(ListOffset::default()),
    };
    for narrow in [false, true] {
        state.prompt_ui.narrow = narrow;
        let metrics = WindowMetrics::new();
        metrics.record_slot_heights(viewport.size.width, &[84.; BLOCK_THRESHOLD]);
        let draw = |state: &TranscriptState| {
            let _frame = begin_window_frame(&metrics, state, viewport);
            metrics.last_slice().unwrap()
        };
        assert!(draw(&state).is_virtualized());
        state.prompt_ui.narrow = !narrow;
        assert!(!draw(&state).is_virtualized());
    }
}
