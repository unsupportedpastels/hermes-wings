//! Edge-case fallback tests for stale viewport bounds and unreachable saved anchors.
use super::*;
use wings_shell::model::NavDestination;

#[gpui::test]
fn warm_reopen_falls_back_on_stale_bounds_from_non_native_or_same_frame_chrome(
    cx: &mut TestAppContext,
) {
    let rows = make_rows("survey", TOTAL);
    let needle = "survey result 91:";

    // 1. Window resized while on Settings (transcript unmounted) -> stale bounds -> fallback.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let home_nav = rig
        .w
        .update(&mut rig.v, |ws, _, cx| {
            let prev = ws.shell.active_nav;
            ws.shell.active_nav = NavDestination::Settings;
            cx.notify();
            prev
        })
        .unwrap();
    settle(&mut rig.v);
    rig.v.simulate_resize(size(px(760.0), px(640.0)));
    settle(&mut rig.v);
    let (built, virt, _, _) = rig.reopen_frame1(rows.clone(), false, None, |ws| {
        ws.shell.active_nav = home_nav;
    });
    assert!(
        !virt && built >= TOTAL as u64,
        "resize on Settings must fall back, built={built} virt={virt}"
    );
    reset_scales();

    // 2. Sidebar toggled on the exact same frame as reopen -> stale width -> fallback.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let was_open = rig
        .w
        .read_with(&rig.v, |ws, _| ws.shell.sidebar_open)
        .unwrap();
    let (built, virt, _, _) = rig.reopen_frame1(rows.clone(), false, None, |ws| {
        ws.shell.sidebar_open = !was_open;
    });
    assert!(
        !virt && built >= TOTAL as u64,
        "same-frame sidebar toggle must fall back, built={built} virt={virt}"
    );
    reset_scales();

    // 3. Overview right pane toggled on the exact same frame as reopen -> stale width -> fallback.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let was_ov = rig
        .w
        .read_with(&rig.v, |ws, _| ws.shell.overview_open)
        .unwrap();
    let (built, virt, _, _) = rig.reopen_frame1(rows.clone(), false, None, |ws| {
        ws.shell.overview_open = !was_ov;
    });
    assert!(
        !virt && built >= TOTAL as u64,
        "same-frame overview toggle must fall back, built={built} virt={virt}"
    );
    reset_scales();

    // 4. Interface scale changed on the exact same frame (no peer paint) -> fallback.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    scale::set_interface_scale(1.25);
    let (built, virt, _, _) = rig.reopen_frame1(rows.clone(), false, None, |_| {});
    assert!(
        !virt && built >= TOTAL as u64,
        "same-frame scale change must fall back, built={built} virt={virt}"
    );
    reset_scales();

    // 5. Positive control: sidebar toggled while on peer WITH a paint stays cheap and exact.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    let saved_y = rig.read_top(needle).expect("saved");
    rig.close_to_peer();
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.shell.sidebar_open = !ws.shell.sidebar_open;
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let (built, virt, _, y1) = rig.reopen_frame1(rows, false, Some(needle), |_| {});
    let y1 = y1.expect("sidebar-settled anchor on frame 1");
    assert!(
        virt && built < 40,
        "settled sidebar toggle should stay cheap, built={built} virt={virt}"
    );
    assert!(
        (y1 - saved_y).abs() <= 0.5,
        "settled sidebar toggle: y1={y1} != saved_y={saved_y}"
    );
    reset_scales();
}

#[gpui::test]
fn warm_reopen_falls_back_when_saved_anchor_leaves_viewport(cx: &mut TestAppContext) {
    // 1. Viewport height shrinks so `saved.line_y >= view_h`.
    let mut rows = make_rows("survey", TOTAL);
    // Clamped 4-line user prompt at index 0 pushes reply 1 down to ~150+ design px.
    rows[0].content = "Tall clamped opening user prompt bubble. ".repeat(25);
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(0);
    let (_, saved_y) = rig.saved_anchor();
    assert!(saved_y > 110.0, "expected saved_y > 110, got {saved_y}");
    rig.close_to_peer();
    rig.v.simulate_resize(size(px(1120.0), px(260.0)));
    settle(&mut rig.v);
    let shrunk_h = rig
        .w
        .read_with(&rig.v, |ws, _| {
            design(ws.transcript_scroll.bounds().size.height)
        })
        .unwrap();
    assert!(
        saved_y >= shrunk_h && shrunk_h > 0.0,
        "expected 0 < shrunk_h <= saved_y, got shrunk_h={shrunk_h} saved_y={saved_y}"
    );
    let (built, virt, _, _) = rig.reopen_frame1(rows, false, None, |_| {});
    assert!(
        !virt && built >= TOTAL as u64,
        "anchor below shrunk viewport must fall back, built={built} virt={virt}"
    );
    reset_scales();

    // 2. Tall row scrolled deeply then widened & shrunk so `row_end <= target_top`.
    let mut rows = make_rows("survey", TOTAL);
    let tall_idx = 91;
    rows[tall_idx].content = format!(
        "SHRINK91 {}",
        "A long single-paragraph reply wrapping across many lines in the column. ".repeat(35)
    );
    let mut rig = Rig::new(cx, rows.clone());
    scale::set_chat_text_percent(175);
    rig.v.simulate_resize(size(px(760.0), px(640.0)));
    settle(&mut rig.v);
    rig.jump_to(tall_idx - 1);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            let cur = ws.transcript_scroll.offset();
            ws.transcript_scroll
                .set_offset(point(cur.x, cur.y - px(900.0)));
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let saved_y = rig.read_top("SHRINK91").expect("tall row visible at 175%");
    assert!(
        saved_y < -600.0,
        "expected deep scroll into tall row, got {saved_y}"
    );
    rig.close_to_peer();
    scale::set_chat_text_percent(90);
    rig.v.simulate_resize(size(px(1400.0), px(640.0)));
    settle(&mut rig.v);
    let (built, virt, _, _) = rig.reopen_frame1(rows, false, None, |_| {});
    assert!(
        !virt && built >= TOTAL as u64,
        "shrunk tall row leaving viewport must fall back, built={built} virt={virt}"
    );
    reset_scales();
}
