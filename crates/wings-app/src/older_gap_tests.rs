//! Regression tests for single-frame blank gaps during fast scrolls into guessed older pages
//! and post-layout shift accounting when `ScrollHold` offsets match a wheel step.
use super::*;
use gpui::{TestAppContext, VisualTestContext, point};
use serde_json::{Value, json};
use wings_ui::scale::px;

fn plain_row(id: usize, paras: usize) -> Value {
    json!({
        "id": id,
        "role": if id % 2 == 1 { "user" } else { "assistant" },
        "content": (0..paras)
            .map(|p| format!("G{id:04}-P{p} alpha beta gamma delta.\n\n"))
            .collect::<String>(),
        "timestamp": 1700000000.0 + id as f64,
    })
}

fn spacer_gaps_of(r: &WingsWorkspace) -> (f32, f32) {
    let off = design(r.transcript_scroll.offset().y);
    let view = r.transcript_scroll.bounds();
    let vp_h = design(view.size.height);
    let Some(met) = r.transcript_follow.window_metrics.active() else {
        return (0.0, 0.0);
    };
    let Some(sl) = met.last_slice() else {
        return (0.0, 0.0);
    };
    let top_gap = if sl.leading > 0.5 {
        (off + sl.leading).clamp(0.0, vp_h)
    } else {
        0.0
    };
    let bot_gap = if sl.trailing > 0.5 && sl.visible_end > sl.visible_start {
        (vp_h - (met.row_top_offset(sl.visible_end) + off)).clamp(0.0, vp_h)
    } else {
        0.0
    };
    (top_gap, bot_gap)
}

fn step_and_gaps(v: &mut VisualTestContext, dy: f32) -> (f32, f32) {
    let gaps = v.update(|win, app| {
        let ws = win.root::<WingsWorkspace>().flatten().unwrap();
        let ev = ScrollEvent {
            position: ws.read(app).transcript_scroll.bounds().center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Started,
            source: ScrollSource::Pointer,
        };
        win.dispatch_event(ev.to_platform_input(), app);
        win.draw(app).clear(app);
        spacer_gaps_of(ws.read(app))
    });
    v.run_until_parked();
    gaps
}

fn load_second_page(v: &mut VisualTestContext, srv: &mut PagingServer) {
    v.update(|win, app| {
        let ws = win.root::<WingsWorkspace>().flatten().unwrap();
        let max_y = design(ws.read(app).transcript_scroll.max_offset().y);
        ws.update(app, |ws, cx| {
            ws.transcript_scroll.set_offset(point(px(0.0), px(-300.0)));
            ws.transcript_follow.unpin_for_page_up(-300.0, max_y, false);
            cx.notify();
        });
    });
    for f in 0..20 {
        v.update(|win, app| win.draw(app).clear(app));
        v.run_until_parked();
        let req = v.update(|_, app| {
            srv.poll(&mut app.global_mut::<Pcg>().0);
            srv.accept(f)
        });
        if let Some(req) = req
            && deliver(v, srv, req)
        {
            break;
        }
    }
    assert!(srv.delivered >= 2, "expected older page to land");
    for _ in 0..2 {
        v.update(|win, app| win.draw(app).clear(app));
        v.run_until_parked();
    }
}

#[gpui::test]
fn fast_scroll_into_overestimated_guess_page_leaves_no_blank_gap(cx: &mut TestAppContext) {
    // (a) Single giant outlier in page 1 inflating the mean above short 1-line older rows.
    let mut outlier: Vec<Value> = (1..=240).map(|id| plain_row(id, 1)).collect();
    let giant: String = (0..600)
        .map(|p| format!("O-P{p} alpha beta gamma delta epsilon.\n\n"))
        .collect();
    outlier[237]["content"] = Value::String(giant.clone());
    outlier[239]["content"] = Value::String(giant);

    // (b) All 120 initial-page rows tall so even the median over-estimates the 1-line older rows.
    let mut tall_median: Vec<Value> = (1..=120).map(|id| plain_row(id, 1)).collect();
    tall_median.extend((121..=240).map(|id| plain_row(id, 18)));

    for (label, rows) in [("outlier", outlier), ("tall-median", tall_median)] {
        for &dy in &[420.0f32, 800.0, 1500.0] {
            let (mut v, mut srv) = mount(cx, rows.clone());
            load_second_page(&mut v, &mut srv);
            let (tg, bg) = step_and_gaps(&mut v, dy);
            assert!(
                tg <= 1.0 && bg <= 1.0,
                "{label} up dy={dy}: blank gap top={tg:.1} bot={bg:.1}"
            );

            let (mut v_dn, mut srv_dn) = mount(cx, rows.clone());
            load_second_page(&mut v_dn, &mut srv_dn);
            v_dn.update(|win, app| {
                let ws = win.root::<WingsWorkspace>().flatten().unwrap();
                ws.update(app, |ws, cx| {
                    ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                });
            });
            for _ in 0..2 {
                v_dn.update(|win, app| win.draw(app).clear(app));
                v_dn.run_until_parked();
            }
            let (tg_dn, bg_dn) = step_and_gaps(&mut v_dn, -dy);
            assert!(
                tg_dn <= 1.0 && bg_dn <= 1.0,
                "{label} down dy=-{dy}: blank gap top={tg_dn:.1} bot={bg_dn:.1}"
            );
        }
    }
}

#[gpui::test]
fn hold_delta_matching_scroll_delta_does_not_undo_fling(cx: &mut TestAppContext) {
    // Initial page has uniform 1-line rows (low median); older page has taller 6-para rows so
    // entering each guessed row yields a positive ScrollHold delta.
    let mut rows: Vec<Value> = (1..=120).map(|id| plain_row(id, 6)).collect();
    rows.extend((121..=240).map(|id| plain_row(id, 1)));
    let (mut v, mut srv) = mount(cx, rows);
    load_second_page(&mut v, &mut srv);
    // Walk up slowly until row 118 is measured, compute exact `delta = real_h - est`, then send
    // `dy = delta` right as row 117 enters overscan so `off_after_hold ≈ off_before_scroll`.
    let est = v.update(|win, app| {
        win.root::<WingsWorkspace>()
            .flatten()
            .unwrap()
            .read(app)
            .transcript_follow
            .window_metrics
            .active()
            .unwrap()
            .estimated_row_height()
    });
    let mut prev = step(&mut v, 0.0, None);
    let mut frame = 1usize;
    let mut delta = 0.0f32;
    for _ in 0..30 {
        let cur = step(&mut v, 40.0, Some(TouchPhase::Moved));
        assert_follows("grow-probe", frame, 40.0, &prev, &cur);
        prev = cur;
        frame += 1;
        let (vs, h118) = v.update(|win, app| {
            let met = win
                .root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .read(app)
                .transcript_follow
                .window_metrics
                .active()
                .unwrap();
            (
                met.last_slice().unwrap().visible_start,
                met.row_top_offset(119) - met.row_top_offset(118),
            )
        });
        if vs <= 118 && h118 > est + 20.0 {
            delta = h118 - est;
            break;
        }
    }
    assert!(
        delta > 20.0,
        "expected growing guessed row delta, got {delta}"
    );
    // Step up repeatedly by the exact growth delta so at least one frame lands
    // `|dy - hold_delta| <= 0.5`; `hold_visible_reply` must never undo the scroll.
    for _ in 0..12 {
        v.update(|win, app| {
            win.root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .update(app, |_, cx| cx.notify());
        });
        prev = step(&mut v, 0.0, None);
        let cur = step(&mut v, delta, Some(TouchPhase::Moved));
        assert_follows("grow-cancel", frame, delta, &prev, &cur);
        // Also ensure `run_until_parked()` did not arm a deferred restore undoing the scroll.
        let after = step(&mut v, 0.0, None);
        assert_follows("grow-cancel-settle", frame, 0.0, &cur, &after);
        let (tg, bg) = v.update(|win, app| {
            spacer_gaps_of(win.root::<WingsWorkspace>().flatten().unwrap().read(app))
        });
        assert!(
            tg <= 1.0 && bg <= 1.0,
            "grow-cancel f={frame}: gap {tg:.1}/{bg:.1}"
        );
        frame += 1;
    }
}
