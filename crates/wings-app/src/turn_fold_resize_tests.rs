//! Resize, short-vs-virtualized controls, intentional-owner preservation,
//! peer-window isolation, and idle/work bounds for scroll focus retirement.

use gpui::{Focusable, ScrollDelta, point, px, size};
use wings_shell::model::NavDestination;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::windowing::BLOCK_THRESHOLD;
use wings_ui::work;

use super::scroll_tests::{
    DRAFT, Target, WORK_ID_MID, WORK_ID_TOP, assert_idle_quiet, assert_next_find_works, draw,
    focus_target, long_messages, msg, open_sized, seed_draft_and_top, send, tab_to_work,
    wheel_step, work_note,
};

fn tall_short_messages() -> Vec<TranscriptMessage> {
    let mut out = vec![
        msg("u0", MessageRole::User, "Short top question"),
        work_note("note0", "Short interim note"),
        msg("ans0", MessageRole::Assistant, "Short top answer"),
    ];
    let body = "Tall paragraph line alpha beta gamma delta\n".repeat(16);
    for i in 1..=4 {
        out.push(msg(&format!("su{i}"), MessageRole::User, &body));
        out.push(msg(&format!("sa{i}"), MessageRole::Assistant, &body));
    }
    out.push(msg(
        "su_end",
        MessageRole::User,
        "Bottom unique-needle café prompt",
    ));
    assert!(out.len() < BLOCK_THRESHOLD);
    out
}

fn wrappable_messages() -> Vec<TranscriptMessage> {
    let wide_line = "WrapWord ".repeat(24);
    let mut out = vec![msg("u0", MessageRole::User, "Top question")];
    for i in 1..=4 {
        out.push(msg(&format!("wu{i}"), MessageRole::User, &wide_line));
        out.push(msg(&format!("wa{i}"), MessageRole::Assistant, &wide_line));
    }
    out.push(msg("umid", MessageRole::User, "Mid question"));
    out.push(work_note("notemid", "Mid interim note"));
    out.push(msg("amid", MessageRole::Assistant, "Mid answer"));
    for i in 5..=26 {
        out.push(msg(
            &format!("wu{i}"),
            MessageRole::User,
            &format!("Filler prompt {i}\nline2\nline3"),
        ));
        out.push(msg(
            &format!("wa{i}"),
            MessageRole::Assistant,
            &format!("Filler reply {i}\nline2\nline3"),
        ));
    }
    out.push(msg(
        "u_end",
        MessageRole::User,
        "Bottom unique-needle café prompt",
    ));
    assert!(out.len() >= BLOCK_THRESHOLD);
    out
}

#[gpui::test]
fn resize_height_retires_worked_and_copy(cx: &mut gpui::TestAppContext) {
    for target in [Target::Worked, Target::Copy] {
        for (after_find, keep_strong) in [(false, false), (true, false), (true, true)] {
            let (win, mut v, _) = open_sized(
                cx,
                long_messages(25, true),
                false,
                false,
                size(px(1200.0), px(1500.0)),
            );
            seed_draft_and_top(win, &mut v);
            let rev_before = win
                .read_with(&v, |ws, _| ws.workspace.transcript.messages.revision())
                .unwrap();
            let strong = focus_target(&mut v, target, WORK_ID_MID, "a4");
            let weak = strong.downgrade();
            let _keep = keep_strong.then_some(strong);
            if after_find {
                send(win, &mut v, "secondary-f");
                v.simulate_input("Top answer");
                draw(&mut v);
                send(win, &mut v, "escape");
                draw(&mut v);
                assert!(v.update(|w, _| {
                    weak.upgrade()
                        .is_some_and(|h| h.is_focused(w) && h.is_rendered(w))
                }));
            }
            let off_before = win
                .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
                .unwrap();
            v.simulate_resize(size(px(1200.0), px(280.0)));
            for _ in 0..4 {
                draw(&mut v);
                if v.update(|w, _| weak.upgrade().is_none_or(|h| !h.is_rendered(w))) {
                    break;
                }
            }
            v.run_until_parked();
            let label = format!("height/{target:?}/find={after_find}/strong={keep_strong}");
            win.update(&mut v, |ws, w, _| {
                assert_eq!(ws.workspace.transcript.messages.revision(), rev_before);
                assert_eq!(ws.transcript_scroll.offset().y, off_before, "{label}");
                assert!(
                    weak.upgrade().is_none_or(|h| !h.is_rendered(w)),
                    "{label}: still rendered"
                );
                assert!(
                    weak.upgrade().is_none_or(|h| !h.is_focused(w)),
                    "{label}: stale focus"
                );
                assert!(ws.focus.is_focused(w), "{label}: root not focused");
            })
            .unwrap();
            assert_idle_quiet(&mut v, &label);
            assert_next_find_works(win, &mut v, "unique-needle", &label);
        }
    }
}

#[gpui::test]
fn resize_width_and_inactive_window_retire_work(cx: &mut gpui::TestAppContext) {
    // Width shrink triggers text reflow and multi-frame remeasure, pushing the
    // focused disclosure past the window slice on the re-windowed pass.
    let (win, mut v, _) = open_sized(
        cx,
        wrappable_messages(),
        false,
        false,
        size(px(1600.0), px(1200.0)),
    );
    win.update(&mut v, |ws, _, cx| {
        ws.workspace.transcript.reading_width = wings_transcript::model::ReadingWidth::Full;
        ws.shell.sidebar_open = false;
        cx.notify();
    })
    .unwrap();
    seed_draft_and_top(win, &mut v);
    let owner = tab_to_work(&mut v, WORK_ID_MID, false);
    let (rev_before, off_before) = win
        .read_with(&v, |ws, _| {
            (
                ws.workspace.transcript.messages.revision(),
                ws.transcript_scroll.offset().y,
            )
        })
        .unwrap();
    v.simulate_resize(size(px(660.0), px(1200.0)));
    for _ in 0..6 {
        draw(&mut v);
        if !v.update(|w, _| owner.is_rendered(w)) {
            break;
        }
    }
    v.run_until_parked();
    win.update(&mut v, |ws, w, _| {
        assert_eq!(ws.workspace.transcript.messages.revision(), rev_before);
        assert_eq!(ws.transcript_scroll.offset().y, off_before, "width offset");
        assert!(
            !owner.is_rendered(w),
            "width shrink did not unmount mid work"
        );
        assert!(!owner.is_focused(w), "width shrink kept stale focus");
        assert!(ws.focus.is_focused(w), "width shrink missed root focus");
    })
    .unwrap();
    assert_idle_quiet(&mut v, "width");
    assert_next_find_works(win, &mut v, "unique-needle", "width");

    // Inactive-window resize retires window A without disturbing active window B.
    let (win_a, mut va, _) = open_sized(
        cx,
        long_messages(25, true),
        false,
        false,
        size(px(1200.0), px(1500.0)),
    );
    seed_draft_and_top(win_a, &mut va);
    let owner_a = tab_to_work(&mut va, WORK_ID_MID, false);
    let (win_b, mut vb, _) = open_sized(
        cx,
        long_messages(25, true),
        false,
        false,
        size(px(1200.0), px(1500.0)),
    );
    seed_draft_and_top(win_b, &mut vb);
    let owner_b = tab_to_work(&mut vb, WORK_ID_MID, false);
    va.simulate_resize(size(px(1200.0), px(280.0)));
    for _ in 0..4 {
        draw(&mut va);
    }
    win_a
        .update(&mut va, |ws, w, _| {
            assert!(!owner_a.is_rendered(w) && !owner_a.is_focused(w));
            assert!(ws.focus.is_focused(w));
        })
        .unwrap();
    assert!(vb.update(|w, _| owner_b.is_rendered(w) && owner_b.is_focused(w)));
    va.update(|w, _| w.activate_window());
    assert_next_find_works(win_a, &mut va, "unique-needle", "inactive-resize");
    assert!(vb.update(|w, _| owner_b.is_rendered(w) && owner_b.is_focused(w)));
}

#[gpui::test]
fn scroll_preserves_short_live_peer_and_intentional_owners(cx: &mut gpui::TestAppContext) {
    // Short unwindowed transcript keeps buttons mounted; focus must not be stolen.
    for target in [Target::Worked, Target::Copy] {
        let (win, mut v, _) = open_sized(
            cx,
            tall_short_messages(),
            false,
            false,
            size(px(1200.0), px(720.0)),
        );
        seed_draft_and_top(win, &mut v);
        let owner = focus_target(&mut v, target, WORK_ID_TOP, "ans0");
        let center = win
            .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
            .unwrap();
        for _ in 0..10 {
            wheel_step(
                &mut v,
                center,
                ScrollDelta::Pixels(point(px(0.0), px(-800.0))),
            );
        }
        v.simulate_resize(size(px(1200.0), px(280.0)));
        draw(&mut v);
        win.update(&mut v, |ws, w, _| {
            assert!(wings_ui::scale::design(ws.transcript_scroll.offset().y) < -100.0);
            assert!(
                owner.is_rendered(w),
                "short {target:?} unexpectedly unmounted"
            );
            assert!(owner.is_focused(w), "short {target:?} lost mounted focus");
            assert!(!ws.focus.is_focused(w), "short {target:?} stole to root");
        })
        .unwrap();
        assert_next_find_works(win, &mut v, "unique-needle", &format!("short/{target:?}"));
    }

    // Short transcript with has_older=true is windowed and retires on unmount.
    let (win, mut v, _) = open_sized(
        cx,
        tall_short_messages(),
        true,
        false,
        size(px(1200.0), px(360.0)),
    );
    seed_draft_and_top(win, &mut v);
    let rev_before = win
        .read_with(&v, |ws, _| ws.workspace.transcript.messages.revision())
        .unwrap();
    let owner = tab_to_work(&mut v, WORK_ID_TOP, false);
    win.update(&mut v, |ws, _, cx| {
        let max_y = ws.transcript_scroll.max_offset().y;
        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    win.update(&mut v, |ws, w, _| {
        assert_eq!(ws.workspace.transcript.messages.revision(), rev_before);
        assert!(!owner.is_rendered(w), "has_older short should virtualize");
        assert!(!owner.is_focused(w), "has_older short stale focus");
        assert!(ws.focus.is_focused(w));
    })
    .unwrap();
    assert_next_find_works(win, &mut v, "unique-needle", "has-older-short");

    // Small scroll keeping the button mounted, composer focus, and peer window stay intact.
    let (win, mut v, _) = open_sized(
        cx,
        long_messages(25, false),
        false,
        false,
        size(px(1200.0), px(720.0)),
    );
    seed_draft_and_top(win, &mut v);
    let owner = tab_to_work(&mut v, WORK_ID_TOP, false);
    let (peer, mut other, _) = open_sized(
        cx,
        long_messages(25, false),
        false,
        false,
        size(px(1200.0), px(720.0)),
    );
    seed_draft_and_top(peer, &mut other);
    let peer_owner = tab_to_work(&mut other, WORK_ID_TOP, false);
    v.update(|w, _| w.activate_window());
    let center = win
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    wheel_step(
        &mut v,
        center,
        ScrollDelta::Pixels(point(px(0.0), px(-24.0))),
    );
    assert!(v.update(|w, _| owner.is_rendered(w) && owner.is_focused(w)));

    win.update(&mut v, |ws, _, cx| {
        let max_y = ws.transcript_scroll.max_offset().y;
        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    assert!(v.update(|w, _| !owner.is_rendered(w) && !owner.is_focused(w)));
    assert!(other.update(|w, _| peer_owner.is_rendered(w) && peer_owner.is_focused(w)));

    win.update(&mut v, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    for _ in 0..8 {
        wheel_step(
            &mut v,
            center,
            ScrollDelta::Pixels(point(px(0.0), px(600.0))),
        );
    }
    v.simulate_input(" ok");
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert_eq!(ws.composer_input.read(cx).text(), "keep 🦋 ok");
    })
    .unwrap();

    // Newly focused unmounted intentional handle is preserved across scroll.
    seed_draft_and_top(win, &mut v);
    let _old = tab_to_work(&mut v, WORK_ID_TOP, false);
    let intent = win
        .update(&mut v, |ws, w, cx| {
            let h = cx.focus_handle().tab_stop(true);
            w.focus(&h, cx);
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
            cx.notify();
            h
        })
        .unwrap();
    draw(&mut v);
    draw(&mut v);
    assert!(v.update(|w, _| intent.is_focused(w) && !intent.is_rendered(w)));
}

#[gpui::test]
fn scroll_interleave_and_idle_work(cx: &mut gpui::TestAppContext) {
    for mode in [
        "composer",
        "blur",
        "changed",
        "disabled",
        "blocked",
        "disabled-focus",
    ] {
        let (win, mut v, _) = open_sized(
            cx,
            long_messages(25, false),
            false,
            false,
            size(px(1200.0), px(720.0)),
        );
        seed_draft_and_top(win, &mut v);
        let owner = tab_to_work(&mut v, WORK_ID_TOP, false);
        let seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = seen.clone();
        let _sub = win
            .update(&mut v, |_, w, cx| {
                cx.on_focus_lost(w, move |ws, w, cx| {
                    flag.set(true);
                    match mode {
                        "composer" => ws.focus_composer(w, cx),
                        "blur" => w.blur(cx),
                        "changed" => ws.live.connection_generation += 1,
                        "disabled" => ws.shell.active_nav = NavDestination::Settings,
                        "blocked" => ws.shell.notifications_open = true,
                        "disabled-focus" => w.disable_focus(cx),
                        _ => unreachable!(),
                    }
                })
            })
            .unwrap();
        win.update(&mut v, |ws, _, cx| {
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
            cx.notify();
        })
        .unwrap();
        draw(&mut v);
        draw(&mut v);
        win.update(&mut v, |ws, w, cx| {
            assert!(seen.get(), "interleave {mode} did not fire on_focus_lost");
            assert!(!ws.focus.is_focused(w), "stole focus on scroll: {mode}");
            match mode {
                "composer" => assert!(ws.composer_input.focus_handle(cx).is_focused(w)),
                "blur" | "disabled-focus" => assert!(w.focused(cx).is_none()),
                _ => assert!(!owner.is_rendered(w)),
            }
        })
        .unwrap();
    }

    // Open Find, refocus the top disclosure, scroll it offscreen in one wheel step,
    // verify bounded row build, root focus recovery, and quiet idle draws.
    let msgs = long_messages(40, false);
    let total = msgs.len() as u64;
    let (win, mut v, _) = open_sized(cx, msgs, false, false, size(px(1200.0), px(720.0)));
    seed_draft_and_top(win, &mut v);
    send(win, &mut v, "secondary-f");
    v.simulate_input("unique-needle");
    draw(&mut v);
    draw(&mut v);
    win.update(&mut v, |ws, w, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    let _ = tab_to_work(&mut v, WORK_ID_TOP, false);
    let center = win
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    let before_step = work::so_far();
    wheel_step(
        &mut v,
        center,
        ScrollDelta::Pixels(point(px(0.0), px(-3000.0))),
    );
    draw(&mut v);
    let built = work::so_far().rows_built - before_step.rows_built;
    assert!(
        built < total,
        "expected windowed build < {total}, got {built}"
    );
    assert!(v.debug_bounds(WORK_ID_TOP).is_none());
    win.update(&mut v, |ws, w, _| {
        assert!(ws.workspace.transcript.find.open, "find should stay open");
        assert!(
            ws.focus.is_focused(w),
            "root must take focus while find open"
        );
    })
    .unwrap();
    assert_idle_quiet(&mut v, "find-open-scroll");

    let before_idle = work::so_far();
    for _ in 0..4 {
        draw(&mut v);
    }
    let after_idle = work::so_far();
    assert_eq!(after_idle.rows_projected, before_idle.rows_projected);
    assert_eq!(after_idle.rows_planned, before_idle.rows_planned);
    assert_eq!(after_idle.parses, before_idle.parses);
    send(win, &mut v, "secondary-f");
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.find.input.focus_handle(cx).is_focused(w));
        assert_eq!(ws.workspace.transcript.find.query, "unique-needle");
        assert_eq!(ws.composer_input.read(cx).text(), DRAFT);
    })
    .unwrap();
}

#[gpui::test]
fn find_open_pending_scroll_retires_worked(cx: &mut gpui::TestAppContext) {
    let (win, mut v, _) = open_sized(
        cx,
        long_messages(30, false),
        false,
        false,
        size(px(1200.0), px(720.0)),
    );
    seed_draft_and_top(win, &mut v);
    send(win, &mut v, "secondary-f");
    v.simulate_input("unique-needle");
    draw(&mut v);
    draw(&mut v);
    let hit = win
        .read_with(&v, |ws, _| {
            ws.workspace.transcript.find.active_match().cloned()
        })
        .unwrap()
        .expect("bottom match");
    win.update(&mut v, |ws, w, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    let owner = tab_to_work(&mut v, WORK_ID_TOP, false);
    win.update(&mut v, |ws, _, cx| {
        // Queue a pending Find scroll to be flushed during `sync_open_find` in render.
        ws.find.pending_scroll = Some(super::super::super::PendingFindScroll {
            hit,
            attempts: 0,
            awaiting_blocks: false,
        });
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    win.update(&mut v, |ws, w, _| {
        assert!(!owner.is_rendered(w), "pending scroll did not unmount work");
        assert!(!owner.is_focused(w), "pending scroll kept stale focus");
        assert!(ws.focus.is_focused(w), "pending scroll missed root focus");
    })
    .unwrap();
    assert_idle_quiet(&mut v, "pending-scroll");
}
