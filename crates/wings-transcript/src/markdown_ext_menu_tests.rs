use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Context, InteractiveElement, IntoElement, Modifiers, MouseButton, MouseDownEvent, Pixels,
    Point, Render, TestAppContext, VisualTestContext, div, px, size,
};
use wings_ui::Theme;

use super::{ActionHandler, ImageMenuAction, with_image_menu};
use crate::model::{
    AttachmentImage, AttachmentImageFormat, MessageAttachment, TranscriptAction, TranscriptState,
};
use crate::picture::Picture;
use crate::view::attachment_thumb::{TEST_PNG_1X1, build_attachment_thumbnail};

fn stand_in(url: String, alt: String, _: Point<Pixels>) -> TranscriptAction {
    TranscriptAction::SelectClarify(url, alt)
}

/// Returns whether `with_image_menu` attached a listener (which holds one handler clone).
fn attaches(url: &str, make: Option<ImageMenuAction>) -> bool {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let el = with_image_menu(div().id("image"), url, "shot", &handler, make);
    let count = Rc::strong_count(&handler);
    drop(el);
    assert_eq!(Rc::strong_count(&handler), 1);
    count == 2
}

#[test]
fn image_menu_attaches_only_to_images_the_host_can_serve() {
    for url in [
        "https://example.com/a.png",
        "http://example.com/a.png",
        "/api/files/a.png",
        "data:image/png;base64,iVBORw0KGgo=",
    ] {
        assert!(attaches(url, Some(stand_in)), "{url}");
        assert!(!attaches(url, None), "{url}");
    }
    for url in [
        "assets/shot.png",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:image/svg+xml;base64,PHN2Zz4=",
    ] {
        assert!(!attaches(url, Some(stand_in)), "{url}");
    }
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let _ = super::with_cached_image_menu(div().id("empty"), "   ", "shot", &handler);
    assert_eq!(
        Rc::strong_count(&handler),
        1,
        "blank target must not attach"
    );
}

struct Host(Box<dyn Fn() -> gpui::AnyElement>);

impl Render for Host {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut Context<Self>) -> impl IntoElement {
        (self.0)()
    }
}

pub(crate) fn right_click_selector(
    cx: &mut TestAppContext,
    selector: &'static str,
    build: impl Fn(&Theme, &ActionHandler) -> gpui::AnyElement + 'static,
) -> (Vec<TranscriptAction>, bool) {
    let seen: Rc<RefCell<Vec<TranscriptAction>>> = Rc::new(RefCell::new(Vec::new()));
    let bubbled = Rc::new(RefCell::new(false));
    let seen_cb = Rc::clone(&seen);
    let handler: ActionHandler = Rc::new(move |act, _, _| seen_cb.borrow_mut().push(act));
    let bubbled_cb = Rc::clone(&bubbled);
    let win = cx.open_window(size(px(800.0), px(600.0)), |_, _| {
        Host(Box::new(move || {
            let b = Rc::clone(&bubbled_cb);
            let theme = Theme::dark();
            gpui::ParentElement::child(
                div()
                    .id("root")
                    .on_mouse_down(MouseButton::Right, move |_, _, _| {
                        *b.borrow_mut() = true;
                    }),
                build(&theme, &handler),
            )
            .into_any_element()
        }))
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let bounds = vcx.debug_bounds(selector).expect(selector);
    let pos = bounds.center();
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: pos,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    vcx.run_until_parked();
    let actions = seen.borrow().clone();
    let did_bubble = *bubbled.borrow();
    (actions, did_bubble)
}

#[gpui::test]
fn attachment_thumb_opens_image_menu(cx: &mut TestAppContext) {
    let cached = AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: Arc::from(TEST_PNG_1X1),
    };
    let (acts, bubbled) = right_click_selector(cx, "transcript-attachment-thumb", move |t, h| {
        let att = MessageAttachment {
            id: "row-7-media-0".into(),
            label: "m13-preview.png".into(),
            badge: Some("image".into()),
            is_image: true,
        };
        build_attachment_thumbnail("m0", 0, &att, &cached, 240.0, t, h).into_any_element()
    });
    assert!(
        !bubbled,
        "attachment thumb right-click must not bubble to chat menu"
    );
    assert!(
        matches!(acts.as_slice(), [TranscriptAction::OpenImageMenu(id, lbl, _)] if id == "row-7-media-0" && lbl == "m13-preview.png"),
        "expected OpenImageMenu for attachment thumb, got {acts:?}"
    );
}

#[gpui::test]
fn local_generated_picture_opens_image_menu(cx: &mut TestAppContext) {
    let cached = AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: Arc::from(TEST_PNG_1X1),
    };
    let (acts, bubbled) = right_click_selector(cx, "transcript-picture", move |t, h| {
        let mut st = TranscriptState::default();
        st.attachment_images
            .insert("row-11-media-0".into(), cached.clone());
        let pic = Picture {
            shape: (1, 1),
            measured: true,
            source: Some("/srv/workspaces/outputs/gen.png".into()),
            image_id: "row-11-media-0".into(),
            failed: false,
        };
        crate::picture::render("c1", &pic, &st, t, h).into_any_element()
    });
    assert!(
        !bubbled,
        "local generated picture right-click must not bubble to chat menu"
    );
    assert!(
        matches!(acts.as_slice(), [TranscriptAction::OpenImageMenu(id, _, _)] if id == "row-11-media-0"),
        "expected OpenImageMenu for local generated picture, got {acts:?}"
    );
}
