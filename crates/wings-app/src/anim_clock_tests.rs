//! Redraw- and timer-counting tests for the shared animation clock and visibility/clip pausing.

use std::time::Duration;

use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, size,
};
use wings_ui::scale::px;
use wings_ui::{anim, icon};

struct SpinnerHost {
    count: usize,
    paused: bool,
    clipped: bool,
    renders: usize,
}

impl Render for SpinnerHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        anim::with_paused(self.paused, || {
            let mut list = div().flex().flex_col();
            for i in 0..self.count {
                let period = Duration::from_millis(800);
                let step = Duration::from_millis(if i % 2 == 0 { 80 } else { 100 });
                list = list.child(anim::stepped(period, step, Some(10), move |_| {
                    div().size(px(12.0)).into_any_element()
                }));
            }
            if self.clipped {
                div()
                    .w(px(100.0))
                    .h(px(20.0))
                    .overflow_hidden()
                    .child(div().h(px(400.0)))
                    .child(list)
            } else {
                div().w(px(200.0)).h(px(400.0)).child(list)
            }
        })
    }
}

fn draw_frame(vcx: &mut VisualTestContext) {
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn twenty_spinners_share_one_timer_and_stop_when_paused_or_clipped(cx: &mut TestAppContext) {
    let win = cx.open_window(size(px(400.0), px(400.0)), |_, _| SpinnerHost {
        count: 20,
        paused: false,
        clipped: false,
        renders: 0,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    draw_frame(&mut vcx);

    let win_id = win.window_id();
    assert_eq!(vcx.update(|_, cx| anim::active_timer_count(cx)), 1);
    assert_eq!(vcx.update(|_, cx| anim::pending_view_count(win_id, cx)), 1);

    // Advance one full second: on a headless window (no display refresh, 41.67 ms slot),
    // 80 ms steps align to 83.33 ms (12 Hz, ~12-13 ticks with 2 ms wake lead), shared by all 20.
    let before = win.read_with(&vcx, |h, _| h.renders).unwrap();
    for _ in 0..10 {
        vcx.executor().advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
    }
    let after = win.read_with(&vcx, |h, _| h.renders).unwrap();
    let ticks = after - before;
    assert!(
        (8..=14).contains(&ticks),
        "expected ~12 shared ticks in 1 s, got {ticks}"
    );

    // Covered/paused stops timers immediately and renders zero further ticks.
    win.update(&mut vcx, |h, _, cx| {
        h.paused = true;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(500));
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| anim::active_timer_count(cx)), 0);
    let paused_before = win.read_with(&vcx, |h, _| h.renders).unwrap();
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |h, _| h.renders).unwrap(),
        paused_before
    );

    // Unpaused but scrolled/clipped outside the content mask also schedules zero timers.
    win.update(&mut vcx, |h, _, cx| {
        h.paused = false;
        h.clipped = true;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| anim::active_timer_count(cx)), 0);

    // Pause scope propagates cleanly and restores on exit; SVG spinners build in both modes.
    let theme = wings_ui::Theme::dark();
    assert!(!anim::is_paused());
    let paused_inside = anim::with_paused(true, || {
        let _ = icon::spinner(12.0, theme.text_primary()).into_any_element();
        let _ = icon::orbit_spinner(12.0, theme.text_primary()).into_any_element();
        anim::is_paused()
    });
    assert!(paused_inside);
    assert!(!anim::is_paused());
    let _ = icon::spinner(12.0, theme.text_primary()).into_any_element();
}
