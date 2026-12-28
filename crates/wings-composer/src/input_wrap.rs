//! Device-pixel wrap-width snapping and frame-local layout sharing between
//! [`crate::input_element::ComposerInputElement`]'s `request_layout` measurement
//! closure and its `prepaint` pass.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{Hsla, Pixels, SharedString, TextRun, Window, px};

use crate::input::{ComposerInput, sanitize_for_mode};
use crate::input_element::{MASK_BULLET_LEN, ShapeOptions, TextLayout};
use crate::session_titles::Shown;

pub(crate) fn sanitize_placeholder(raw: &SharedString) -> SharedString {
    if raw.contains(['\r', '\n']) {
        sanitize_for_mode(raw, true).into()
    } else {
        raw.clone()
    }
}

/// Maps a UTF-8 byte offset in `text` to its byte offset in the bullet-masked display string.
pub(crate) fn masked_byte_to_display(text: &str, byte_offset: usize) -> usize {
    let clamped = text.floor_char_boundary(byte_offset);
    text[..clamped].chars().count() * MASK_BULLET_LEN
}

/// Maps a byte offset in the bullet-masked display string back to the matching byte offset in `text`.
pub(crate) fn display_to_masked_byte(text: &str, display_offset: usize) -> usize {
    let char_index = display_offset / MASK_BULLET_LEN;
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(idx, _)| idx)
}

/// Per-frame layouts shaped during Taffy's `measure` callback so `prepaint` reuses
/// the exact wrap breaks and row count that determined the element's laid-out height.
pub(crate) type MeasuredLayouts = Rc<RefCell<Vec<TextLayout>>>;

const WRAP_EPS_PX: f32 = 1e-3;

fn device_pixel_step(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        1.0 / scale_factor
    } else {
        1.0
    }
}

/// Floors `width` onto the device-pixel grid (clamped to `>= 1px`) so measurement
/// never wraps wider than GPUI's post-layout edge-snapped bounds.
pub(crate) fn snap_wrap_width(width: Pixels, scale_factor: f32) -> Pixels {
    let w = f32::from(width);
    if !w.is_finite() {
        return px(1.0);
    }
    let clamped = w.max(1.0);
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return px(clamped);
    }
    let scaled = clamped * scale_factor;
    if !scaled.is_finite() {
        return px(clamped);
    }
    px((scaled.floor() / scale_factor).max(1.0))
}

/// Records `layout` as the most recent measurement for its `wrap_width`.
pub(crate) fn record_measured_layout(cached: &mut Vec<TextLayout>, layout: TextLayout) {
    cached.retain(|existing| existing.wrap_width != layout.wrap_width);
    cached.push(layout);
}

/// Picks the most recent measured layout from the current frame whose `wrap_width`
/// fits within `bounds_width` and stays within one device pixel of it.
pub(crate) fn pick_measured_layout(
    cached: &[TextLayout],
    text: &str,
    marked_range: &Option<Range<usize>>,
    opts: &ShapeOptions,
    bounds_width: Pixels,
    scale_factor: f32,
) -> Option<TextLayout> {
    let bw = f32::from(bounds_width);
    if !bw.is_finite() {
        return None;
    }
    let max_gap = device_pixel_step(scale_factor) + WRAP_EPS_PX;
    cached
        .iter()
        .rev()
        .find(|layout| {
            let Some(wrap_w) = layout.wrap_width.map(f32::from) else {
                return false;
            };
            bw >= wrap_w - WRAP_EPS_PX
                && bw - wrap_w <= max_gap
                && layout.matches_ignoring_wrap(text, marked_range, opts)
        })
        .cloned()
}

/// Resolves the wrapped row count during `request_measured_layout` and caches the
/// matching `TextLayout` in `measured` for reuse by `prepaint`.
pub(crate) fn measure_wrapped_rows(
    state: &ComposerInput,
    opts: ShapeOptions,
    measured: &MeasuredLayouts,
    window: &Window,
) -> usize {
    if state.text().is_empty() {
        return 1;
    }
    let layout = if let Some(cached) = state.last_layout.as_ref()
        && cached.matches(state.text(), &state.draft.mark, &opts)
    {
        cached.clone()
    } else if let Some(cached) = measured
        .borrow()
        .iter()
        .rev()
        .find(|l| l.matches(state.text(), &state.draft.mark, &opts))
        .cloned()
    {
        cached
    } else {
        let theme = opts.theme;
        TextLayout::shape(
            SharedString::from(state.text().to_owned()),
            state.draft.mark.clone(),
            opts,
            window,
            &theme,
        )
    };
    let rows = layout.row_count();
    record_measured_layout(&mut measured.borrow_mut(), layout);
    rows
}

/// Resolves the `TextLayout` used during `prepaint`, preferring the frame-local
/// layout produced by `request_measured_layout` whenever its wrap width agrees with
/// `bounds_width` within one device pixel.
pub(crate) fn resolve_prepaint_layout(
    state: &ComposerInput,
    opts: ShapeOptions,
    measured: &MeasuredLayouts,
    bounds_width: Pixels,
    window: &Window,
) -> TextLayout {
    if !opts.single_line
        && let Some(hit) = pick_measured_layout(
            &measured.borrow(),
            state.text(),
            &state.draft.mark,
            &opts,
            bounds_width,
            window.scale_factor(),
        )
    {
        return hit;
    }
    if let Some(cached) = state.last_layout.as_ref()
        && cached.matches(state.text(), &state.draft.mark, &opts)
    {
        return cached.clone();
    }
    let theme = opts.theme;
    TextLayout::shape(
        SharedString::from(state.text().to_owned()),
        state.draft.mark.clone(),
        opts,
        window,
        &theme,
    )
}

/// Splits `runs` at the display range for `sel` (if non-empty) and recolors that span to `ink`.
pub(crate) fn recolor_selection(
    runs: Vec<TextRun>,
    sel: Option<&Range<usize>>,
    raw: &str,
    masked: bool,
    shown: &Shown,
    ink: Hsla,
) -> Vec<TextRun> {
    let Some(sel) = sel.filter(|r| !r.is_empty()) else {
        return runs;
    };
    let map = |at: usize| {
        if masked {
            masked_byte_to_display(raw, at)
        } else {
            shown.to_display(raw.floor_char_boundary(at))
        }
    };
    let (ds, de) = (map(sel.start), map(sel.end));
    if ds >= de {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0usize;
    for run in runs {
        let end = pos + run.len;
        if end <= ds || pos >= de {
            out.push(run);
        } else {
            let mut push = |len: usize, selected: bool| {
                if len > 0 {
                    let mut part = run.clone();
                    part.len = len;
                    if selected {
                        part.color = ink;
                    }
                    out.push(part);
                }
            };
            let mid_start = pos.max(ds);
            let mid_end = end.min(de);
            push(mid_start - pos, false);
            push(mid_end - mid_start, true);
            push(end - mid_end, false);
        }
        pos = end;
    }
    out
}

pub(crate) fn remap_crlf_u16(raw: &str, units: usize) -> usize {
    let (mut n, mut out, mut prev_cr) = (0, 0, false);
    for c in raw.chars() {
        let u = c.len_utf16();
        if n + u > units {
            break;
        }
        n += u;
        out += usize::from(!(prev_cr && c == '\n')) * u;
        prev_cr = c == '\r';
    }
    out
}
