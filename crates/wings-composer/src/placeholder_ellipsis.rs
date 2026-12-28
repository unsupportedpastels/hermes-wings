//! Grapheme-safe ellipsis truncation and painting for empty [`crate::input::ComposerInput`]
//! placeholders.

use gpui::{App, Bounds, ContentMask, Pixels, SharedString, TextAlign, TextRun, Window, point};
use unicode_segmentation::UnicodeSegmentation;
use wings_ui::scale::design;
use wings_ui::tracked_text::{is_finite_bounds, shape_single};

use crate::caret_blink::{caret_font_metrics, text_baseline_shift_for_metrics};
use crate::input_element::{TextLayout, sanitize_placeholder};
use crate::suggestion_hint::placeholder_clip_bounds;

/// Trailing horizontal ellipsis appended when a placeholder overflows its available width.
pub(crate) const PLACEHOLDER_ELLIPSIS: &str = "…";
/// Tolerance (in logical pixels) matching `wings_ui::tracked_text` so exact-fit text does not
/// spuriously truncate on floating-point rounding.
const FIT_EPS_PX: f32 = 0.01;

fn fits_width(width: f32, limit: f32) -> bool {
    width.is_finite() && width >= 0.0 && width <= limit + FIT_EPS_PX
}

/// Truncates `text` to a single line at an extended grapheme-cluster boundary with trailing
/// `ellipsis` so its width measured by `measure` fits within `max_width` (`O(log N)` probes).
///
/// Returns `text` unchanged when empty, when `max_width` is `+inf`, or when it already fits.
/// Returns an empty string when `max_width` is `NaN`, `<= 0.0`, narrower than `ellipsis`, or when
/// `measure` yields a non-finite or negative width.
pub(crate) fn truncate_placeholder(
    text: &str,
    max_width: f32,
    ellipsis: &str,
    measure: &impl Fn(&str) -> f32,
) -> String {
    if text.is_empty() || max_width.is_nan() || max_width <= 0.0 {
        return String::new();
    }
    if max_width == f32::INFINITY {
        return text.to_owned();
    }
    let full_w = measure(text);
    if !full_w.is_finite() || full_w < 0.0 {
        return String::new();
    }
    if full_w <= max_width + FIT_EPS_PX {
        return text.to_owned();
    }
    if !fits_width(measure(ellipsis), max_width) {
        return String::new();
    }
    let boundaries: Vec<usize> = text.grapheme_indices(true).map(|(idx, _)| idx).collect();
    if boundaries.is_empty() {
        return String::new();
    }
    let (mut lo, mut hi) = (0usize, boundaries.len() - 1);
    let mut buf = String::with_capacity(text.len().saturating_add(ellipsis.len()));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        buf.clear();
        buf.push_str(&text[..boundaries[mid]]);
        buf.push_str(ellipsis);
        if fits_width(measure(&buf), max_width) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    buf.clear();
    buf.push_str(&text[..boundaries[lo]]);
    buf.push_str(ellipsis);
    buf
}

/// Shapes and paints a sanitized single-line placeholder inside `bounds`, ellipsizing cleanly on
/// an extended grapheme boundary whenever the full line exceeds the available (clip) width.
pub(crate) fn paint_placeholder(
    raw: &SharedString,
    bounds: Bounds<Pixels>,
    prompt_suggestion: bool,
    layout: &TextLayout,
    run: TextRun,
    window: &mut Window,
    cx: &mut App,
) {
    let ph = sanitize_placeholder(raw);
    if ph.is_empty() {
        return;
    }
    let clip = placeholder_clip_bounds(bounds, prompt_suggestion);
    if !is_finite_bounds(bounds) || !is_finite_bounds(clip) {
        return;
    }
    let max_w = design(clip.size.width);
    if max_w <= 0.0 {
        return;
    }
    let mut full_run = run.clone();
    full_run.len = ph.len();
    let full = window
        .text_system()
        .shape_line(ph.clone(), layout.font_size, &[full_run], None);
    let full_w = design(full.width);
    if !full_w.is_finite() || full_w < 0.0 {
        return;
    }
    let shaped = if full_w <= max_w + FIT_EPS_PX {
        full
    } else {
        let fitted = truncate_placeholder(ph.as_ref(), max_w, PLACEHOLDER_ELLIPSIS, &|s| {
            if s.is_empty() {
                0.0
            } else {
                design(shape_single(s.to_owned(), layout.font_size, &run, window).width())
            }
        });
        if fitted.is_empty() {
            return;
        }
        shape_single(fitted, layout.font_size, &run, window)
    };
    let metrics = caret_font_metrics(layout, window);
    let dy = text_baseline_shift_for_metrics(
        bounds.origin.y,
        layout.line_height,
        shaped.ascent,
        shaped.descent,
        metrics,
        window.scale_factor(),
    );
    let origin = point(bounds.origin.x, bounds.origin.y + dy);
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        let _ = shaped.paint(
            origin,
            layout.line_height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DEFAULT_PORTAL_PLACEHOLDER;

    fn grapheme_width(s: &str) -> f32 {
        s.graphemes(true).count() as f32 * 8.0
    }

    #[test]
    fn placeholder_stays_untruncated_when_wide_and_ellipsizes_when_narrow() {
        let ph = DEFAULT_PORTAL_PLACEHOLDER;
        let full_w = grapheme_width(ph);
        assert_eq!(
            truncate_placeholder(ph, full_w + 40.0, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            ph
        );
        assert_eq!(
            truncate_placeholder(ph, full_w, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            ph
        );
        assert_eq!(
            truncate_placeholder(ph, full_w - 0.005, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            ph
        );
        assert_eq!(
            truncate_placeholder(ph, f32::INFINITY, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            ph
        );

        let cut = truncate_placeholder(ph, 12.0 * 8.0, PLACEHOLDER_ELLIPSIS, &grapheme_width);
        assert_eq!(cut, "Ask Hermes …");
        assert!(grapheme_width(&cut) <= 12.0 * 8.0);
        assert!(cut.ends_with(PLACEHOLDER_ELLIPSIS));

        let mid = truncate_placeholder(ph, 14.5 * 8.0, PLACEHOLDER_ELLIPSIS, &grapheme_width);
        assert_eq!(mid, "Ask Hermes an…");
        assert!(grapheme_width(&mid) <= 14.5 * 8.0);
        assert_ne!(mid, ph);
    }

    #[test]
    fn placeholder_handles_empty_tiny_non_finite_and_multibyte_graphemes() {
        assert_eq!(
            truncate_placeholder("", 100.0, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            ""
        );
        assert_eq!(
            truncate_placeholder("Ask", 8.0, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            PLACEHOLDER_ELLIPSIS
        );
        for tiny in [7.9, 1.0, 0.0, -5.0, f32::NAN, f32::NEG_INFINITY] {
            assert_eq!(
                truncate_placeholder("Ask", tiny, PLACEHOLDER_ELLIPSIS, &grapheme_width),
                ""
            );
        }
        assert_eq!(
            truncate_placeholder("Ask", 100.0, PLACEHOLDER_ELLIPSIS, &|_| f32::NAN),
            ""
        );
        assert_eq!(
            truncate_placeholder("Ask", 100.0, PLACEHOLDER_ELLIPSIS, &|_| -1.0),
            ""
        );

        let combining = "e\u{0301}e\u{0301}e\u{0301}";
        assert_eq!(
            truncate_placeholder(combining, 16.0, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            "e\u{0301}…"
        );
        let zwj = "👨\u{200d}👩\u{200d}👧\u{200d}👦🚀x";
        assert_eq!(
            truncate_placeholder(zwj, 16.0, PLACEHOLDER_ELLIPSIS, &grapheme_width),
            "👨\u{200d}👩\u{200d}👧\u{200d}👦…"
        );
        for sample in [combining, zwj, "café naïve", "你好世界测试"] {
            for w in 0..=40 {
                let limit = w as f32 * 2.0;
                let out =
                    truncate_placeholder(sample, limit, PLACEHOLDER_ELLIPSIS, &grapheme_width);
                assert!(grapheme_width(&out) <= limit + FIT_EPS_PX);
                assert!(out.is_empty() || out == sample || out.ends_with(PLACEHOLDER_ELLIPSIS));
            }
        }
    }
}
