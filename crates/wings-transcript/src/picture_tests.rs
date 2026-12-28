use std::rc::Rc;

use gpui::{Context, Render, TestAppContext, VisualTestContext};

use super::*;
use crate::model::{ToolCallItem, ToolCallStatus, TranscriptMessage};

fn picture(source: Option<&str>) -> Picture {
    Picture {
        shape: (1, 1),
        measured: false,
        source: source.map(str::to_owned),
        image_id: "row-1-media-0".into(),
        failed: false,
    }
}

#[test]
fn the_frame_has_the_shape_asked_for_and_fits() {
    assert_eq!(hinted_shape(Some(" Portrait ")), (9, 16));
    assert_eq!(
        hinted_shape(Some("4:3")),
        (16, 9),
        "a shape it does not know"
    );
    let mut p = picture(None);
    assert_eq!(p.frame(700.0, 800.0), (384.0, 384.0), "48% of the window");
    assert_eq!(p.frame(700.0, 200.0), (224.0, 224.0));
    assert_eq!(p.frame(120.0, 800.0), (120.0, 120.0), "a narrow chat");
    p.shape = (16, 9);
    assert_eq!(
        p.frame(900.0, 2_000.0),
        (640.0, 360.0),
        "the widest picture"
    );
    p.shape = (64, 32);
    p.measured = true;
    assert_eq!(
        p.frame(900.0, 800.0),
        (64.0, 32.0),
        "never larger than it is"
    );
}

#[test]
fn the_drawing_clears_up_and_holds_its_letters() {
    assert_eq!(denoise_at(0.0), 0.0);
    assert!(denoise_at(29.0) > 0.99);
    let cell = |time| letter((20.0, 10.0), (200.0, 160.0), (384.0, 384.0), time);
    assert_eq!(cell(29.0), cell(29.0), "the same frame twice");
    let all = |time: f32| {
        let cells = (0..30).flat_map(|r| (0..40).map(move |c| (c as f32, r as f32)));
        let at = |c: (f32, f32)| (c.0 * 9.6 + 4.8, c.1 * 12.8 + 6.4);
        cells
            .filter_map(|c| letter(c, at(c), (384.0, 384.0), time))
            .collect::<Vec<_>>()
    };
    for time in [0.0, 12.0, 29.0, 33.0] {
        let letters = all(time);
        assert!(letters.len() > 100, "{time}: {}", letters.len());
        assert!(letters.iter().all(|l| (0.0..=0.86).contains(&l.alpha)));
        assert!(letters.iter().all(|l| l.glyph < RAMP.len()));
    }
}

#[test]
fn two_drawings_move_and_a_third_holds_still() {
    let now = Instant::now();
    assert!(may_move("a", now) && may_move("b", now));
    assert!(!may_move("c", now) && may_move("a", now));
    assert!(was_drawn("a", now) && !was_drawn("c", now));
    // One that has left the screen makes room.
    assert!(may_move("c", now + GONE));
}

#[test]
fn a_file_is_named_without_its_folder() {
    assert_eq!(file_name("/tmp/out/a b.png"), "a b.png");
    assert_eq!(file_name("https://e.com/x/y.png?sig=secret"), "y.png");
    assert_eq!(file_name("/"), "/");
}

fn png() -> crate::model::AttachmentImage {
    crate::model::AttachmentImage {
        format: crate::model::AttachmentImageFormat::Png,
        bytes: crate::view::attachment_thumb::TEST_PNG_1X1.into(),
    }
}

struct Page(TranscriptState);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let chat = crate::view::render_transcript(&self.0, &Theme::dark(), move |a, w, cx| {
            handler(a, w, cx);
        });
        div().size_full().child(chat)
    }
}

fn state(picture: Option<Picture>, status: ToolCallStatus) -> TranscriptState {
    let call = ToolCallItem {
        id: "c1".into(),
        name: "image_generate".into(),
        title: "Generated image".into(),
        status,
        picture,
        ..ToolCallItem::default()
    };
    let msg = TranscriptMessage {
        id: "m1".into(),
        role: crate::model::MessageRole::Assistant,
        tool_calls: vec![call],
        ..TranscriptMessage::default()
    };
    TranscriptState {
        messages: vec![msg].into(),
        ..TranscriptState::default()
    }
}

#[gpui::test]
fn a_picture_replaces_its_drawing_in_the_same_frame(cx: &mut TestAppContext) {
    let start = state(Some(picture(None)), ToolCallStatus::Running);
    let win = cx.open_window(size(px(800.0), px(800.0)), |_, _| Page(start));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let show = |vcx: &mut VisualTestContext, next: TranscriptState| {
        win.update(vcx, |page, _, cx| {
            page.0 = next;
            cx.notify();
        })
        .expect("window");
        vcx.run_until_parked();
    };
    vcx.run_until_parked();
    let pending = vcx
        .debug_bounds("transcript-picture-pending")
        .expect("drawing");
    assert_eq!(f32::from(pending.size.height), TOP_PX + 384.0);

    // Finished, and still loading: the drawing stays.
    let done = picture(Some("/srv/a.png"));
    show(&mut vcx, state(Some(done.clone()), ToolCallStatus::Done));
    assert!(vcx.debug_bounds("transcript-picture-pending").is_some());

    let mut loaded = state(Some(done.clone()), ToolCallStatus::Done);
    let image = png();
    loaded
        .attachment_images
        .insert(done.image_id.clone(), image);
    show(&mut vcx, loaded);
    let shown = vcx.debug_bounds("transcript-picture").expect("picture");
    assert_eq!(f32::from(shown.size.height), 384.0, "nothing moves");
    assert_eq!(shown.bottom(), pending.bottom(), "nothing moves");
    assert!(vcx.debug_bounds("transcript-picture-pending").is_none());

    // One that cannot be loaded leaves a link, and a failed call its row.
    let failed = Picture {
        failed: true,
        ..done
    };
    show(&mut vcx, state(Some(failed), ToolCallStatus::Done));
    assert!(vcx.debug_bounds("transcript-picture-link").is_some());
    show(&mut vcx, state(None, ToolCallStatus::Error));
    assert!(vcx.debug_bounds("transcript-picture-link").is_none());
    assert!(vcx.debug_bounds("transcript-picture-pending").is_none());
}
