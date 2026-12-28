//! Widgets embedded in a paragraph, and how wide each one is.

use gpui::{AnyElement, App, AvailableSpace, Pixels, TextRun, Window, size};
use wings_ui::scale::design;
use wings_ui::tracked_text::{sanitize_non_negative, shape_single};

use super::links::LinkPiece;
use super::{InlineStyle, add_finite, is_positive_finite, run_with_style};
use crate::selection_text::WidgetCopyText;

pub(super) struct FlowWidget {
    pub(super) element: AnyElement,
    /// Optional `(text, style, chrome_w)` for unceiled advance measurement (links & PR/Linear chips).
    pub(super) subpixel: Option<(String, InlineStyle, f32)>,
    pub(super) copy_text: WidgetCopyText,
    /// The link of the paragraph it is a word of.
    pub(super) link: Option<usize>,
}

pub(crate) fn clamp_subpixel_advance(layout_w: f32, chrome_w: f32, shaped_w: f32) -> f32 {
    let lw = sanitize_non_negative(layout_w);
    if !chrome_w.is_finite() || !shaped_w.is_finite() {
        return lw;
    }
    add_finite(chrome_w.max(0.0), shaped_w.max(0.0)).min(lw)
}

/// The element of each widget, its `(width, advance, height)` and, for a word of a link, that word.
type Measured = (
    Vec<AnyElement>,
    Vec<(f32, f32, f32)>,
    Vec<Option<LinkPiece>>,
);

/// Lays out each widget.
pub(super) fn measure_flow_widgets(
    raw: Vec<FlowWidget>,
    font_size: Pixels,
    base_run: &TextRun,
    window: &mut Window,
    cx: &mut App,
) -> Measured {
    let count = raw.len();
    let (mut elements, mut metrics) = (Vec::with_capacity(count), Vec::with_capacity(count));
    let mut link_pieces = Vec::with_capacity(count);
    let avail = size(AvailableSpace::MaxContent, AvailableSpace::MinContent);
    for mut widget in raw {
        let sz = widget.element.layout_as_root(avail, window, cx);
        let (lw, lh) = (
            sanitize_non_negative(design(sz.width)),
            sanitize_non_negative(design(sz.height)),
        );
        let adv = match widget.subpixel {
            Some((ref text, style, chrome_w))
                if !text.is_empty()
                    && !text.contains(['\n', '\r'])
                    && is_positive_finite(design(font_size)) =>
            {
                let tr = run_with_style(base_run, text.len(), style);
                let shaped = design(shape_single(text.clone(), font_size, &tr, window).width());
                clamp_subpixel_advance(lw, chrome_w, shaped)
            }
            _ => lw,
        };
        let piece = widget.link.zip(widget.subpixel);
        link_pieces.push(piece.map(|(link, (text, style, _))| LinkPiece {
            link,
            text,
            style,
            width: adv,
        }));
        elements.push(widget.element);
        metrics.push((lw, adv, lh));
    }
    (elements, metrics, link_pieces)
}
