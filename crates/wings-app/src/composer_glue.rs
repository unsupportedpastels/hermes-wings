//! Regression tests verifying composer layout stability across wrap boundaries,
//! differing body vs. default font metrics, fractional-width snapping, and expansion.

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{
        AppContext, Bounds, Context, DevicePixels, Entity, EntityInputHandler, Focusable, Font,
        FontId, FontMetrics, FontRun, GlyphId, IntoElement, LineLayout, NoopTextSystem,
        ParentElement, Pixels, PlatformTextSystem, Render, RenderGlyphParams, Result, ShapedGlyph,
        ShapedGlyphs, ShapedRun, Size, Styled, TestAppContext, TestDispatcher, TextRenderingMode,
        VisualTestContext, Window, div, point, px, size,
    };
    use wings_composer::ComposerInput;
    use wings_composer::menus::TriggerBounds;
    use wings_composer::model::{ComposerState, EffortLevel};
    use wings_composer::view::{COMPOSER_MIN_HEIGHT_PX, render_composer_with_bounds};
    use wings_ui::Theme;

    /// Text system where `"Wings Sans"` and GPUI's default fallback font have distinct
    /// glyph advances, mirroring macOS (`WingsSans-Regular` vs. `.SFNS-Regular`).
    struct DualFontTextSystem {
        default_em: f32,
        body_em: f32,
    }

    impl DualFontTextSystem {
        fn em_for(&self, id: FontId) -> f32 {
            if id.0 == 2 {
                self.body_em
            } else {
                self.default_em
            }
        }
    }

    impl PlatformTextSystem for DualFontTextSystem {
        fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> Result<()> {
            Ok(())
        }
        fn all_font_names(&self) -> Vec<String> {
            vec![".SystemUIFont".into(), "Wings Sans".into()]
        }
        fn font_id(&self, descriptor: &Font) -> Result<FontId> {
            Ok(FontId(if descriptor.family == "Wings Sans" {
                2
            } else {
                1
            }))
        }
        fn font_metrics(&self, id: FontId) -> FontMetrics {
            NoopTextSystem::new().font_metrics(id)
        }
        fn typographic_bounds(&self, id: FontId, glyph: GlyphId) -> Result<Bounds<f32>> {
            NoopTextSystem::new().typographic_bounds(id, glyph)
        }
        fn advance(&self, id: FontId, _: GlyphId) -> Result<Size<f32>> {
            Ok(size(self.em_for(id) * 1000.0, 0.0))
        }
        fn glyph_for_char(&self, id: FontId, ch: char) -> Option<GlyphId> {
            NoopTextSystem::new().glyph_for_char(id, ch)
        }
        fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
            NoopTextSystem::new().glyph_raster_bounds(params)
        }
        fn rasterize_glyph(
            &self,
            params: &RenderGlyphParams,
            bounds: Bounds<DevicePixels>,
        ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
            NoopTextSystem::new().rasterize_glyph(params, bounds)
        }
        fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
            let id = runs.first().map_or(FontId(1), |r| r.font_id);
            let adv = font_size * self.em_for(id);
            let mut pos = px(0.0);
            let mut glyphs = ShapedGlyphs::default();
            for (index, _) in text.char_indices() {
                glyphs.push(ShapedGlyph {
                    id: GlyphId(1),
                    position: point(pos, px(0.0)),
                    index,
                    is_emoji: false,
                });
                pos += adv;
            }
            let runs = if glyphs.is_empty() {
                Vec::new()
            } else {
                vec![ShapedRun {
                    font_id: id,
                    glyphs,
                }]
            };
            LineLayout {
                font_size,
                width: pos,
                ascent: font_size * 0.8,
                descent: font_size * -0.2,
                runs,
                len: text.len(),
            }
        }
        fn recommended_rendering_mode(&self, id: FontId, fs: Pixels) -> TextRenderingMode {
            NoopTextSystem::new().recommended_rendering_mode(id, fs)
        }
    }

    struct ComposerHost {
        input: Entity<ComposerInput>,
        state: ComposerState,
        tb: TriggerBounds,
        pad_left: f32,
        frames: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for ComposerHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let frames = Rc::clone(&self.frames);
            let composer = render_composer_with_bounds(
                &self.state,
                Some(self.input.clone().into_any_element()),
                &self.tb,
                &Theme::dark(),
                |_, _, _| {},
            );
            div()
                .size_full()
                .pl(px(self.pad_left))
                .flex()
                .flex_col()
                .justify_end()
                .child(composer)
                .on_children_prepainted(move |children, _, _| {
                    if let Some(bounds) = children.first() {
                        frames.borrow_mut().push(f32::from(bounds.size.height));
                    }
                })
        }
    }

    fn pump_frames(v: &mut VisualTestContext, count: usize) {
        for _ in 0..count {
            v.run_until_parked();
            v.update(|win, app| {
                win.refresh();
                win.draw(app).clear(app);
            });
        }
    }

    fn open_host(
        cx: &mut TestAppContext,
        win_w: f32,
        pad_left: f32,
        scale: f32,
        frames: Rc<RefCell<Vec<f32>>>,
    ) -> (gpui::WindowHandle<ComposerHost>, VisualTestContext) {
        cx.update(|app| Theme::dark().set_global(app));
        let win = cx.open_window(size(px(win_w), px(400.0)), |_, cx| {
            let input = cx.new(|cx| ComposerInput::new("Ask", false, cx));
            let state = ComposerState {
                focused: true,
                model_display: "Hermes Pro".into(),
                effort_label: "Med".into(),
                effort_levels: vec![EffortLevel::Medium],
                ..ComposerState::default()
            };
            ComposerHost {
                input,
                state,
                tb: TriggerBounds::new(),
                pad_left,
                frames,
            }
        });
        cx.simulate_window_scale_factor_change(win.into(), scale);
        let mut v = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut v, |h, w, app| w.focus(&h.input.focus_handle(app), app))
            .unwrap();
        pump_frames(&mut v, 2);
        (win, v)
    }

    fn assert_stable_frames(label: &str, step: usize, recorded: &[f32]) {
        assert!(!recorded.is_empty(), "[{label}] step {step} drew no frames");
        let first = recorded[0];
        assert!(
            recorded.iter().all(|&h| (h - first).abs() <= 0.5),
            "[{label}] step {step} bounced across frames: {recorded:?}"
        );
    }

    #[test]
    fn composer_wrap_converges_without_frame_bounce_across_fonts_and_scales() {
        let cases = [
            ("wider-body", 0.50, 0.60, 640.0, 0.0, 1.0, 90),
            ("narrower-body", 0.60, 0.50, 640.0, 0.0, 1.0, 90),
            ("narrow-tier-520", 0.50, 0.60, 536.0, 0.0, 1.0, 90),
            ("wide-900", 0.50, 0.60, 900.0, 0.0, 1.0, 90),
            ("frac-origin-1x", 0.50, 0.60, 640.4, 0.6, 1.0, 80),
            ("frac-origin-2x", 0.50, 0.60, 640.25, 0.3, 2.0, 80),
        ];
        for (label, default_em, body_em, win_w, pad_left, scale, chars) in cases {
            let ts = Arc::new(DualFontTextSystem {
                default_em,
                body_em,
            });
            let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, ts);
            let frames = Rc::new(RefCell::new(Vec::new()));
            let (win, mut v) = open_host(&mut cx, win_w, pad_left, scale, Rc::clone(&frames));
            assert_eq!(
                v.debug_bounds("portal-composer").unwrap().size.height,
                px(COMPOSER_MIN_HEIGHT_PX),
                "[{label}] empty resting composer height must remain unchanged"
            );
            let mut saw_wrapped = false;
            for n in 1..=chars {
                frames.borrow_mut().clear();
                let ch = if n % 7 == 0 { " " } else { "a" };
                win.update(&mut v, |h, w, app| {
                    h.input.update(app, |inp, icx| {
                        inp.replace_text_in_range(None, ch, w, icx);
                    });
                    h.state.text = h.input.read(app).text().to_owned();
                    app.notify();
                })
                .unwrap();
                pump_frames(&mut v, 10);
                let recorded = frames.borrow().clone();
                assert_stable_frames(label, n, &recorded);
                assert_eq!(
                    recorded.len(),
                    11,
                    "[{label}] step {n} triggered spurious extra refresh frames: {recorded:?}"
                );
                if recorded[0] > COMPOSER_MIN_HEIGHT_PX + 1.0 {
                    saw_wrapped = true;
                }
            }
            assert!(saw_wrapped, "[{label}] expected text to wrap/expand");
            // Also verify backspacing across the 73->72 and wrap boundaries never bounces.
            let full_text = win
                .read_with(&v, |h, app| h.input.read(app).text().to_owned())
                .unwrap();
            for keep in [73usize, 72, 60, 45, 38, 28, 12] {
                if keep >= full_text.len() {
                    continue;
                }
                frames.borrow_mut().clear();
                let shortened = full_text[..keep].to_owned();
                win.update(&mut v, |h, _, app| {
                    h.input
                        .update(app, |inp, icx| inp.set_text(shortened.clone(), icx));
                    h.state.text = shortened;
                    app.notify();
                })
                .unwrap();
                pump_frames(&mut v, 10);
                let recorded = frames.borrow().clone();
                assert_stable_frames(label, 500 + keep, &recorded);
                if keep == 12 {
                    assert!(
                        (recorded[0] - COMPOSER_MIN_HEIGHT_PX).abs() <= 0.5,
                        "[{label}] shortened draft did not shrink back: {recorded:?}"
                    );
                }
            }

            // Clearing back to empty shrinks cleanly to the compact single-line height.
            frames.borrow_mut().clear();
            win.update(&mut v, |h, _, app| {
                h.input.update(app, |inp, icx| inp.clear(icx));
                h.state.text.clear();
                app.notify();
            })
            .unwrap();
            pump_frames(&mut v, 10);
            let cleared = frames.borrow().clone();
            assert_stable_frames(label, 999, &cleared);
            assert!(
                (cleared[0] - COMPOSER_MIN_HEIGHT_PX).abs() <= 0.5,
                "[{label}] expected shrink back to {COMPOSER_MIN_HEIGHT_PX}, got {cleared:?}"
            );
        }
    }

    #[test]
    fn composer_wrap_past_max_height_stays_capped_without_oscillation() {
        let ts = Arc::new(DualFontTextSystem {
            default_em: 0.50,
            body_em: 0.60,
        });
        let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, ts);
        let frames = Rc::new(RefCell::new(Vec::new()));
        let (win, mut v) = open_host(&mut cx, 536.0, 0.0, 1.0, Rc::clone(&frames));
        let line = "aaaaaa ".repeat(8);
        let mut final_heights = Vec::new();
        for count in 1..=14usize {
            frames.borrow_mut().clear();
            let draft = vec![line.as_str(); count].join("\n");
            win.update(&mut v, |h, _, app| {
                h.input
                    .update(app, |inp, icx| inp.set_text(draft.clone(), icx));
                h.state.text = draft;
                app.notify();
            })
            .unwrap();
            pump_frames(&mut v, 10);
            let recorded = frames.borrow().clone();
            assert_stable_frames("max-height", count, &recorded);
            final_heights.push(recorded[0]);
        }
        // Once the editor hits COMPOSER_EDITOR_MAX_HEIGHT_PX (240px), the composer card
        // stays capped and stops growing across subsequent lines.
        let (h12, h13, h14) = (final_heights[11], final_heights[12], final_heights[13]);
        assert!(
            h12 > 240.0 && h12 <= 340.0 && (h13 - h12).abs() <= 0.5 && (h14 - h13).abs() <= 0.5,
            "expected capped composer height across lines 12..=14, got {final_heights:?}"
        );
    }

    #[test]
    fn composer_input_fractional_width_edge_snap_matches_measured_rows() {
        // 30 glyphs at 15px * 0.6005 = 270.225px: fits in un-snapped 270.4px, wraps in snapped 270.0px.
        let ts = Arc::new(DualFontTextSystem {
            default_em: 0.6005,
            body_em: 0.6005,
        });
        let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, ts);
        cx.update(|app| Theme::dark().set_global(app));
        struct BoxHost {
            input: Entity<ComposerInput>,
            heights: Rc<RefCell<Vec<(f32, f32)>>>,
            box_w: f32,
            pad_left: f32,
        }
        impl Render for BoxHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let heights = Rc::clone(&self.heights);
                div().size_full().pl(px(self.pad_left)).child(
                    div()
                        .w(px(self.box_w))
                        .child(self.input.clone().into_any_element())
                        .on_children_prepainted(move |children, _, _| {
                            if let Some(b) = children.first() {
                                heights
                                    .borrow_mut()
                                    .push((f32::from(b.size.width), f32::from(b.size.height)));
                            }
                        }),
                )
            }
        }
        for (scale, pad_left, box_w) in [(1.0, 0.6, 270.4), (1.0, 0.4, 270.4), (2.0, 0.3, 270.25)] {
            let heights = Rc::new(RefCell::new(Vec::new()));
            let href = Rc::clone(&heights);
            let win = cx.open_window(size(px(400.0), px(200.0)), |_, cx| {
                let input = cx.new(|cx| ComposerInput::new("", false, cx));
                BoxHost {
                    input,
                    heights: href,
                    box_w,
                    pad_left,
                }
            });
            cx.simulate_window_scale_factor_change(win.into(), scale);
            let mut v = VisualTestContext::from_window(win.into(), &cx);
            pump_frames(&mut v, 2);
            heights.borrow_mut().clear();
            win.update(&mut v, |h, _, app| {
                h.input
                    .update(app, |inp, icx| inp.set_text("a".repeat(30), icx));
                app.notify();
            })
            .unwrap();
            pump_frames(&mut v, 10);
            let recorded = heights.borrow().clone();
            assert!(!recorded.is_empty());
            let first = recorded[0];
            assert!(
                recorded.iter().all(|&s| (s.1 - first.1).abs() <= 0.5),
                "scale={scale} pad={pad_left} w={box_w} bounced: {recorded:?}"
            );
            assert!(
                first.1 > 22.0,
                "scale={scale} pad={pad_left} w={box_w} clipped wrapped 2nd row: {recorded:?}"
            );
        }
    }
}
