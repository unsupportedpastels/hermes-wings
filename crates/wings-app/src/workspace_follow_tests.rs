//! The rule for everything that changes a height around the chat: a reader at the bottom stays at
//! the bottom, and a reader further up keeps the same words in the same place.
use std::sync::Arc;

use gpui::{Pixels, TestAppContext, VisualTestContext, point, px, size};
use serde_json::json;
use wings_composer::model::AttachmentChip;
use wings_transcript::model::{
    ApprovalCardModel, AttachmentImage, AttachmentImageFormat, MessageAttachment, MessageRole,
    TranscriptAction,
};
use wings_ui::scale;

use super::super::scroll_to_bottom;
use super::super::tests::{
    WsWin, draw_frame, edit, long_transcript_workspace, open_ws, push_msg, scroll_pos,
};
use crate::install_test_guards;
use crate::text_prefs::{self, CHAT_TEXT_KEY};
use crate::workspace::{ConnectionMode, WingsWorkspace};

const PICTURE: &str = "https://example.com/plot.png";
/// Where [`read_at`] puts a line, measured from the top of the chat.
const READ_AT: f32 = 4.0;
const START: &str = "start";

/// Tests share a thread, so each one leaves the default sizes behind.
struct Sizes;

impl Drop for Sizes {
    fn drop(&mut self) {
        scale::set_interface_scale(1.0);
        scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
    }
}

fn picture() -> AttachmentImage {
    let png = include_bytes!("../../wings-icons/assets/brand/nous-girl-light-png.png");
    AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: Arc::from(png.as_slice()),
    }
}

fn load_picture(ws: &mut WingsWorkspace) {
    let images = &mut ws.workspace.transcript.attachment_images;
    images.insert(PICTURE.into(), picture());
}

/// `count` messages; the replies `pictures` start with a picture that has not loaded yet.
fn open(cx: &mut TestAppContext, count: usize, pictures: &[usize]) -> (WsWin, VisualTestContext) {
    install_test_guards();
    let mut loaded = long_transcript_workspace("follow", count);
    for (i, m) in loaded.transcript.messages.iter_mut().enumerate() {
        let start = if pictures.contains(&i) {
            format!("![plot]({PICTURE})\n\n")
        } else {
            String::new()
        };
        let lines: String = (0..12).map(|n| format!("Line {n} of {i}.\n\n")).collect();
        m.content = format!("{start}{lines}");
    }
    if let Some(last) = loaded.transcript.messages.last_mut() {
        // The last message owns the picture, so nothing else above the reader changes with it.
        last.attachments.push(MessageAttachment {
            id: PICTURE.into(),
            is_image: true,
            ..MessageAttachment::default()
        });
    }
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 700.0), cx);
    settle(&mut v);
    (w, v)
}

fn settle(v: &mut VisualTestContext) {
    for _ in 0..4 {
        v.update(|window, cx| window.simulate_next_frame(cx));
        draw_frame(v);
    }
}

fn change(w: &WsWin, v: &mut VisualTestContext, f: impl FnOnce(&mut WingsWorkspace)) {
    edit(w, v, f);
    settle(v);
}

/// Collects what broke the rule, so one run names every change that does.
#[derive(Default)]
struct Broken(Vec<String>);

impl Broken {
    fn check_bottom(&mut self, w: &WsWin, v: &VisualTestContext, what: &str) {
        let (max, at) = scroll_pos(w, v);
        let follows = w.read_with(v, |ws, _| ws.transcript_follow.is_following_bottom());
        if (at + max).abs() > px(1.0) || !follows.unwrap() {
            self.0.push(format!("{what}: {at:?} of -{max:?}"));
        }
    }

    fn check_line(&mut self, what: &str, now: Option<Pixels>, before: Pixels, slack: f32) {
        if now.is_none_or(|now| (now - before).abs() > px(slack)) {
            self.0.push(format!("{what}: {before:?} -> {now:?}"));
        }
    }
}

/// Where the line `text` is, measured from the top of the chat.
fn line_y(w: &WsWin, v: &VisualTestContext, text: &str) -> Option<Pixels> {
    w.read_with(v, |ws, _| {
        let view = ws.transcript_scroll.bounds();
        let blocks = ws.workspace.transcript.selection.debug_block_bounds();
        let at = blocks.into_iter().find(|(_, t, _)| t == text)?;
        Some(at.2.origin.y - view.origin.y)
    })
    .unwrap()
}

/// Puts the line `text` at the top of the view.
fn read_at(w: &WsWin, v: &mut VisualTestContext, message: usize, text: &str) {
    w.update(v, |ws, window, cx| {
        let id = ws.workspace.transcript.messages[message].id.clone();
        ws.handle_transcript_action_in(TranscriptAction::JumpToReply(id), window, cx);
    })
    .unwrap();
    settle(v);
    for _ in 0..3 {
        let y = line_y(w, v, text).expect("the line is drawn");
        change(w, v, |ws| {
            let at = ws.transcript_scroll.offset().y - y + px(READ_AT);
            ws.transcript_scroll.set_offset(point(px(0.0), at));
        });
    }
}

type Step = (
    &'static str,
    fn(&mut WingsWorkspace),
    fn(&mut WingsWorkspace),
);

/// Everything above or below the chat that can change its height, with the way back.
fn steps() -> Vec<Step> {
    vec![
        (
            "attachment",
            |ws| {
                ws.workspace.composer.attachments = vec![AttachmentChip {
                    id: "a1".into(),
                    label: "notes.txt".into(),
                    size_bytes: 2048,
                    mime: "text/plain".into(),
                    is_image: false,
                }];
            },
            |ws| ws.workspace.composer.attachments.clear(),
        ),
        (
            "status strip",
            |ws| ws.workspace.composer.background_task_count = 2,
            |ws| ws.workspace.composer.background_task_count = 0,
        ),
        (
            "branch label",
            |ws| ws.workspace.composer.branch_label = Some("feat/one".into()),
            |ws| ws.workspace.composer.branch_label = None,
        ),
        (
            "approval card",
            |ws| {
                let last = ws.workspace.transcript.messages.last_mut().unwrap();
                last.approval = Some(ApprovalCardModel::default());
            },
            |ws| {
                ws.workspace
                    .transcript
                    .messages
                    .last_mut()
                    .unwrap()
                    .approval = None
            },
        ),
        (
            "voice bar",
            |ws| ws.workspace.composer.voice_active = true,
            |ws| ws.workspace.composer.voice_active = false,
        ),
        (
            "side panel",
            |ws| ws.shell.overview_open = !ws.shell.overview_open,
            |ws| ws.shell.overview_open = !ws.shell.overview_open,
        ),
    ]
}

fn write_draft(w: &WsWin, v: &mut VisualTestContext, text: &str) {
    w.update(v, |ws, _, cx| {
        ws.composer_input
            .update(cx, |input, cx| input.set_text(text, cx));
        ws.workspace.composer.text = text.into();
        cx.notify();
    })
    .unwrap();
    settle(v);
}

fn stream(w: &WsWin, v: &mut VisualTestContext) {
    edit(w, v, |ws| {
        let last = ws.workspace.transcript.messages.last_mut().unwrap();
        last.content.push_str("One more line.\n\nAnd another.\n\n");
    });
    settle(v);
}

fn for_each_change(
    w: &WsWin,
    v: &mut VisualTestContext,
    mut check: impl FnMut(&mut VisualTestContext, &str),
) {
    check(v, START);
    for (what, on, off) in steps() {
        change(w, v, on);
        check(v, what);
        change(w, v, off);
        check(v, &format!("{what}, gone again"));
    }
    for (what, text) in [("draft of 5 lines", "a\nb\nc\nd\ne"), ("no draft", "")] {
        write_draft(w, v, text);
        check(v, what);
    }
    for (what, percent) in [("text size", "150"), ("usual text size", "110")] {
        let values = [(CHAT_TEXT_KEY.to_owned(), json!(percent))];
        v.update(|_, cx| text_prefs::apply_live(&values.into_iter().collect(), cx));
        settle(v);
        check(v, what);
    }
    for (what, width, height) in [
        ("lower window", 1200.0, 480.0),
        ("higher window", 1200.0, 900.0),
        ("narrower window", 820.0, 900.0),
        ("wider window", 1200.0, 700.0),
    ] {
        v.simulate_resize(size(px(width), px(height)));
        settle(v);
        check(v, what);
    }
}

#[gpui::test]
fn a_reader_at_the_bottom_stays_there_while_a_reply_streams(cx: &mut TestAppContext) {
    let _sizes = Sizes;
    let mut broken = Broken::default();
    for count in [14, 60] {
        let (w, mut v) = open(cx, count, &[count - 1]);
        push_msg(&w, &mut v, "live", MessageRole::Assistant, "Working.\n\n");
        broken.check_bottom(&w, &v, "start");
        for_each_change(&w, &mut v, |v, what| {
            broken.check_bottom(&w, v, &format!("{count}, {what}"));
            stream(&w, v);
            broken.check_bottom(&w, v, &format!("{count}, {what}, then more text"));
            // The next change starts from the bottom again, whatever this one did.
            w.update(v, |ws, _, _| scroll_to_bottom(ws)).unwrap();
            settle(v);
        });
        change(&w, &mut v, load_picture);
        broken.check_bottom(&w, &v, "picture");
    }
    assert_eq!(broken.0, Vec::<String>::new());
}

#[gpui::test]
fn the_bottom_shows_in_the_very_frame_the_message_field_grows(cx: &mut TestAppContext) {
    let (w, mut v) = open(cx, 60, &[]);
    let before = scroll_pos(&w, &v).0;
    let entity = w.entity(&v).unwrap();
    let (max, at) = v.update(|window, app| {
        entity.update(app, |ws, cx| {
            let text = "a\nb\nc\nd\ne";
            ws.composer_input
                .update(cx, |input, cx| input.set_text(text, cx));
            ws.workspace.composer.text = text.into();
        });
        window.refresh();
        window.draw(app).clear(app);
        let scroll = &entity.read(app).transcript_scroll;
        (scroll.max_offset().y, scroll.offset().y)
    });
    assert!(max > before && at == -max, "{before:?} {max:?} {at:?}");
}

#[gpui::test]
fn a_reader_further_up_keeps_the_same_line_in_place(cx: &mut TestAppContext) {
    let _sizes = Sizes;
    let mut broken = Broken::default();
    for count in [14, 60] {
        let (w, mut v) = open(cx, count, &[]);
        let at = count - 7;
        let line = format!("Line 5 of {at}.");
        for_each_change(&w, &mut v, |v, what| {
            stream(&w, v);
            let now = line_y(&w, v, &line);
            // Text of another size has another line height, so its first pixel may differ a little.
            let slack = if what.contains("text size") { 6.0 } else { 1.0 };
            if what != START {
                broken.check_line(&format!("{count}, {what}"), now, px(READ_AT), slack);
            }
            read_at(&w, v, at, &line);
        });
    }
    assert_eq!(broken.0, Vec::<String>::new());
}

#[gpui::test]
fn a_picture_loading_above_does_not_move_what_is_read(cx: &mut TestAppContext) {
    let mut broken = Broken::default();
    for count in [14, 60] {
        // One picture is in an earlier reply, one above the read line in the same reply.
        let at = count - 7;
        for with_picture in [at - 2, at] {
            let (w, mut v) = open(cx, count, &[with_picture]);
            let line = format!("Line 5 of {at}.");
            read_at(&w, &mut v, at, &line);
            let max = scroll_pos(&w, &v).0;
            change(&w, &mut v, load_picture);
            assert!(
                scroll_pos(&w, &v).0 > max + px(50.0),
                "the picture took room"
            );
            let now = line_y(&w, &v, &line);
            broken.check_line(&format!("{count}, {with_picture}"), now, px(READ_AT), 1.0);
        }
    }
    assert_eq!(broken.0, Vec::<String>::new());
}
