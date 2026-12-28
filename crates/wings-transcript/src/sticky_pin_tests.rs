//! Compare the real pinned band while its prompt is mounted and after it leaves overscan.

use std::rc::Rc;

use gpui::{
    Context, Entity, EntityId, InteractiveElement, IntoElement, ListOffset, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, TestAppContext, VisualTestContext, Window,
    div, point, size,
};
use wings_ui::{Theme, scale::px, work};

use super::{Viewport, WindowMetrics};
use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use crate::model::{
    MessageAttachment, MessageRole, TranscriptAction, TranscriptMessage, TranscriptState,
};
use crate::prompt_editor::{PromptEditorSlot, with_prompt_editor};

struct Chat {
    state: TranscriptState,
    scroll: ScrollHandle,
    metrics: WindowMetrics,
    mount: Rc<EntityId>,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = Viewport {
            size: self.scroll.bounds().size,
            anchor: Some(ListOffset {
                item_ix: 0,
                offset_in_item: -self.scroll.offset().y,
            }),
        };
        let editor = self
            .state
            .prompt_ui
            .editing
            .clone()
            .map(|id| PromptEditorSlot {
                id,
                mount: Rc::downgrade(&self.mount),
                input: div().h(px(90.)).child("Revised text").into_any_element(),
                added: vec![],
                added_previews: vec![],
                can_send: true,
                is_composing: Box::new(|_| false),
                wrap: None,
            });
        let chat = cx.weak_entity();
        let transcript = with_prompt_editor(editor, || {
            render_transcript_with_clarify_input_windowed(
                &self.state,
                Some((view, &self.metrics)),
                None,
                None,
                None,
                &Theme::dark(),
                move |action, _, cx| {
                    chat.update(cx, |chat, cx| {
                        let ui = &mut chat.state.prompt_ui;
                        match action {
                            TranscriptAction::TogglePromptPin => ui.unpinned = !ui.unpinned,
                            TranscriptAction::OpenPrompt(id) => ui.editing = Some(id),
                            TranscriptAction::CancelEdit => ui.editing = None,
                            _ => return,
                        }
                        chat.state.refresh_facts();
                        cx.notify();
                    })
                    .unwrap();
                },
            )
        });
        div()
            .id("chat")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(transcript)
    }
}

fn open(
    cx: &mut TestAppContext,
    width: f32,
    attached: bool,
) -> (Entity<Chat>, &mut VisualTestContext) {
    let (chat, cx) = cx.add_window_view(|_, cx| {
        let mut state = TranscriptState::default();
        state.prompt_ui.narrow = width < 640.;
        let mut prompt = TranscriptMessage {
            id: "question".into(),
            role: MessageRole::User,
            content: "Where shall we start?".into(),
            ..Default::default()
        };
        if attached {
            // An already expanded prompt keeps the same layout fingerprint on a pin change.
            state.prompt_ui.opened.insert(prompt.id.clone());
            prompt.attachments.push(MessageAttachment {
                id: "file".into(),
                label: "outline.txt".into(),
                ..Default::default()
            });
        }
        state.messages.push(prompt);
        for i in 1..80 {
            state.messages.push(TranscriptMessage {
                id: format!("answer-{i}"),
                role: MessageRole::Assistant,
                content: format!("Step {i}"),
                ..Default::default()
            });
        }
        state.refresh_facts();
        let scroll = ScrollHandle::new();
        let metrics = WindowMetrics::new();
        metrics.set_scroll(&scroll);
        Chat {
            state,
            scroll,
            metrics,
            mount: Rc::new(cx.entity_id()),
        }
    });
    cx.simulate_resize(size(px(width), px(360.)));
    cx.run_until_parked();
    scroll(&chat, cx, 0.);
    (chat, cx)
}

fn scroll(chat: &Entity<Chat>, cx: &mut VisualTestContext, offset: f32) {
    chat.update(cx, |chat, cx| {
        chat.scroll.set_offset(point(px(0.), px(-offset)));
        cx.notify();
    });
    cx.run_until_parked();
}

// The transcript's stage also has this fill, but is taller and scrolls with the rows.
fn band(chat: &Entity<Chat>, cx: &mut VisualTestContext) -> Option<f32> {
    let view = chat.read_with(cx, |chat, _| chat.scroll.bounds());
    cx.update(|window, _| {
        let scale = window.scale_factor();
        let view = view.scale(scale);
        window
            .painted_quads()
            .into_iter()
            .find(|q| {
                q.bounds.origin == view.origin
                    && q.bounds.size.width == view.size.width
                    && q.bounds.size.height < view.size.height
                    && q.background == Theme::dark().stage_fill().into()
            })
            .map(|q| q.bounds.size.height.as_f32() / scale)
    })
}

fn offscreen(chat: &Entity<Chat>, cx: &mut VisualTestContext) -> Option<f32> {
    // Settle any hover bar before counting a scroll frame.
    cx.simulate_mouse_move(point(px(2.), px(320.)), None, Default::default());
    cx.run_until_parked();
    let before = work::so_far();
    scroll(chat, cx, 1500.);
    let after = work::so_far();
    let slice = chat.read_with(cx, |chat, _| chat.metrics.last_slice().unwrap());
    assert!(slice.is_virtualized() && slice.visible_start > 0 && slice.leading > 0.);
    let pinned = band(chat, cx);
    let built = after.rows_built - before.rows_built;
    let planned = after.rows_planned - before.rows_planned;
    eprintln!(
        "visible={}..{} built={built} planned={planned} band={pinned:?}",
        slice.visible_start, slice.visible_end
    );
    assert_eq!(planned, 0);
    assert_eq!(built, slice.rendered_count() as u64);
    pinned
}

fn pin_button(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx.debug_bounds("transcript-user-message").unwrap().center();
    cx.simulate_mouse_move(at, None, Default::default());
    cx.run_until_parked();
    let button = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn unpin_and_repin_across_overscan(cx: &mut TestAppContext) {
    let (chat, cx) = open(cx, 600., false);
    scroll(&chat, cx, 40.);
    let normal = band(&chat, cx).expect("mounted pin");
    assert_eq!(offscreen(&chat, cx), Some(normal));
    pin_button(cx, "focus-target-sticky-window-lead-user-pin");
    assert!(chat.read_with(cx, |chat, _| chat.state.messages[0].facts.unpinned));
    scroll(&chat, cx, 40.);
    assert_eq!(band(&chat, cx), None);
    let unpinned = offscreen(&chat, cx);
    scroll(&chat, cx, 0.);
    pin_button(cx, "focus-target-msg-0-question-user-pin");
    assert!(!chat.read_with(cx, |chat, _| chat.state.messages[0].facts.unpinned));
    assert_eq!(offscreen(&chat, cx), Some(normal));
    assert_eq!(unpinned, None);
}

#[gpui::test]
fn editing_does_not_restore_the_old_bubble(cx: &mut TestAppContext) {
    let (chat, cx) = open(cx, 1080., false);
    let normal = offscreen(&chat, cx).expect("leading pin");
    let at = cx.debug_bounds("transcript-user-message").unwrap().center();
    cx.simulate_click(at, Default::default());
    cx.run_until_parked();
    scroll(&chat, cx, 0.);
    assert!(cx.debug_bounds("aui_edit-composer-root").is_some());
    assert_eq!(band(&chat, cx), None);
    let editing = offscreen(&chat, cx);
    cx.simulate_resize(size(px(520.), px(360.)));
    cx.run_until_parked();
    let resized = offscreen(&chat, cx);
    assert_eq!(
        chat.read_with(cx, |c, _| c.metrics.measured_width()),
        px(520.)
    );
    scroll(&chat, cx, 0.);
    let cancel = cx
        .debug_bounds("focus-target-msg-0-question-edit-cancel")
        .unwrap();
    cx.simulate_click(cancel.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(offscreen(&chat, cx), Some(normal));
    assert_eq!((editing, resized), (None, None));
}

#[gpui::test]
fn warm_pin_change_keeps_attachments_out_of_the_band(cx: &mut TestAppContext) {
    let (chat, cx) = open(cx, 1160., true);
    let normal = offscreen(&chat, cx).expect("bubble only");
    let toggle = |cx: &mut VisualTestContext| {
        chat.update(cx, |chat, cx| {
            chat.state.prompt_ui.unpinned = !chat.state.prompt_ui.unpinned;
            assert!(chat.state.refresh_facts());
            cx.notify();
        });
        cx.run_until_parked();
    };
    toggle(cx);
    let cached = offscreen(&chat, cx);
    cx.simulate_resize(size(px(1260.), px(360.)));
    cx.run_until_parked();
    let resized = offscreen(&chat, cx);
    assert_eq!(
        chat.read_with(cx, |c, _| c.metrics.measured_width()),
        px(1260.)
    );
    toggle(cx);
    assert_eq!(offscreen(&chat, cx), Some(normal));
    assert_eq!((cached, resized), (None, None));
}
