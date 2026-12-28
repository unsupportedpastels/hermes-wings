use super::*;

/// Runs for a text whose chips are found in it.
pub(crate) fn build_text_runs(
    text: &str,
    font: gpui::Font,
    color: Hsla,
    marked: Option<&Range<usize>>,
    highlight: bool,
    theme: &Theme,
) -> Vec<TextRun> {
    let chips = if highlight {
        chip_spans(text)
    } else {
        Vec::new()
    };
    text_runs(text, font, color, marked, &chips, theme)
}

#[test]
fn non_finite_pixels_and_empty_rows_never_poison_or_panic() {
    let (o, fin) = (px(0.0), |p: Pixels| p.as_f32().is_finite());
    let pos = |p: Pixels| fin(p) && p.as_f32() >= 1.0;
    let sx = |p, c, w| compute_scroll_x(true, px(p), px(c), px(w));
    let bads = [f32::NAN, -f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for v in bads {
        assert_eq!(finite_px(px(v), 12.0), px(12.0));
        assert!([sx(5.0, 10.0, v), sx(5.0, v, 100.0), sx(v, 10.0, 100.0)] == [o; 3]);
    }
    assert!(sx(-5.0, -2.0, 100.0) == o && sx(0.0, 120.0, 100.0) == px(23.0));
    let lines: Rc<[WrappedLine]> = Rc::from([WrappedLine::default(), WrappedLine::default()]);
    let mut layout = TextLayout {
        text: SharedString::new_static("a🚀b"),
        marked_range: None,
        single_line: false,
        masked: false,
        wrap_width: Some(px(100.0)),
        font_size: px(14.0),
        line_height: o,
        font: gpui::Font::default(),
        theme: Theme::dark(),
        selected_ink: None,
        side: Default::default(),
        lines: Rc::clone(&lines),
        rows: Rc::from(Vec::<VisualRow>::new()),
        shown: Shown::default(),
    };
    let b = Bounds::new(point(o, o), size(px(100.0), px(20.0)));
    assert!(layout.hit_test(b, o, point(px(5.0), px(5.0))) == (0, false));
    assert!(layout.to_source(3) == 1 && layout.to_source(99) == 6);
    layout.rows = Rc::from(collect_visual_rows(&input_rtl::Shaped::unmoved(vec![
        WrappedLine::default(),
        WrappedLine::default(),
    ])));
    for y in bads.into_iter().chain([0.0, 5.0]) {
        let _ = layout.hit_test(b, px(f32::NAN), point(px(f32::NAN), px(y)));
        let r = layout.row_rect(Bounds::new(point(px(y), px(y)), b.size), px(y), 0, &(0..1));
        assert!(fin(r.origin.x) && fin(r.origin.y) && pos(r.size.width) && pos(r.size.height));
    }
    layout.line_height = px(20.0);
    let exp = Bounds::new(point(o, px(20.0)), size(px(1.0), px(20.0)));
    assert_eq!(layout.row_rect(b, o, 1, &(0..0)), exp);
    layout.line_height = px(f32::MAX);
    let p = point(px(f32::MAX), px(f32::MAX));
    let r = layout.row_rect(Bounds::new(p, b.size), px(-f32::MAX), 1, &(0..0));
    assert!(fin(r.origin.x) && fin(r.origin.y) && r.size.width == px(1.0));
}

#[test]
fn single_line_replace_and_mark_remaps_utf16_selection_across_crlf() {
    use crate::draft::Draft;
    use crate::input::replace_and_mark_draft;
    let mut single = Draft::default();
    assert!(replace_and_mark_draft(
        &mut single,
        true,
        None,
        "a\r\nb",
        Some(3..4)
    ));
    assert_eq!(
        (single.state.text.as_str(), single.selection()),
        ("a b", 2..3)
    );
    let mut multi = Draft::default();
    assert!(replace_and_mark_draft(
        &mut multi,
        false,
        None,
        "a\r\nb",
        Some(3..4)
    ));
    assert_eq!(
        (multi.state.text.as_str(), multi.selection()),
        ("a\nb", 2..3)
    );
    let mut emoji = Draft::default();
    replace_and_mark_draft(&mut emoji, true, None, "🌱\r\nb", Some(4..5));
    assert_eq!(
        (emoji.state.text.as_str(), emoji.selected_text()),
        ("🌱 b", Some("b"))
    );
    let mut mid = Draft::default();
    replace_and_mark_draft(&mut mid, true, None, "a\r\nb", Some(2..4));
    assert_eq!((mid.selection(), mid.selected_text()), (2..3, Some("b")));
    let mut cr2 = Draft::default();
    replace_and_mark_draft(&mut cr2, true, None, "\r\r\nb", Some(3..4));
    assert_eq!(
        (cr2.state.text.as_str(), cr2.selected_text()),
        ("  b", Some("b"))
    );
}

#[test]
fn snap_wrap_width_floors_to_device_pixels_and_guards_non_finite() {
    use input_wrap::snap_wrap_width;
    assert_eq!(snap_wrap_width(px(270.0), 1.0), px(270.0));
    assert_eq!(snap_wrap_width(px(270.4), 1.0), px(270.0));
    assert_eq!(snap_wrap_width(px(270.9), 1.0), px(270.0));
    assert_eq!(snap_wrap_width(px(270.5), 2.0), px(270.5));
    assert_eq!(snap_wrap_width(px(270.75), 2.0), px(270.5));
    assert_eq!(snap_wrap_width(px(270.25), 2.0), px(270.0));
    assert_eq!(snap_wrap_width(px(0.0), 1.0), px(1.0));
    assert_eq!(snap_wrap_width(px(0.4), 2.0), px(1.0));
    assert_eq!(snap_wrap_width(px(f32::NAN), 1.0), px(1.0));
    assert_eq!(snap_wrap_width(px(f32::INFINITY), 2.0), px(1.0));
    assert_eq!(snap_wrap_width(px(270.4), 0.0), px(270.4));
    assert_eq!(snap_wrap_width(px(270.4), f32::NAN), px(270.4));
}

#[test]
fn pick_measured_layout_prefers_latest_entry_within_one_device_pixel_and_checks_font() {
    use gpui::{FontStyle, FontWeight};
    use input_wrap::{pick_measured_layout, record_measured_layout};
    let make = |wrap_w: f32, font: Font| TextLayout {
        text: SharedString::new_static("hello"),
        marked_range: None,
        single_line: false,
        masked: false,
        wrap_width: Some(px(wrap_w)),
        font_size: px(15.0),
        line_height: px(22.0),
        font,
        theme: Theme::dark(),
        selected_ink: None,
        side: Default::default(),
        lines: Rc::from([WrappedLine::default()]),
        rows: Rc::from(Vec::<VisualRow>::new()),
        shown: Shown::default(),
    };
    let body = gpui::font("Wings Sans");
    let opts = ShapeOptions {
        single_line: false,
        masked: false,
        wrap_width: Some(px(312.0)),
        font_size: px(15.0),
        line_height: px(22.0),
        font: body.clone(),
        theme: Theme::dark(),
        selected_ink: None,
    };
    let mut cache = Vec::new();
    // Probe at 312.0 followed by final layout at 311.0 (from 311.6 floored at 1x).
    record_measured_layout(&mut cache, make(312.0, body.clone()));
    record_measured_layout(&mut cache, make(311.0, body.clone()));
    assert_eq!(
        pick_measured_layout(&cache, "hello", &None, &opts, px(312.0), 1.0)
            .and_then(|l| l.wrap_width),
        Some(px(311.0))
    );
    // At 2x Retina, 1dp is 0.5px, so 311.0 is outside [311.5, 312.0]; 312.0 matches.
    assert_eq!(
        pick_measured_layout(&cache, "hello", &None, &opts, px(312.0), 2.0)
            .and_then(|l| l.wrap_width),
        Some(px(312.0))
    );
    // Recording 312.0 again deduplicates and promotes it to newest.
    record_measured_layout(&mut cache, make(312.0, body.clone()));
    assert_eq!(cache.len(), 2);
    assert_eq!(
        pick_measured_layout(&cache, "hello", &None, &opts, px(312.0), 1.0)
            .and_then(|l| l.wrap_width),
        Some(px(312.0))
    );
    // Narrower bounds or >1dp wider bounds miss; mismatched font family/weight/style miss.
    assert!(pick_measured_layout(&cache, "hello", &None, &opts, px(310.0), 1.0).is_none());
    assert!(pick_measured_layout(&cache, "hello", &None, &opts, px(314.0), 1.0).is_none());
    assert!(pick_measured_layout(&cache, "hello", &None, &opts, px(f32::NAN), 1.0).is_none());
    for bad in [
        Font::default(),
        Font {
            weight: FontWeight::BOLD,
            ..body.clone()
        },
        Font {
            style: FontStyle::Italic,
            ..body.clone()
        },
    ] {
        let bad_opts = ShapeOptions {
            font: bad,
            ..opts.clone()
        };
        assert!(pick_measured_layout(&cache, "hello", &None, &bad_opts, px(312.0), 1.0).is_none());
    }
}

#[test]
fn clamp_scroll_target_y_never_overshoots_zero_or_max_offset() {
    use crate::view::clamp_scroll_target_y;
    assert_eq!(clamp_scroll_target_y(0.0, -22.0, 0.0), 0.0);
    assert_eq!(clamp_scroll_target_y(0.0, -22.0, 10.0), -10.0);
    assert_eq!(clamp_scroll_target_y(-10.0, -22.0, 10.0), -10.0);
    assert_eq!(clamp_scroll_target_y(-50.0, 22.0, 50.0), -28.0);
    assert_eq!(clamp_scroll_target_y(-10.0, 40.0, 50.0), 0.0);
    assert_eq!(clamp_scroll_target_y(-5.0, -10.0, -2.0), 0.0);
}
