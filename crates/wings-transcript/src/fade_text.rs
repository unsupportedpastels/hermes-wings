//! One line of text that fades out where it is cut (`components/ui/fade-text.tsx`).
//!
//! The letters themselves fade, so the text works on any background and under the pointer.

use std::ops::Range;
use wings_ui::scale::{design, px};

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, Element, ElementId, GlobalElementId, HighlightStyle,
    InspectorElementId, LayoutId, Pixels, ShapedLine, SharedString, Style, TextAlign, TextRun,
    Window, size,
};

/// Width of the fade (`fadeWidth`, 3rem).
const FADE_PX: f32 = 48.0;

type Spans = Vec<(Range<usize>, HighlightStyle)>;

pub(crate) struct FadeText {
    text: SharedString,
    spans: Spans,
    find: Option<crate::find::marks::FindTextBinding>,
}

pub(crate) fn fade_text(text: impl Into<SharedString>, spans: Spans) -> FadeText {
    let text = text.into();
    let (text, spans) = match text.find('\n') {
        // One line only, as the shaper requires.
        Some(_) => (text.replace(['\n', '\r'], " ").into(), spans),
        None => (text, spans),
    };
    FadeText {
        text,
        spans,
        find: crate::find::marks::capture_text_binding(),
    }
}

/// How much of a letter at `x` shows in a line `width` wide.
fn shown_at(x: f32, width: f32) -> f32 {
    ((width - x) / FADE_PX).clamp(0.0, 1.0)
}

/// Splits `runs` into one run per letter inside the fade, and drops what lies past the edge.
fn fade_runs(line: &ShapedLine, text: &str, runs: &[TextRun], width: f32) -> (usize, Vec<TextRun>) {
    let mut out: Vec<TextRun> = Vec::new();
    let (mut at, mut end) = (0, 0);
    for run in runs {
        let stop = at + run.len;
        for (i, c) in text[at..stop].char_indices() {
            let start = at + i;
            let x = design(line.x_for_index(start));
            if x >= width {
                return (end, out);
            }
            let after = start + c.len_utf8();
            let middle = f32::midpoint(x, design(line.x_for_index(after)));
            let alpha = shown_at(middle, width);
            let same = alpha >= 1.0 && start > at;
            match out.last_mut().filter(|_| same) {
                Some(last) => last.len += c.len_utf8(),
                None => {
                    let mut letter = run.clone();
                    letter.len = c.len_utf8();
                    letter.color.a *= alpha;
                    out.push(letter);
                }
            }
            end = after;
        }
        at = stop;
    }
    (end, out)
}

impl FadeText {
    fn runs(&self, window: &Window) -> Vec<TextRun> {
        let base = window.text_style();
        let mut runs = Vec::new();
        let mut at = 0;
        for (range, style) in &self.spans {
            if range.start > at {
                runs.push(base.to_run(range.start - at));
            }
            runs.push(base.clone().highlight(*style).to_run(range.len()));
            at = range.end;
        }
        if at < self.text.len() {
            runs.push(base.to_run(self.text.len() - at));
        }
        runs
    }

    fn shape(&self, runs: &[TextRun], len: usize, window: &Window) -> ShapedLine {
        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let text = if len == self.text.len() {
            self.text.clone()
        } else {
            self.text[..len].to_owned().into()
        };
        wings_ui::work::count_transcript_shape();
        window.text_system().shape_line(text, font_size, runs, None)
    }
}

impl Element for FadeText {
    type RequestLayoutState = (ShapedLine, Vec<TextRun>);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let runs = self.runs(window);
        let line = self.shape(&runs, self.text.len(), window);
        let (width, height) = (line.width().ceil(), window.line_height());
        let mut style = Style::default();
        style.min_size.width = px(0.0).into();
        let id = window.request_measured_layout(style, move |known, available, _, _| {
            let room = match available.width {
                AvailableSpace::Definite(room) => width.min(room),
                AvailableSpace::MinContent => px(0.0),
                AvailableSpace::MaxContent => width,
            };
            size(known.width.unwrap_or(room), known.height.unwrap_or(height))
        });
        (id, (line, runs))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (line, _): &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        if let Some(ref binding) = self.find {
            binding.record_line(bounds, window.line_height(), &self.text, line, window);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (line, runs): &mut Self::RequestLayoutState,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (width, height) = (bounds.size.width, window.line_height());
        let faded;
        let line = if line.width() - width > px(1.0) {
            let (len, runs) = fade_runs(line, &self.text, runs, design(width));
            faded = self.shape(&runs, len, window);
            &faded
        } else {
            &*line
        };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let _ = line.paint(bounds.origin, height, TextAlign::Left, None, window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, TextStyle};

    #[gpui::test]
    fn a_long_title_fades_letter_by_letter_and_a_short_one_stays(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, _| {
            let text = "Read crates/wings-transcript/src/h\u{e9}ader/\u{6587}\u{4ef6}.rs";
            let fade = fade_text(text, Vec::new());
            let runs = [TextStyle::default().to_run(text.len())];
            let line = fade.shape(&runs, text.len(), window);
            let full = f32::from(line.width());
            let (len, cut) = fade_runs(&line, text, &runs, full * 0.5);
            assert!(len < text.len() && text.is_char_boundary(len));
            assert_eq!(cut.iter().map(|r| r.len).sum::<usize>(), len);
            assert_eq!(cut[0].color.a, runs[0].color.a, "the start is untouched");
            let alphas: Vec<f32> = cut.iter().map(|r| r.color.a).collect();
            assert!(alphas.windows(2).all(|w| w[0] >= w[1]), "{alphas:?}");
            assert!(*alphas.last().unwrap() < 0.2, "{alphas:?}");
            // Wide enough: nothing changes.
            let (len, whole) = fade_runs(&line, text, &runs, full + FADE_PX);
            assert_eq!((len, whole.len()), (text.len(), 1));
        });
    }

    #[test]
    fn a_title_is_one_line() {
        assert_eq!(fade_text("Ran a\nb", Vec::new()).text, "Ran a b");
        assert_eq!(shown_at(10.0, 200.0), 1.0);
        assert_eq!(shown_at(176.0, 200.0), 0.5);
        assert_eq!(shown_at(250.0, 200.0), 0.0);
    }
}
