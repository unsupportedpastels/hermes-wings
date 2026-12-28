//! The starter lines that take turns in an untouched, empty chat's message box
//! (`portal-placeholder.tsx`).
//!
//! A line holds 9.6 s; then it fades while the next one rises word by word. Any key, click or edit
//! settles on the first line for good. Nothing runs when it is stopped or motion is reduced.

use std::time::{Duration, Instant};
use wings_ui::scale::px;

use gpui::{
    App, Bounds, ContentMask, Context, Hsla, Pixels, SharedString, Task, TextAlign, TextRun,
    Window, point,
};
use wings_tokens::generated::duration_ms as ms;
use wings_ui::Theme;
use wings_ui::tracked_text::shape_single;

use crate::caret_blink::{caret_font_metrics, text_baseline_shift_for_metrics};
use crate::input::ComposerInput;
use crate::input_element::{TextLayout, placeholder_ellipsis};

const HOLD: Duration = Duration::from_millis(9_600);
const RISE_PX: f32 = 5.0;

/// Color role for a resting placeholder hint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HintTone {
    #[default]
    Composer,
    Quiet,
    SidebarLabel,
}

#[derive(Default)]
pub(crate) struct HintCycle {
    /// The chat whose lines these are; it stays after they stopped, so they never start again.
    scope: Option<(u64, String)>,
    lines: Vec<String>,
    at: usize,
    leaving: Option<SharedString>,
    changed: Option<Instant>,
    task: Option<Task<()>>,
    /// Color role when painting the static placeholder.
    pub(crate) tone: HintTone,
}

/// The line to paint, and the change under way.
#[derive(Clone, Default)]
pub(crate) struct Hint {
    pub(crate) text: SharedString,
    leaving: SharedString,
    changed: Option<Instant>,
    tone: HintTone,
}

impl Hint {
    pub(crate) fn ink(&self, theme: &Theme) -> Hsla {
        match self.tone {
            HintTone::Composer => theme.composer_prompt_ink(),
            HintTone::Quiet => theme.text_muted().opacity(0.6),
            HintTone::SidebarLabel => theme.sidebar_label(),
        }
    }
}

impl ComposerInput {
    /// Paints the hint dimmer than in the message box.
    pub fn quiet_hint(&mut self) {
        self.hints.tone = HintTone::Quiet;
    }

    /// Paints the hint with `--portal-sidebar-label` (matching Desktop `.portal-sidebar-search`).
    pub fn sidebar_label_hint(&mut self) {
        self.hints.tone = HintTone::SidebarLabel;
    }

    /// Selects [`wings_ui::Theme::input_selection`] (primary fill and foreground ink) when focused.
    pub fn with_primary_selection(mut self) -> Self {
        self.primary_selection = true;
        self
    }

    /// Lets `lines` take turns in chat `scope`, or stops them with `None`.
    pub fn cycle_hints(
        &mut self,
        scope: Option<(u64, &str)>,
        lines: impl FnOnce(&str) -> Vec<String>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((view, agent)) = scope else {
            return self.settle_hint(cx);
        };
        let known = self.hints.scope.as_ref();
        if known.is_some_and(|(v, a)| *v == view && a == agent) || cx.reduce_motion() {
            return;
        }
        self.hints = HintCycle {
            scope: Some((view, agent.to_owned())),
            lines: lines(agent),
            ..HintCycle::default()
        };
        self.hints.task = Some(cx.spawn(async move |input, cx| {
            loop {
                cx.background_executor().timer(HOLD).await;
                if input.update(cx, Self::next_hint).is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// Whether [`Self::cycle_hints`] with this scope would change anything.
    pub fn hints_differ(&self, scope: Option<(u64, &str)>) -> bool {
        match (scope, &self.hints.scope) {
            (None, _) => self.hints.task.is_some(),
            (Some((view, agent)), known) => {
                known.as_ref().is_none_or(|(v, a)| *v != view || a != agent)
            }
        }
    }

    fn next_hint(&mut self, cx: &mut Context<'_, Self>) {
        let hints = &mut self.hints;
        hints.leaving = hints.lines.get(hints.at).map(|line| line.clone().into());
        hints.at = (hints.at + 1) % hints.lines.len().max(1);
        hints.changed = Some(Instant::now());
        cx.notify();
    }

    /// The box was touched: back to the first line, without motion.
    pub(crate) fn settle_hint(&mut self, cx: &mut Context<'_, Self>) {
        let mut notify = self.link_pill.dismiss_tip();
        if self.hints.task.take().is_some() {
            let scope = self.hints.scope.take();
            self.hints = HintCycle {
                scope,
                ..HintCycle::default()
            };
            notify = true;
        }
        if notify {
            cx.notify();
        }
    }

    /// Dismisses any floating Open pill/tooltip and settles the hint cycle on editor pointer press.
    pub(crate) fn settle_on_press(&mut self, cx: &mut Context<'_, Self>) {
        if self.link_pill.dismiss_shown() {
            cx.notify();
        }
        self.settle_hint(cx);
    }

    /// The hint an empty box shows now.
    pub fn hint_text(&self) -> SharedString {
        self.hint().text
    }

    pub(crate) fn hint(&self) -> Hint {
        let hints = &self.hints;
        // A prompt suggestion or another field's own hint wins.
        let first = hints.lines.first().map(String::as_str);
        let line = hints
            .lines
            .get(hints.at)
            .filter(|_| first == Some(self.placeholder.as_ref()));
        match line {
            Some(line) => Hint {
                text: line.clone().into(),
                leaving: hints.leaving.clone().unwrap_or_default(),
                changed: hints.changed,
                tone: HintTone::Composer,
            },
            None => Hint {
                text: self.placeholder.clone(),
                tone: hints.tone,
                ..Hint::default()
            },
        }
    }
}

/// How far the change is at `elapsed` for something that starts at `delay` and takes `length`.
fn progress(elapsed: f32, delay: u32, length: u32) -> f32 {
    let t = ((elapsed - delay as f32) / length as f32).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn entrance(word: usize) -> u32 {
    let word = u32::try_from(word).unwrap_or(0);
    ms::PORTAL_MOTION_PLACEHOLDER_DELAY + word * ms::PORTAL_MOTION_PLACEHOLDER_STAGGER
}

pub(crate) fn paint(
    hint: &Hint,
    bounds: Bounds<Pixels>,
    prompt_suggestion: bool,
    layout: &TextLayout,
    run: TextRun,
    window: &mut Window,
    cx: &mut App,
) {
    let elapsed = hint.changed.map(|at| at.elapsed().as_secs_f32() * 1000.0);
    paint_at(
        (hint, elapsed),
        bounds,
        prompt_suggestion,
        layout,
        run,
        (window, cx),
    );
}

fn paint_at(
    (hint, elapsed): (&Hint, Option<f32>),
    bounds: Bounds<Pixels>,
    prompt_suggestion: bool,
    layout: &TextLayout,
    run: TextRun,
    (window, cx): (&mut Window, &mut App),
) {
    let last = hint.text.split(' ').count().saturating_sub(1);
    let end = entrance(last) + ms::PORTAL_MOTION_PLACEHOLDER_IN;
    let Some(elapsed) = elapsed.filter(|elapsed| *elapsed < end as f32) else {
        let text = &hint.text;
        placeholder_ellipsis::paint_placeholder(
            text,
            bounds,
            prompt_suggestion,
            layout,
            run,
            window,
            cx,
        );
        return;
    };
    window.request_animation_frame();
    let metrics = caret_font_metrics(layout, window);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let mut draw = |text: String, x: Pixels, rise: f32, alpha: f32| {
            let mut run = run.clone();
            run.color.a *= alpha;
            let line = shape_single(text, layout.font_size, &run, window);
            // Compute the baseline shift at the resting row top so `rise` stays smooth and lands
            // on the exact settled placeholder and typed-text pixel at `rise == 0.0`.
            let dy = text_baseline_shift_for_metrics(
                bounds.origin.y,
                layout.line_height,
                line.ascent,
                line.descent,
                metrics,
                window.scale_factor(),
            );
            let at = point(bounds.origin.x + x, bounds.origin.y + dy + px(rise));
            // A line that cannot be painted is only a hint missing for a frame.
            let _ = line.paint(at, layout.line_height, TextAlign::Left, None, window, cx);
            line.width()
        };
        let left = progress(elapsed, 0, ms::PORTAL_MOTION_PLACEHOLDER_EXIT);
        if left < 1.0 && !hint.leaving.is_empty() {
            draw(
                hint.leaving.to_string(),
                px(0.0),
                -RISE_PX * left,
                1.0 - left,
            );
        }
        let mut x = px(0.0);
        for (at, word) in hint.text.split_inclusive(' ').enumerate() {
            let shown = progress(elapsed, entrance(at), ms::PORTAL_MOTION_PLACEHOLDER_IN);
            x += draw(word.to_owned(), x, RISE_PX * (1.0 - shown), shown);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_label_hint_matches_sidebar_label_token() {
        let hint = Hint {
            tone: HintTone::SidebarLabel,
            ..Hint::default()
        };
        for theme in [Theme::dark(), Theme::light()] {
            assert_eq!(hint.ink(&theme), theme.sidebar_label());
            assert_ne!(hint.ink(&theme), theme.composer_prompt_ink());
        }
    }

    #[test]
    fn words_rise_one_after_the_other() {
        assert_eq!(progress(259.0, entrance(0), 300), 0.0);
        assert!(progress(400.0, entrance(0), 300) > progress(400.0, entrance(1), 300));
        assert_eq!(progress(700.0, entrance(2), 300), 1.0);
    }

    struct ScaleGuard(f32);

    impl ScaleGuard {
        fn set(next: f32) -> Self {
            let prev = wings_ui::scale::interface_scale();
            wings_ui::scale::set_interface_scale(next);
            Self(prev)
        }
    }

    impl Drop for ScaleGuard {
        fn drop(&mut self) {
            wings_ui::scale::set_interface_scale(self.0);
        }
    }

    #[gpui::test]
    fn settled_ellipsized_and_animating_placeholders_match_typed_baseline(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::{
            AppContext, IntoElement, ParentElement, Render, Styled, Underline, UnderlineStyle,
            VisualTestContext, canvas, div, size,
        };

        use crate::caret_blink::{caret_font_metrics, line_baseline_shift};
        use crate::input_element::{ShapeOptions, TextLayout};

        #[derive(Clone, Copy)]
        enum Mode {
            Typed,
            UnshiftedTyped,
            PlaceholderWide,
            PlaceholderNarrow,
            HintSettled,
            HintAnimating(f32),
        }

        struct Host {
            mode: Rc<RefCell<Mode>>,
            fs: Rc<RefCell<f32>>,
            lh: Rc<RefCell<f32>>,
            top: Rc<RefCell<f32>>,
        }

        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let mode = *self.mode.borrow();
                let fs = *self.fs.borrow();
                let lh = *self.lh.borrow();
                let top = *self.top.borrow();
                div().size_full().child(
                    canvas(
                        |_, _, _| {},
                        move |_, (), window, cx| {
                            let theme = Theme::dark();
                            let font = window.text_style().font();
                            let opts = ShapeOptions {
                                single_line: false,
                                masked: false,
                                wrap_width: Some(px(300.0)),
                                font_size: px(fs),
                                line_height: px(lh),
                                font: font.clone(),
                                theme,
                                selected_ink: None,
                            };
                            let text: SharedString = "Ask lldd".into();
                            let layout =
                                TextLayout::shape(text.clone(), None, opts, window, &theme);
                            let run = TextRun {
                                len: 0,
                                font,
                                color: gpui::white(),
                                background_color: None,
                                underline: Some(UnderlineStyle {
                                    color: None,
                                    thickness: px(1.0),
                                    wavy: false,
                                }),
                                strikethrough: None,
                            };
                            let wide =
                                Bounds::new(point(px(14.0), px(top)), size(px(300.0), px(lh)));
                            let narrow =
                                Bounds::new(point(px(14.0), px(top)), size(px(56.0), px(lh)));
                            let hint = Hint {
                                text: "Ask lldd".into(),
                                leaving: "Old".into(),
                                changed: None,
                                tone: HintTone::Composer,
                            };
                            match mode {
                                Mode::Typed => {
                                    let metrics = caret_font_metrics(&layout, window);
                                    let shaped =
                                        shape_single(text.to_string(), px(fs), &run, window);
                                    let line = &layout.lines[0];
                                    let dy = line_baseline_shift(
                                        wide.origin.y,
                                        &layout,
                                        line,
                                        metrics,
                                        window,
                                    );
                                    let _ = shaped.paint(
                                        point(wide.origin.x, wide.origin.y + dy),
                                        px(lh),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                                Mode::UnshiftedTyped => {
                                    let shaped =
                                        shape_single(text.to_string(), px(fs), &run, window);
                                    let _ = shaped.paint(
                                        wide.origin,
                                        px(lh),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                                Mode::PlaceholderWide => {
                                    placeholder_ellipsis::paint_placeholder(
                                        &text, wide, false, &layout, run, window, cx,
                                    );
                                }
                                Mode::PlaceholderNarrow => {
                                    let long: SharedString = "Ask lldd anything right now".into();
                                    placeholder_ellipsis::paint_placeholder(
                                        &long, narrow, false, &layout, run, window, cx,
                                    );
                                }
                                Mode::HintSettled => {
                                    paint_at(
                                        (&hint, None),
                                        wide,
                                        false,
                                        &layout,
                                        run,
                                        (window, cx),
                                    );
                                }
                                Mode::HintAnimating(elapsed) => {
                                    paint_at(
                                        (&hint, Some(elapsed)),
                                        wide,
                                        false,
                                        &layout,
                                        run,
                                        (window, cx),
                                    );
                                }
                            }
                        },
                    )
                    .size_full(),
                )
            }
        }

        let _g = ScaleGuard::set(1.0);
        let mode = Rc::new(RefCell::new(Mode::Typed));
        let fs = Rc::new(RefCell::new(15.0));
        let lh = Rc::new(RefCell::new(22.0));
        let top = Rc::new(RefCell::new(18.0));
        let (mc, fc, lc, tc) = (
            Rc::clone(&mode),
            Rc::clone(&fs),
            Rc::clone(&lh),
            Rc::clone(&top),
        );
        let win = cx.add_window(|_, _| Host {
            mode: mc,
            fs: fc,
            lh: lc,
            top: tc,
        });
        let any = win.into();
        let mut vcx = VisualTestContext::from_window(any, cx);
        let paint_and_read = |vcx: &mut VisualTestContext, m: Mode| -> Vec<Underline> {
            *mode.borrow_mut() = m;
            let mut out = Vec::new();
            vcx.update_window(any, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                out = window.painted_underlines();
            })
            .unwrap();
            out
        };

        // Check composer (15/22), model/sidebar search (14/20), and command palette (12/16).
        for (f, l, t) in [(15.0, 22.0, 18.0), (14.0, 20.0, 19.0), (12.0, 16.0, 25.0)] {
            *fs.borrow_mut() = f;
            *lh.borrow_mut() = l;
            *top.borrow_mut() = t;
            let typed = paint_and_read(&mut vcx, Mode::Typed);
            let unshifted = paint_and_read(&mut vcx, Mode::UnshiftedTyped);
            let ph_wide = paint_and_read(&mut vcx, Mode::PlaceholderWide);
            let ph_narrow = paint_and_read(&mut vcx, Mode::PlaceholderNarrow);
            let settled = paint_and_read(&mut vcx, Mode::HintSettled);
            assert_eq!(typed.len(), 1);
            assert_eq!(ph_wide.len(), 1);
            assert_eq!(ph_narrow.len(), 1);
            assert_eq!(settled.len(), 1);
            assert_ne!(
                typed[0].bounds.origin.y, unshifted[0].bounds.origin.y,
                "fixture {f}/{l} must have a non-zero baseline shift"
            );
            assert_eq!(
                ph_wide[0].bounds.origin.y, typed[0].bounds.origin.y,
                "wide placeholder must match typed baseline at {f}/{l}"
            );
            assert_eq!(
                ph_narrow[0].bounds.origin.y, typed[0].bounds.origin.y,
                "ellipsized placeholder must match typed baseline at {f}/{l}"
            );
            assert!(
                ph_narrow[0].bounds.size.width.0 <= 56.0 * 2.0 + 1.0,
                "narrow placeholder must still truncate at {f}/{l}"
            );
            assert_eq!(
                settled[0].bounds.origin.y, typed[0].bounds.origin.y,
                "settled hint_cycle must match typed baseline at {f}/{l}"
            );

            // Animating at elapsed = 0: leaving phrase starts at rise = 0 with full alpha on the
            // exact typed baseline (no pop when the exit animation starts).
            let anim_start = paint_and_read(&mut vcx, Mode::HintAnimating(0.0));
            assert!(!anim_start.is_empty());
            assert_eq!(
                anim_start[0].bounds.origin.y, typed[0].bounds.origin.y,
                "leaving phrase must start on typed baseline at {f}/{l}"
            );
            assert!((anim_start[0].color.a - 1.0).abs() < 1e-3);

            // Animating once word 0 has settled (rise == 0, alpha == 1): word 0 lands on the exact
            // typed baseline with full alpha while word 1 is still behind its end time.
            let settled_w0 = (entrance(0) + ms::PORTAL_MOTION_PLACEHOLDER_IN) as f32;
            let anim_w0 = paint_and_read(&mut vcx, Mode::HintAnimating(settled_w0));
            assert_eq!(
                anim_w0.len(),
                2,
                "expected 2 entering words at {settled_w0}"
            );
            assert_eq!(
                anim_w0[0].bounds.origin.y, typed[0].bounds.origin.y,
                "settled entering word 0 must land on typed baseline at {f}/{l}"
            );
            assert!((anim_w0[0].color.a - 1.0).abs() < 1e-3);

            // Animating early in word 1's entrance: word 1 sits strictly below the settled baseline
            // and retains partial fade alpha (confirming animation and fade still run).
            let rising_t = entrance(1) as f32 + ms::PORTAL_MOTION_PLACEHOLDER_IN as f32 * 0.2;
            let anim_rise = paint_and_read(&mut vcx, Mode::HintAnimating(rising_t));
            let word1 = anim_rise.last().expect("word 1 painted");
            assert!(
                word1.bounds.origin.y > typed[0].bounds.origin.y,
                "mid-rise word 1 must sit below settled baseline at {f}/{l}"
            );
            assert!(
                word1.color.a < 0.95 && word1.color.a > 0.0,
                "mid-rise word 1 must keep partial fade alpha at {f}/{l}, got {}",
                word1.color.a
            );
        }
    }
}
