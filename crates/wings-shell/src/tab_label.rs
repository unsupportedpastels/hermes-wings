//! The name on a tab.

use super::*;

/// The tab's name, cut at its end while the close button lies over it.
pub(super) fn label(
    title: String,
    clipped: Rc<Cell<bool>>,
    closing: bool,
    held: bool,
    surface: Hsla,
) -> impl IntoElement {
    let text_width = Rc::new(Cell::new(px(0.0)));
    let room = Rc::new(Cell::new(Bounds::default()));
    let (wide, seen, cut) = (text_width.clone(), room.clone(), clipped.clone());
    let fades = canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            if held {
                // The tab lets light through now, and paint over it would show.
                return;
            }
            let room: Bounds<Pixels> = room.get();
            let part = |from: f32, width: f32| {
                let left = room.right() - px(from);
                Bounds::new(point(left, room.top()), size(px(width), room.size.height))
            };
            window.with_content_mask(Some(ContentMask { bounds: room }), |window| {
                if closing {
                    let end = part(CLOSE_WIDTH + CLOSE_FADE, CLOSE_FADE);
                    fade(end, 90.0, surface, window);
                    window.paint_quad(fill(part(CLOSE_WIDTH, CLOSE_WIDTH), surface));
                } else if clipped.get() {
                    fade(part(CLIP_FADE, CLIP_FADE), 90.0, surface, window);
                }
            });
        },
    );
    let line = div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .on_children_prepainted(move |bounds, _, _| {
            text_width.set(bounds.first().map_or(px(0.0), |b| b.size.width));
        })
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .child(wings_ui::one_line(title)),
        )
        .child(fades.size_0());
    div()
        .flex_1()
        .min_w_0()
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(room) = bounds.first() {
                seen.set(*room);
                cut.set(wide.get() > room.size.width + px(SLACK));
            }
        })
        .child(line)
}
