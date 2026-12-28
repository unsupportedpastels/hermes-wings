use gpui::{
    Context, InteractiveElement, IntoElement, ListOffset, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, TestAppContext, VisualTestContext, Window, div, point, px,
};
use wings_ui::{Theme, work};

use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::windowing::{Viewport, WindowMetrics};

struct Chat {
    state: TranscriptState,
    metrics: WindowMetrics,
    scroll: ScrollHandle,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let viewport = Viewport {
            size: self.scroll.bounds().size,
            anchor: Some(ListOffset {
                item_ix: 0,
                offset_in_item: -self.scroll.offset().y,
            }),
        };
        let windowing = Some((viewport, &self.metrics));
        let theme = Theme::dark();
        let (state, act) = (&self.state, |_, _: &mut Window, _: &mut gpui::App| {});
        div()
            .id("chat")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(render_transcript_with_clarify_input_windowed(
                state, windowing, None, None, None, &theme, act,
            ))
    }
}

/// Paragraphs, lists and code, `n` of each, the last paragraph still being written.
fn answer(n: usize, last: &str) -> String {
    let part = |i: usize| {
        format!(
            "Paragraph {i} tells what the next step does and why it is needed here.\n\n\
             - first {i}\n- second {i}\n\n```rust\nlet x{i} = {i};\n```\n\n"
        )
    };
    (0..n).map(part).collect::<String>() + last
}

fn open(cx: &mut TestAppContext, n: usize) -> (gpui::Entity<Chat>, &mut VisualTestContext) {
    open_with(cx, answer(n, "The end"))
}

fn open_with(
    cx: &mut TestAppContext,
    content: String,
) -> (gpui::Entity<Chat>, &mut VisualTestContext) {
    let (chat, cx) = cx.add_window_view(|_, _| {
        let mut state = TranscriptState::default();
        let mut message = TranscriptMessage::default();
        (message.id, message.role) = ("a-1".into(), MessageRole::Assistant);
        (message.content, message.streaming) = (content, true);
        state.messages.push(message);
        let scroll = ScrollHandle::new();
        let metrics = WindowMetrics::new();
        metrics.set_scroll(&scroll);
        Chat {
            state,
            metrics,
            scroll,
        }
    });
    cx.run_until_parked();
    draw(&chat, cx);
    (chat, cx)
}

/// Draws the chat again; returns how many blocks were built.
fn draw(chat: &gpui::Entity<Chat>, cx: &mut VisualTestContext) -> u64 {
    let before = work::so_far().blocks_built;
    chat.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    work::so_far().blocks_built - before
}

fn height(chat: &gpui::Entity<Chat>, cx: &VisualTestContext) -> f32 {
    chat.read_with(cx, |chat, _| f32::from(chat.scroll.max_offset().y))
}

fn scroll_to(chat: &gpui::Entity<Chat>, cx: &mut VisualTestContext, y: f32) -> u64 {
    chat.update(cx, |chat, _| chat.scroll.set_offset(point(px(0.0), px(-y))));
    draw(chat, cx)
}

/// The texts on screen, with their numbers and places.
fn on_screen(chat: &gpui::Entity<Chat>, cx: &VisualTestContext) -> Vec<(u32, String, i32)> {
    chat.read_with(cx, |chat, _| {
        let (view, inner) = (chat.scroll.bounds(), chat.state.selection.0.borrow());
        let seen = inner.blocks.iter().filter(|b| b.bounds.intersects(&view));
        seen.map(|b| {
            let top = (f32::from(b.bounds.origin.y) * 8.0).round() as i32;
            (b.id.block_seq, b.text.to_string(), top)
        })
        .collect()
    })
}

#[gpui::test]
fn a_word_added_to_a_long_answer_builds_what_is_near(cx: &mut TestAppContext) {
    let mut built = Vec::new();
    for n in [40, 120] {
        let mut cx = cx.clone();
        let (chat, cx) = open(&mut cx, n);
        let end = height(&chat, cx);
        scroll_to(&chat, cx, end);
        chat.update(cx, |chat, _| {
            chat.state.messages[0].content = answer(n, "The end is near");
        });
        built.push(draw(&chat, cx));
    }
    assert_eq!(built[0], built[1]);
    assert!(built[0] > 0 && built[0] < 80, "{built:?}");
}

/// Wherever the reader is, the screen is the same as with every block laid out.
#[gpui::test]
fn leaving_blocks_out_does_not_show(cx: &mut TestAppContext) {
    use wings_ui::scale;
    for (interface, text) in [(1.0, 110), (1.25, 150)] {
        scale::set_interface_scale(interface);
        scale::set_chat_text_percent(text);
        compare_everywhere(&mut cx.clone());
    }
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
}

fn compare_everywhere(cx: &mut TestAppContext) {
    let (chat, cx) = open(cx, 60);
    let end = height(&chat, cx);
    let whole = |chat: &gpui::Entity<Chat>, cx: &mut VisualTestContext, on: bool| {
        chat.update(cx, |chat, _| chat.state.find.open = on);
        draw(chat, cx)
    };
    for y in [0.0, 700.0, end, end / 2.0, 90.0, end - 300.0] {
        scroll_to(&chat, cx, y);
        let (some, seen) = (height(&chat, cx), on_screen(&chat, cx));
        assert!(draw(&chat, cx) < 100);
        assert!(!seen.is_empty());
        whole(&chat, cx, true);
        assert!((height(&chat, cx) - some).abs() < 0.1);
        assert_eq!(on_screen(&chat, cx), seen);
        whole(&chat, cx, false);
    }
}

#[gpui::test]
fn selected_text_keeps_every_block(cx: &mut TestAppContext) {
    let (chat, cx) = open(cx, 40);
    assert!(draw(&chat, cx) < 100);
    chat.update(cx, |chat, _| {
        let all = chat.state.messages.clone();
        chat.state.selection.select_all(&all);
    });
    let before = work::so_far().blocks_built;
    draw(&chat, cx);
    assert_eq!(work::so_far().blocks_built, before);
    let texts = chat.read_with(cx, |chat, _| chat.state.selection.0.borrow().blocks.len());
    assert!(texts >= 160, "{texts}");
}

/// A picture has room below it, which belongs to neither the picture nor the space that follows.
#[gpui::test]
fn a_picture_above_blocks_left_out_does_not_make_the_answer_grow(cx: &mut TestAppContext) {
    use crate::model::{AttachmentImage, AttachmentImageFormat};
    const URL: &str = "https://example.com/plot.png";
    let (chat, cx) = open_with(cx, format!("![plot]({URL})\n\n{}", answer(60, "The end")));
    let png = include_bytes!("../../wings-icons/assets/brand/nous-girl-light-png.png");
    let picture = AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: std::sync::Arc::from(png.as_slice()),
    };
    chat.update(cx, |chat, _| {
        let images = &mut chat.state.attachment_images;
        images.insert(URL.into(), picture);
    });
    draw(&chat, cx);
    let end = height(&chat, cx);
    scroll_to(&chat, cx, end);
    let heights: Vec<f32> = (0..6)
        .map(|_| {
            draw(&chat, cx);
            height(&chat, cx)
        })
        .collect();
    assert!(
        heights.iter().all(|h| (h - end).abs() < 1.0),
        "{end} {heights:?}"
    );
}

#[gpui::test]
fn leading_image_above_collapsed_blocks_keeps_stable_height(cx: &mut TestAppContext) {
    use crate::model::{AttachmentImage, AttachmentImageFormat};
    use std::sync::Arc;

    let (chat, cx) = cx.add_window_view(|_, _| {
        let mut state = TranscriptState::default();
        let png = include_bytes!("../../wings-icons/assets/brand/nous-girl-light-png.png");
        state.attachment_images.insert(
            "https://example.test/plot.png".into(),
            AttachmentImage {
                format: AttachmentImageFormat::Png,
                bytes: Arc::from(png.as_slice()),
            },
        );
        let message = TranscriptMessage {
            id: "a-img".into(),
            role: MessageRole::Assistant,
            content: format!(
                "![plot](https://example.test/plot.png)\n\n{}",
                answer(30, "End.")
            ),
            ..TranscriptMessage::default()
        };
        state.messages.push(message);
        let scroll = ScrollHandle::new();
        let metrics = WindowMetrics::new();
        metrics.set_scroll(&scroll);
        Chat {
            state,
            metrics,
            scroll,
        }
    });
    cx.run_until_parked();
    draw(&chat, cx);
    let end = height(&chat, cx);
    scroll_to(&chat, cx, end);
    let first = height(&chat, cx);
    for _ in 0..6 {
        draw(&chat, cx);
        let now = height(&chat, cx);
        assert!(
            (now - first).abs() < 0.1,
            "height drifted across repaints: {first} -> {now}"
        );
    }
    chat.update(cx, |chat, _| chat.state.find.open = true);
    draw(&chat, cx);
    let whole = height(&chat, cx);
    assert!(
        (whole - first).abs() < 0.1,
        "collapsed height {first} != whole height {whole}"
    );
}
