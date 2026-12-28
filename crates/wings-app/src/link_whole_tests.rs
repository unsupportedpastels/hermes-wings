//! Links of several words in the real window: what the pointer costs, two windows, and Find.

use gpui::{
    Bounds, Modifiers, Pixels, Point, TestAppContext, VisualTestContext, WindowHandle, point, px,
    size,
};
use wings_transcript::find::marks::debug_painted_marks;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::work::{Work, so_far};

use super::tests::{msg, pump};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace, find_glue};
use crate::{RuntimeOptions, install_test_guards};

const URL: &str = "https://example.test/market";
const REPLY: &str = "All of it is ready now: [Open the Agents Marketplace](https://example.test/market) and pick one of them.";

fn chat(count: usize) -> Vec<TranscriptMessage> {
    let mut rows: Vec<_> = (0..count - 1)
        .map(|i| {
            let role = [MessageRole::User, MessageRole::Assistant][i % 2];
            msg(&format!("m{i}"), role, &format!("Row {i} has plain words."))
        })
        .collect();
    rows.push(msg("last", MessageRole::Assistant, REPLY));
    rows
}

fn open(
    cx: &mut TestAppContext,
    messages: Vec<TranscriptMessage>,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        loaded.transcript.messages = messages.into();
        let options = RuntimeOptions::default();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, options, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws.transcript_scroll.scroll_to_bottom();
        cx.notify();
    })
    .unwrap();
    for _ in 0..4 {
        pump(&mut vcx);
    }
    (win, vcx)
}

fn words(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> Vec<Bounds<Pixels>> {
    let read =
        |ws: &WingsWorkspace, _: &gpui::App| ws.workspace.transcript.selection.debug_link_bounds();
    let all = win.read_with(vcx, read).unwrap().into_iter();
    all.filter(|(to, _)| to == URL).map(|(_, at)| at).collect()
}

fn move_to(vcx: &mut VisualTestContext, to: Point<Pixels>) {
    vcx.simulate_mouse_move(to, None, Modifiers::none());
    vcx.run_until_parked();
}

fn line_count(vcx: &mut VisualTestContext) -> usize {
    vcx.update(|window, _| window.painted_underlines().len())
}

fn cost(before: Work) -> (u64, u64) {
    let after = so_far();
    (
        after.chat_builds - before.chat_builds,
        after.rows_built - before.rows_built,
    )
}

#[gpui::test]
fn crossing_a_link_in_a_long_chat_redraws_only_on_the_way_in_and_out(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, chat(500));
    let words = words(win, &vcx);
    assert_eq!(words.len(), 4, "the link must be on screen");
    let y = words[0].center().y;
    // Settle the hover of the row itself first.
    let rest = point(words[0].left() - px(60.0), y);
    for back in [4.0, 2.0, 0.0] {
        move_to(&mut vcx, rest - point(px(back), px(0.0)));
        pump(&mut vcx);
    }

    let mut text = (0, 0);
    // The first way over the row brings up its buttons.
    for _ in 0..2 {
        let before = so_far();
        for step in 1..=20 {
            move_to(&mut vcx, rest + point(px(2.5 * step as f32), px(0.0)));
        }
        text = cost(before);
        println!("LINK_COST text sweep {text:?}");
    }

    let before = so_far();
    move_to(&mut vcx, words[0].center());
    let enter = cost(before);
    let before = so_far();
    let mut x = words[0].center().x;
    let mut moves = 0;
    while x < words[3].right() - px(3.0) {
        x += px(3.0);
        moves += 1;
        move_to(&mut vcx, point(x, y));
        assert_eq!(line_count(&mut vcx), 1);
    }
    let within = cost(before);
    let before = so_far();
    move_to(&mut vcx, point(words[3].right() + px(20.0), y));
    let leave = cost(before);
    println!(
        "LINK_COST (chat builds, rows) text 20 moves={text:?} enter={enter:?} within {moves} moves={within:?} leave={leave:?}"
    );
    assert_eq!(text, (0, 0));
    assert_eq!(within, (0, 0));
    assert_eq!((enter.0, leave.0), (1, 1));
    assert!(enter.1 < 60 && leave.1 < 60, "only the rows near the view");
    assert_eq!(line_count(&mut vcx), 0);
}

#[gpui::test]
fn crossing_a_link_with_its_tooltip_open_redraws_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, chat(500));
    let words = words(win, &vcx);
    let wait = |vcx: &mut VisualTestContext, ms| {
        let run = vcx.background_executor.clone();
        run.advance_clock(std::time::Duration::from_millis(ms));
        vcx.run_until_parked();
    };
    move_to(&mut vcx, words[0].center());
    wait(&mut vcx, 1_000);
    assert!(vcx.debug_bounds("portal-tooltip").is_some());
    let mut within = (0, 0);
    // The first way over the row brings up its buttons.
    for _ in 0..2 {
        let before = so_far();
        for word in &words {
            move_to(&mut vcx, word.center());
            wait(&mut vcx, 30);
        }
        within = cost(before);
        println!("LINK_COST with tooltip, over 4 words={within:?}");
    }
    assert_eq!(within, (0, 0));
    assert!(vcx.debug_bounds("portal-tooltip").is_some());
}

#[gpui::test]
fn a_message_in_two_windows_lights_in_the_one_under_the_pointer(cx: &mut TestAppContext) {
    let (a, mut in_a) = open(cx, chat(4));
    let (b, mut in_b) = open(cx, chat(4));
    let (at_a, at_b) = (words(a, &in_a), words(b, &in_b));
    assert_eq!(at_a, at_b);
    move_to(&mut in_a, at_a[1].center());
    assert_eq!((line_count(&mut in_a), line_count(&mut in_b)), (1, 0));
    pump(&mut in_b);
    assert_eq!((line_count(&mut in_a), line_count(&mut in_b)), (1, 0));
    move_to(&mut in_a, point(px(600.0), px(2.0)));
    move_to(&mut in_b, at_b[2].center());
    assert_eq!((line_count(&mut in_a), line_count(&mut in_b)), (0, 1));
}

#[gpui::test]
fn find_marks_run_across_the_words_of_a_link(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, chat(4));
    win.update(&mut vcx, |ws, window, cx| {
        find_glue::open_or_refocus(ws, window, cx);
        find_glue::apply_query(ws, "the Agents Market".into(), true, cx);
    })
    .unwrap();
    for _ in 0..3 {
        pump(&mut vcx);
    }
    let marks = |vcx: &VisualTestContext| {
        let read = |ws: &WingsWorkspace, _: &gpui::App| {
            debug_painted_marks(&ws.workspace.transcript.selection)
        };
        win.read_with(vcx, read).unwrap()
    };
    let words = words(win, &vcx);
    let rest = marks(&vcx);
    assert_eq!(rest.len(), 3, "{rest:?}");
    for (mark, word) in rest.iter().zip(&words[1..]) {
        assert!((mark.bounds.left() - word.left()).abs() < px(1.5));
    }
    move_to(&mut vcx, words[2].center());
    assert_eq!(line_count(&mut vcx), 1);
    assert_eq!(marks(&vcx), rest);
}
