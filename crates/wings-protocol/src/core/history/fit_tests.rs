//! Limit changes must neither skip wire rows nor repeat the shrink loop on every page.
use super::older_tests::{Gateway, open, settle};
use super::slow_load_tests::WAIT;
use super::*;
use std::sync::atomic::Ordering;

const GIANT: usize = 1_110_000;

fn limits(gw: &Gateway) -> Vec<usize> {
    gw.asked().into_iter().map(|(n, _)| n).collect()
}

fn ordered(c: &Client, from: usize, end: usize) {
    assert_eq!(c.history.error, None);
    assert_eq!(c.chat.rows.len(), end - from);
    for (n, row) in (from..end).zip(&c.chat.rows) {
        assert_eq!(row.durable, Some(n as u64 + 1));
        assert_eq!(row.text, format!("message {n}"));
        assert_eq!(row.role, if n % 2 == 0 { "user" } else { "assistant" });
    }
}

fn finish(c: &mut Client, total: usize) {
    let view = c.view_id;
    while c.read_older(view) {
        settle(c);
    }
    ordered(c, 0, total);
    assert!(!c.history.has_older());
}

#[test]
fn adjacent_giants_shrink_once_then_restore_ordinary_pages() {
    let gw = Gateway::with_padding(186, |n| if matches!(n, 153 | 154) { GIANT } else { 0 });
    let mut c = open(&gw, 186);
    finish(&mut c, 186);
    // The short row before the pair fits alone. Each giant costs just one rejection
    // at its own cursor; two small successful reads suffice to resume at full width.
    assert_eq!(
        limits(&gw),
        [30, 120, 60, 30, 15, 7, 3, 1, 1, 1, 1, 1, 1, 4, 120, 120]
    );
    assert_eq!(
        &gw.asked()[8..13],
        &[
            (1, Some(155)),
            (1, Some(155)),
            (1, Some(154)),
            (1, Some(154)),
            (1, Some(153))
        ]
    );
}

#[test]
fn a_dense_region_keeps_its_last_good_width_across_an_outlier() {
    let gw = Gateway::with_padding(152, |n| if n == 60 { GIANT } else { 21_000 });
    let mut c = open(&gw, 152);
    finish(&mut c, 152);
    assert_eq!(
        limits(&gw),
        [30, 120, 60, 30, 30, 30, 15, 7, 3, 1, 1, 1, 1, 4, 30, 30]
    );
}

#[test]
fn heavy_rows_after_a_giant_do_not_trigger_wider_probes() {
    let gw = Gateway::with_padding(35, |n| match n {
        4 => GIANT,
        0..4 => 360_000,
        _ => 0,
    });
    let mut c = open(&gw, 35);
    finish(&mut c, 35);
    assert_eq!(limits(&gw), [30, 120, 60, 30, 15, 7, 3, 1, 1, 1, 1, 1, 1]);
}

#[test]
fn ordinary_shrink_recovers_without_an_escalation() {
    // Neither row exceeds the budget on its own.
    let gw = Gateway::with_padding(98, |n| match n {
        66 => 1_010_000,
        67 => 60_000,
        _ => 0,
    });
    let mut c = open(&gw, 98);
    finish(&mut c, 98);
    assert_eq!(
        limits(&gw),
        [
            30, 120, 60, 30, 15, 7, 3, 1, 1, 1, 1, 1, 2, 2, 4, 4, 8, 8, 16, 16, 32
        ]
    );
}

#[test]
fn shrunken_opening_tail_recovers_to_whole_read_width() {
    let gw = Gateway::with_padding(147, |n| if n == 145 { GIANT } else { 0 });
    gw.tags.store(true, Ordering::SeqCst);
    let mut c = open(&gw, 147);
    let view = c.view_id;
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    settle(&mut c);
    assert_eq!(gw.sent.lock().unwrap().last(), Some(&(304, 0)));
    assert!(c.read_whole(view));
    settle(&mut c);
    ordered(&c, 0, 147);
    assert!(!c.history.has_older());
    assert_eq!(limits(&gw), [30, 15, 7, 3, 1, 1, 1, 1, 1, 4, 500]);
}

#[test]
fn tail_revalidation_and_failed_retry_leave_older_probe_in_place() {
    let gw = Gateway::with_padding(83, |n| if n == 52 { GIANT } else { 0 });
    gw.tags.store(true, Ordering::SeqCst);
    let mut c = open(&gw, 83);
    let (view, binding) = (c.view_id, c.binding);
    assert!(c.read_older(view));
    settle(&mut c);
    ordered(&c, 52, 83);
    let before = gw.asked().len();
    let revision = c.chat.timeline_revision;
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    settle(&mut c);
    assert_eq!(gw.asked()[before..], [(30, None)]);
    assert_eq!(gw.sent.lock().unwrap().last(), Some(&(304, 0)));
    assert_eq!(c.chat.timeline_revision, revision);
    // A changed tail grafts onto the same older cursor, not a fresh traversal.
    gw.stored.lock().unwrap().0 = 84;
    c.history.request(Kind::Tail);
    settle(&mut c);
    ordered(&c, 52, 84);
    gw.down.store(true, Ordering::SeqCst);
    assert!(c.read_older(view));
    settle(&mut c);
    assert!(c.history.error.is_some());
    assert!(!c.read_older(view));
    gw.down.store(false, Ordering::SeqCst);
    c.history_click(view, binding);
    settle(&mut c);
    finish(&mut c, 84);
    assert_eq!(limits(&gw)[before..], [30, 30, 1, 1, 4, 120]);
}

#[test]
fn newer_always_keeps_overlap_and_one_new_row_even_after_older_shrinks_to_one() {
    let gw = Gateway::with_padding(49, |n| if matches!(n, 8 | 11) { GIANT } else { 0 });
    let mut c = open(&gw, 49);
    let (view, binding) = (c.view_id, c.binding);
    c.history_around(view, 11);
    settle(&mut c);
    ordered(&c, 10, 11);
    c.history_click(view, binding);
    settle(&mut c);
    ordered(&c, 9, 11);
    let before = gw.asked().len();
    for _ in 0..6 {
        if !c.history.newer_available {
            break;
        }
        let old_end = c.history.window_end_offset;
        c.history_newer_click(view, binding);
        settle(&mut c);
        assert!(c.history.window_end_offset > old_end);
        ordered(&c, 9, c.history.window_end_offset);
    }
    ordered(&c, 9, 49);
    assert!(!c.history.historical);
    assert_eq!(limits(&gw)[before..], [2, 2, 2, 2, 2, 4, 120]);
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(gw.asked().last(), Some(&(1, Some(9))));
    ordered(&c, 8, 49);
}

#[test]
fn forward_shrink_stops_at_the_pair_and_never_advances_on_failure() {
    let gw = Gateway::start(151);
    let mut c = open(&gw, 151);
    let (view, binding) = (c.view_id, c.binding);
    c.history_around(view, 1);
    settle(&mut c);
    ordered(&c, 0, 120);
    gw.oversized.store(true, Ordering::SeqCst);
    c.history_newer_click(view, binding);
    settle(&mut c);
    assert_eq!(c.history.error, Some(http::LARGE));
    assert_eq!(c.history.window_end_offset, 120);
    assert!(c.history.newer_available);
    assert_eq!(limits(&gw)[2..], [120, 60, 30, 15, 7, 3, 2, 2]);
    gw.oversized.store(false, Ordering::SeqCst);
    c.history_click(view, binding);
    settle(&mut c);
    ordered(&c, 0, 151);
    assert_eq!(gw.asked().last(), Some(&(120, None)));
}

#[test]
fn disjoint_refresh_does_not_repeat_a_failed_wider_read() {
    let gw = Gateway::with_padding(59, |n| if n == 60 { GIANT } else { 0 });
    let mut c = open(&gw, 59);
    gw.stored.lock().unwrap().0 = 62;
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    settle(&mut c);
    finish(&mut c, 62);
    assert_eq!(limits(&gw), [30, 30, 15, 7, 3, 1, 1, 1, 1, 4, 120]);
}

#[test]
fn invalidate_retires_completed_shrink_and_clears_learned_width() {
    let gw = Gateway::with_padding(74, |n| if n == 42 { GIANT } else { 0 });
    let mut c = open(&gw, 74);
    let view = c.view_id;
    let (tx, rx) = mpsc::channel();
    assert!(c.read_older(view));
    c.poll_history(move || tx.send(()).unwrap());
    rx.recv_timeout(WAIT).unwrap();
    c.history.invalidate();
    c.poll_history(|| {});
    ordered(&c, 44, 74);
    assert!(c.read_older(view));
    settle(&mut c);
    ordered(&c, 43, 74);
    assert_eq!(limits(&gw)[8], 120);
    c.history.invalidate();
    assert_eq!(c.page_limit(&Kind::Older("c43".into()), 30), 120);
}
