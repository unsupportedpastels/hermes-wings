use std::cell::RefCell;
use std::hash::DefaultHasher;

use gpui::{Context, IntoElement, Render, TestAppContext, VisualTestContext, Window};

use super::*;
use crate::markdown::{Block, parse_markdown};

fn inlines(source: &str) -> Vec<Inline> {
    match parse_markdown(source).swap_remove(0) {
        Block::Paragraph(inlines) => inlines,
        other => panic!("{other:?}"),
    }
}

fn can_play(available: bool) {
    set_media_view(MediaView {
        available,
        ..MediaView::default()
    });
}

fn att(label: &str, badge: &str) -> MessageAttachment {
    MessageAttachment {
        id: "row-1-media-0".into(),
        label: label.into(),
        badge: Some(badge.into()),
        is_image: false,
    }
}

#[test]
fn the_extension_says_what_plays() {
    let (a, v) = (Some(MediaKind::Audio), Some(MediaKind::Video));
    for (path, kind) in [
        ("/w/clip.MP4", v),
        ("C:\\Music\\track #07.mp3", a),
        ("/w/what?.webm", v),
        ("/w/a.mp4?x=1", v),
        ("https://e.test/a.mov?b=c.mp3#t", v),
        ("https://e.test/page?file=a.mp4", None),
        ("/w/.mp4", None),
        ("/w/a.wmv", None),
        ("/w/a.png", None),
        ("/w/mp4", None),
    ] {
        assert_eq!(media_kind(path), kind, "{path}");
    }
}

/// Windows would send the user's sign-in to the other machine just for looking.
#[test]
fn a_file_on_a_third_machine_never_plays() {
    for path in [
        "\\\\server\\share\\a.mp4",
        "//server/share/a.mp4",
        "\\/server/a.mp4",
        "file://server/share/a.mp4",
        "file:////server/a.mp4",
        "javascript:x.mp4",
        "data:video/x.mp4",
    ] {
        assert_eq!(playable(path), None, "{path}");
    }
    for path in [
        "file:///w/a.mp4",
        "file:/w/a.mp4",
        "file://localhost/w/a.mp4",
        "~/a.mp4",
        "a.mp4",
    ] {
        assert_eq!(playable(path), Some(MediaKind::Video), "{path}");
    }
}

#[test]
fn a_message_names_its_players() {
    let items = paragraph_items(
        &inlines("Here: ![clip](/w/a.mp4) and [song](/w/b.mp3)"),
        "m1",
    );
    let got: Vec<_> = items
        .iter()
        .map(|m| (m.key.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(got, [("m1|/w/a.mp4", "a.mp4"), ("m1|/w/b.mp3", "b.mp3")]);
    // Desktop leaves a link to a web page a link, and plays a web file shown as a picture.
    assert!(paragraph_items(&inlines("[v](https://e.test/a.mp4)"), "m1").is_empty());
    assert_eq!(
        paragraph_items(&inlines("![v](https://e.test/a.mp4)"), "m1").len(),
        1
    );
    assert!(is_only_media(&inlines("![v](/w/a.mp4)")));
    assert!(!is_only_media(&inlines("see ![v](/w/a.mp4)")));
}

#[test]
fn an_attachment_is_a_chip_where_nothing_can_play() {
    can_play(false);
    assert_eq!(attachment_item(&att("a.mp4", "video")), None);
    can_play(true);
    let titled = attachment_item(&att("Our trip", "video")).expect("player");
    assert_eq!(titled.kind, MediaKind::Video);
    let item = attachment_item(&att("a.mp4", "video")).expect("player");
    assert_eq!(
        (item.source.as_str(), item.kind),
        ("row-1-media-0", MediaKind::Video)
    );
    assert_eq!(
        attachment_item(&att("a.wmv", "video")),
        None,
        "the gateway does not stream it"
    );
    assert_eq!(attachment_item(&att("a.mp4", "file")), None);
    can_play(false);
}

struct Host {
    items: Vec<MediaItem>,
    sent: Rc<RefCell<Vec<TranscriptAction>>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sent = Rc::clone(&self.sent);
        let handler: ActionHandler = Rc::new(move |a, _, _| sent.borrow_mut().push(a));
        div().w(px(800.0)).children(
            self.items
                .iter()
                .enumerate()
                .map(|(i, item)| render_player(item, &format!("p{i}"), &Theme::dark(), &handler)),
        )
    }
}

fn item(key: &str, kind: MediaKind) -> MediaItem {
    MediaItem {
        key: key.into(),
        source: "/w/a".into(),
        name: "a".into(),
        kind,
    }
}

type Sent = Rc<RefCell<Vec<TranscriptAction>>>;

fn show(cx: &mut TestAppContext, items: Vec<MediaItem>) -> (Sent, &mut VisualTestContext) {
    let sent = Sent::default();
    let given = Rc::clone(&sent);
    let (_, cx) = cx.add_window_view(|_, _| Host { items, sent: given });
    (sent, cx)
}

#[gpui::test]
fn only_the_playing_message_gets_the_picture(cx: &mut TestAppContext) {
    let asked = Rc::new(RefCell::new(0));
    let count = Rc::clone(&asked);
    set_media_view(MediaView {
        available: true,
        active: Some(ActiveMedia {
            key: "b".into(),
            ratio: Some(16.0 / 9.0),
            surface: Rc::new(move || {
                *count.borrow_mut() += 1;
                Some(div().size_full().into_any_element())
            }),
        }),
        failed: vec!["a".into()],
        quiet: false,
    });
    let (_, cx) = show(
        cx,
        vec![item("a", MediaKind::Video), item("b", MediaKind::Video)],
    );
    let live = cx.debug_bounds("transcript-media-live").expect("live");
    // 672 less the padding and border, and not taller than Desktop allows.
    let (w, h) = (f32::from(live.size.width), f32::from(live.size.height));
    assert!(
        (w - 646.0).abs() < 1.0 && (h - 646.0 * 9.0 / 16.0).abs() < 1.0,
        "{w} {h}"
    );
    assert!(cx.debug_bounds("transcript-media-open").is_some());
    let draws = *asked.borrow();
    assert!(draws >= 1);
    can_play(false);
}

#[gpui::test]
fn play_and_download_say_which_file(cx: &mut TestAppContext) {
    can_play(true);
    let (sent, cx) = show(cx, vec![item("a", MediaKind::Audio)]);
    for name in ["transcript-media-play", "transcript-media-save"] {
        let at = cx.debug_bounds(name).expect(name).center();
        cx.simulate_click(at, gpui::Modifiers::none());
    }
    let want = Box::new(item("a", MediaKind::Audio));
    let want = [
        TranscriptAction::PlayMedia(want.clone()),
        TranscriptAction::SaveMedia(want),
    ];
    assert_eq!(*sent.borrow(), want);
    can_play(false);
}

#[gpui::test]
fn nothing_starts_during_a_voice_conversation(cx: &mut TestAppContext) {
    set_media_view(MediaView {
        available: true,
        quiet: true,
        ..MediaView::default()
    });
    let (sent, cx) = show(cx, vec![item("a", MediaKind::Video)]);
    let at = cx
        .debug_bounds("transcript-media-play")
        .expect("play")
        .center();
    cx.simulate_click(at, gpui::Modifiers::none());
    assert!(sent.borrow().is_empty());
    can_play(false);
}

/// The list keeps a row's height until its fingerprint changes.
#[test]
fn opening_a_file_measures_its_row_again() {
    let mark = |id: &str| {
        let m = TranscriptMessage {
            id: id.into(),
            ..TranscriptMessage::default()
        };
        let mut h = DefaultHasher::new();
        hash_row(&m, &mut h);
        h.finish()
    };
    let show = |ratio| {
        set_media_view(MediaView {
            available: true,
            active: Some(ActiveMedia {
                key: "m1|/w/a.mp4".into(),
                ratio,
                surface: Rc::new(|| None),
            }),
            failed: Vec::new(),
            quiet: false,
        });
    };
    can_play(true);
    let (idle, other) = (mark("m1"), mark("m2"));
    show(None);
    let started = mark("m1");
    show(Some(2.0));
    assert!(idle != started && started != mark("m1"));
    assert_eq!(other, mark("m2"));
    can_play(false);
}
