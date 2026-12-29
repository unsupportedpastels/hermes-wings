use std::time::Duration;

use gpui::{Modifiers, TestAppContext, VisualTestContext, point};

use super::*;

#[test]
fn breaks_and_tabs_become_single_spaces() {
    for (raw, shown) in [
        ("Read the notes", "Read the notes"),
        ("two  spaces stay", "two  spaces stay"),
        ("a\nb", "a b"),
        ("a\r\nb\r\n", "a b"),
        ("\n\n \t a \n\n\n b", "a b"),
        ("a\u{2028}b\u{2029}c\u{b}d\u{c}e\u{85}f", "a b c d e f"),
        ("5\u{a0}km\nnorth", "5\u{a0}km north"),
        ("\n\r\n\t", ""),
        ("", ""),
        ("日本\n語", "日本 語"),
    ] {
        assert_eq!(one_line(raw), shown, "{raw:?}");
        assert_eq!(folded(raw), shown, "{raw:?}");
    }
}

#[test]
fn a_huge_text_is_cut_on_a_character_for_the_line_and_kept_whole_for_the_tooltip() {
    let raw = format!("é\n{}", "é".repeat(5_000));
    let line = one_line(raw.clone());
    assert_eq!(line.chars().count(), MAX_CHARS + 1);
    assert!(line.ends_with('…'));
    assert_eq!(folded(raw).chars().count(), 5_002);
    let fits = "x".repeat(MAX_CHARS);
    assert_eq!(one_line(fits.clone()), fits);
}

struct Line {
    text: SharedString,
    width: f32,
}

impl Render for Line {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (line, whole) = (one_line(self.text.clone()), folded(self.text.clone()));
        let line = cut_line("line", line, whole, &Theme::dark());
        div().size_full().child(
            div()
                .w(px(self.width))
                .line_height(px(16.0))
                .debug_selector(|| "row".to_owned())
                .child(line),
        )
    }
}

fn hover(cx: &mut TestAppContext, text: String, width: f32) -> VisualTestContext {
    let text = text.into();
    let window = cx.add_window(|_, _| Line { text, width });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    let row = vcx.debug_bounds("row").expect("row");
    assert_eq!(design(row.size.height), 16.0);
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    vcx.executor().advance_clock(Duration::from_millis(340));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-tooltip").is_none());
    vcx.executor().advance_clock(Duration::from_millis(20));
    vcx.run_until_parked();
    vcx
}

#[gpui::test]
fn only_a_cut_line_shows_its_whole_text(cx: &mut TestAppContext) {
    let mut fits = hover(cx, "Read\nthe notes".into(), 600.0);
    assert!(fits.debug_bounds("portal-tooltip").is_none());
    fits.simulate_mouse_move(point(px(900.0), px(600.0)), None, Modifiers::none());
    fits.executor().advance_clock(Duration::from_secs(1));
    fits.run_until_parked();

    let mut cut = hover(cx, "Read the notes\n".repeat(12), 90.0);
    let tip = cut.debug_bounds("portal-tooltip").expect("whole text");
    assert!(design(tip.size.width) <= TIP_MAX_WIDTH_PX);
    assert!(design(tip.size.height) > 2.0 * TIP_LINE_PX, "wraps");
}

#[gpui::test]
fn a_huge_text_keeps_its_tooltip_inside_the_window(cx: &mut TestAppContext) {
    let mut vcx = hover(cx, "word ".repeat(20_000), 90.0);
    let tip = vcx.debug_bounds("portal-tooltip").expect("whole text");
    let view = vcx.update(|window, _| window.viewport_size());
    assert!(tip.size.height <= view.height && tip.size.width <= view.width);
    assert!(tip.origin.y >= px(0.0));
}
