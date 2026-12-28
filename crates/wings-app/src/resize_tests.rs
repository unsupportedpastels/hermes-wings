//! A horizontal resize must not remeasure the history if only the margins changed.

use super::*;
use wings_ui::work::so_far;

#[gpui::test]
fn capped_resize_keeps_the_window_for_reader_and_tail(cx: &mut TestAppContext) {
    install_test_guards();
    let count = 97;
    let (w, mut v) = open_ws(
        long_transcript_workspace("resize", count),
        ConnectionMode::Connected,
        (1800.0, 640.0),
        cx,
    );
    edit(&w, &mut v, |ws| {
        ws.shell.overview_open = false;
        ws.shell.sidebar_open = false;
    });
    let metrics = w
        .read_with(&v, |ws, _| {
            ws.transcript_follow.window_metrics.active().unwrap()
        })
        .unwrap();
    let resize = |v: &mut VisualTestContext, width| {
        let before = so_far();
        v.simulate_resize(size(px(width), px(640.0)));
        v.run_until_parked();
        let after = so_far();
        let built = after.rows_built - before.rows_built;
        let planned = after.rows_planned - before.rows_planned;
        assert!(built > 0, "no automatic chat redraw at {width}");
        assert_eq!(metrics.measured_len(), count);
        assert_eq!(
            metrics.measured_width(),
            w.read_with(v, |ws, _| ws.transcript_scroll.bounds().size.width)
                .unwrap()
        );
        assert!(!metrics.take_needs_remeasure());
        v.run_until_parked();
        assert_eq!(so_far().chat_builds, after.chat_builds);
        (built, planned)
    };
    // Prime the wide layout after the sidebar closes.
    resize(&mut v, 1720.0);
    for (reader, width) in [(false, 1600.0), (true, 1680.0)] {
        if reader {
            edit(&w, &mut v, |ws| {
                let scroll = &ws.transcript_scroll;
                scroll.set_offset(point(px(0.0), -scroll.max_offset().y * 0.4));
                ws.set_reader_hold(true);
            });
        }
        let pos = scroll_pos(&w, &v);
        assert!(pos.0 > px(0.0));
        assert_eq!(pos.1 == -pos.0, !reader);
        let (built, planned) = resize(&mut v, width);
        assert_eq!(scroll_pos(&w, &v), pos);
        assert!(
            built < count as u64,
            "reader={reader}: built {built}, planned {planned}"
        );
        assert_eq!(planned, 0);
        assert!(metrics.last_slice().unwrap().is_virtualized());
    }
    let (built, _planned) = resize(&mut v, 850.0);
    assert!(
        built < count as u64,
        "below-cap resize rebuilt {built}/{count} rows"
    );
    assert!(metrics.last_slice().unwrap().is_virtualized());
    assert!(
        metrics.proven_len() < count,
        "old-width heights leaked as proven at 850px"
    );
}
