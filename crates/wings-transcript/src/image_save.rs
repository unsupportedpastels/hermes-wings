//! The Download button of an image in a message.

use gpui::{ElementId, Hsla, InteractiveElement, ParentElement, SharedString, Styled, div};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;

use crate::markdown::ext::is_served_image;
use crate::model::{ActionHandler, TranscriptAction, on_click_action};

const SIZE_PX: f32 = 32.0;
pub(crate) const IMAGE_GROUP: SharedString = SharedString::new_static("transcript-image");

/// The button's fill under the pointer: solid, because what is below it is the image.
fn plate_hover(t: &Theme) -> Hsla {
    t.floating().blend(t.control_hover())
}

/// The Download button in an image's corner while the pointer is over it (`zoomable-image.tsx`).
pub(crate) fn save_button(
    id: &str,
    url: &str,
    alt: &str,
    t: &Theme,
    h: &ActionHandler,
) -> Option<RevealBar> {
    if !is_served_image(url) {
        return None;
    }
    let label = strings::DESKTOP_DOWNLOAD_IMAGE;
    let (hover, ink) = (plate_hover(t), t.text_primary());
    let action = TranscriptAction::SaveImage(url.to_owned(), alt.to_owned());
    let click = on_click_action(h, action);
    let plate = div()
        .debug_selector(|| "transcript-image-save".into())
        .flex()
        .items_center()
        .justify_center()
        .size(px(SIZE_PX))
        .rounded_full()
        .border_1()
        .border_color(t.border_hairline())
        .bg(t.floating())
        .cursor_pointer()
        .hover(move |s| s.bg(hover).text_color(ink))
        .child(icon(Icon::Updates, 16.0, t.text_secondary()));
    let id = ElementId::Name(format!("{id}-img-save").into());
    let button = RevealButton::new(id.clone(), label, plate, move |event, window, cx| {
        // The image behind it opens on a click of its own.
        cx.stop_propagation();
        click(event, window, cx);
    })
    .tooltip(label)
    .radius(SIZE_PX / 2.0);
    // wings:allow-absolute: sits in the corner of its own image, inside its clip
    let corner = div().absolute().top(px(8.0)).right(px(8.0)).flex();
    let bar = RevealBar::new((id, "bar"), IMAGE_GROUP, corner, t);
    Some(bar.inset_ring().button(button))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn the_plate_stays_solid_under_the_pointer() {
        for t in [Theme::dark(), Theme::light()] {
            assert!(t.control_hover().a < 1.0, "a tint, not a plate");
            assert!(plate_hover(&t).a >= 0.99);
        }
    }

    #[test]
    fn only_images_the_host_can_fetch_offer_download() {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let offers = |url| save_button("i", url, "", &Theme::dark(), &handler).is_some();
        assert!(offers("https://example.com/a.png"));
        assert!(offers("/api/media?path=a.png"));
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "/etc/passwd",
            "",
        ] {
            assert!(!offers(bad), "{bad}");
        }
    }
}
