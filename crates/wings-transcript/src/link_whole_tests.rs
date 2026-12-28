//! A link of several words is one link: one underline, one tooltip, one press.
//!
//! Every case moves a real pointer over a mounted chat and reads what was painted.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Bounds, Context, IntoElement, Modifiers, MouseButton, MouseExitEvent, ParentElement, Pixels,
    Point, Render, ScrollHandle, Styled, TestAppContext, VisualTestContext, Window, WindowHandle,
    div, point, px, size,
};
use wings_ui::{Theme, scale};

use crate::model::{MessageRole, TranscriptAction, TranscriptMessage, TranscriptState};
use crate::view::render_transcript_with_scroll;

#[path = "link_whole_place_tests.rs"]
mod places;

const URL: &str = "http://192.0.2.7:9229/#/capabilities?tab=agents";
const REPLY: &str = "All of it is ready (`ea6a951f`): [Open the Agents Marketplace](http://192.0.2.7:9229/#/capabilities?tab=agents) and pick one.";
const NONE: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};

struct Chat {
    state: TranscriptState,
    scroll: ScrollHandle,
    log: Rc<RefCell<Vec<TranscriptAction>>>,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let log = Rc::clone(&self.log);
        let act = move |a: TranscriptAction, _: &mut Window, _: &mut gpui::App| {
            log.borrow_mut().push(a);
        };
        let (state, scroll) = (&self.state, Some(&self.scroll));
        let chat = render_transcript_with_scroll(state, scroll, &Theme::dark(), act);
        div().size_full().flex().flex_col().child(chat)
    }
}

struct Rig {
    win: WindowHandle<Chat>,
    v: VisualTestContext,
}

fn message(id: &str, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: content.into(),
        ..Default::default()
    }
}

impl Rig {
    fn new(cx: &mut TestAppContext, wide: f32, messages: Vec<TranscriptMessage>) -> Self {
        let win = cx.open_window(size(px(wide), px(700.0)), |_, _| Chat {
            state: TranscriptState {
                messages: messages.into(),
                ..Default::default()
            },
            scroll: ScrollHandle::new(),
            log: Rc::default(),
        });
        let mut rig = Self {
            win,
            v: VisualTestContext::from_window(win.into(), cx),
        };
        rig.move_to(point(px(1.0), px(690.0)));
        rig
    }

    fn reply(cx: &mut TestAppContext, wide: f32, content: &str) -> Self {
        Self::new(cx, wide, vec![message("a1", content)])
    }

    fn move_to(&mut self, to: Point<Pixels>) {
        self.v.simulate_mouse_move(to, None, NONE);
        self.v.run_until_parked();
    }

    fn wait(&mut self, ms: u64) {
        let run = self.v.background_executor.clone();
        run.advance_clock(Duration::from_millis(ms));
        self.v.run_until_parked();
    }

    /// The painted box of each word of the links to `url`, in reading order.
    fn words(&mut self, url: &str) -> Vec<Bounds<Pixels>> {
        let all = self
            .win
            .read_with(&self.v, |chat, _| chat.state.selection.debug_link_bounds());
        let ours = all.unwrap().into_iter().filter(|(to, _)| to == url);
        ours.map(|(_, at)| at).collect()
    }

    fn underlines(&mut self) -> Vec<Bounds<f32>> {
        let mut lines = self.v.update(|window, _| {
            let by = window.scale_factor();
            let lines = window.painted_underlines().into_iter();
            lines
                .map(|line| line.bounds.map(|at| at.as_f32() / by))
                .collect::<Vec<_>>()
        });
        lines.sort_by(|a, b| a.origin.y.total_cmp(&b.origin.y));
        lines
    }

    fn tooltip(&mut self) -> Option<Bounds<Pixels>> {
        self.v.debug_bounds("portal-tooltip")
    }

    fn opened(&self) -> Vec<TranscriptAction> {
        let log = self.win.read_with(&self.v, |chat, _| chat.log.clone());
        let log = log.unwrap();
        let log = log.borrow();
        let opens = |a: &&TranscriptAction| {
            matches!(
                a,
                TranscriptAction::OpenUrl(_) | TranscriptAction::OpenUrlExternal(_)
            )
        };
        log.iter().filter(opens).cloned().collect()
    }

    fn selected(&self) -> String {
        let read = |chat: &Chat, _: &gpui::App| {
            let state = &chat.state;
            state.selection.selected_text(&state.messages)
        };
        self.win.read_with(&self.v, read).unwrap()
    }

    fn edit(&mut self, change: impl FnOnce(&mut Chat)) {
        let done = self.win.update(&mut self.v, |chat, _, cx| {
            change(chat);
            cx.notify();
        });
        done.unwrap();
        self.v.run_until_parked();
    }

    /// Asserts that the only underlines are one unbroken line under each row of `words`.
    fn assert_whole(&mut self, words: &[Bounds<Pixels>], case: &str) {
        let rows = rows(words);
        let lines = self.underlines();
        assert_eq!(
            lines.len(),
            rows.len(),
            "{case}: one line per row, got {lines:?} for {rows:?}"
        );
        // A row that wraps ends in a space that is not underlined.
        let space = scale::chat(14.0);
        for (line, row) in lines.iter().zip(&rows) {
            let (left, right) = (f32::from(row.left()), f32::from(row.right()));
            let end = line.origin.x + line.size.width;
            // Its space is on the other side of a right-to-left word.
            let start = if case == "hebrew" { left + space } else { left };
            assert!(
                line.origin.x > left - 1.1
                    && line.origin.x < start + 1.1
                    && end < right + 1.1
                    && end > right - space,
                "{case}: {line:?} must reach from {left} to {right}"
            );
            let (top, bottom) = (f32::from(row.top()), f32::from(row.bottom()));
            assert!(
                line.origin.y > top && line.origin.y < bottom,
                "{case}: {line:?} {row:?}"
            );
        }
    }
}

/// The words of each painted row joined to one box.
fn rows(words: &[Bounds<Pixels>]) -> Vec<Bounds<Pixels>> {
    let mut rows: Vec<Bounds<Pixels>> = Vec::new();
    for word in words {
        match rows.last_mut() {
            Some(row) if (row.top() - word.top()).abs() < px(2.0) => *row = row.union(word),
            _ => rows.push(*word),
        }
    }
    rows
}

/// The middle of a word, and the space after it.
fn spots(word: &Bounds<Pixels>) -> [Point<Pixels>; 2] {
    let end = point(word.right() - px(1.5), word.center().y);
    [word.center(), end]
}

fn sized(percent: u16, run: impl FnOnce()) {
    scale::set_chat_text_percent(percent);
    run();
    scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
}

#[gpui::test]
fn pointing_at_any_word_or_space_underlines_the_whole_link(cx: &mut TestAppContext) {
    for (percent, wide) in [(90, 900.0), (90, 250.0), (175, 900.0), (175, 420.0)] {
        sized(percent, || {
            let mut rig = Rig::reply(cx, wide, REPLY);
            let words = rig.words(URL);
            assert_eq!(words.len(), 4, "{words:?}");
            let wraps = rows(&words).len() > 1;
            assert_eq!(wraps, wide < 500.0, "{percent}% {wide}: {words:?}");
            assert!(rig.underlines().is_empty(), "no line at rest");
            for (at, word) in words.iter().enumerate() {
                for spot in spots(word) {
                    rig.move_to(spot);
                    let case = format!("{percent}% {wide} word {at}");
                    rig.assert_whole(&words, &case);
                }
            }
            rig.move_to(point(px(1.0), px(690.0)));
            assert!(rig.underlines().is_empty(), "no line after leaving");
        });
    }
}

#[gpui::test]
fn one_tooltip_waits_once_and_stays_put_from_word_to_word(cx: &mut TestAppContext) {
    for wide in [900.0, 300.0] {
        let mut rig = Rig::reply(cx, wide, REPLY);
        let words = rig.words(URL);
        // The wait goes on while the pointer crosses from one word to the next.
        rig.move_to(words[0].center());
        rig.wait(120);
        assert_eq!(rig.tooltip(), None);
        rig.move_to(words[1].center());
        rig.wait(100);
        let first = rig.tooltip().expect("shown after 200 ms on the link");
        for word in &words {
            for spot in spots(word) {
                rig.move_to(spot);
                assert_eq!(rig.tooltip(), Some(first), "{wide}: must not move");
                rig.wait(20);
                assert_eq!(rig.tooltip(), Some(first), "{wide}: must not restart");
            }
        }
        rig.move_to(point(px(1.0), px(690.0)));
        assert_eq!(rig.tooltip(), None);
        rig.wait(1_000);
    }
}

#[gpui::test]
fn a_press_that_ends_on_the_next_word_opens_the_link_once(cx: &mut TestAppContext) {
    let mut rig = Rig::reply(cx, 900.0, REPLY);
    let words = rig.words(URL);
    let open = [TranscriptAction::OpenUrl(URL.into())];
    for pair in words.windows(2) {
        let y = pair[0].center().y;
        let (a, b) = (
            point(pair[1].left() - px(1.0), y),
            point(pair[1].left() + px(1.2), y),
        );
        for (from, to) in [(a, b), (b, a)] {
            rig.move_to(from);
            rig.v.simulate_mouse_down(from, MouseButton::Left, NONE);
            rig.v.simulate_mouse_move(to, Some(MouseButton::Left), NONE);
            rig.v.simulate_mouse_up(to, MouseButton::Left, NONE);
            assert_eq!(rig.opened(), open, "{from:?} to {to:?}");
            rig.edit(|chat| chat.log.borrow_mut().clear());
        }
    }
    // Let go just beside the link.
    let last = words[3];
    let inside = point(last.right() - px(1.0), last.center().y);
    let outside = point(last.right() + px(1.5), last.center().y);
    for (from, to) in [(inside, outside), (outside, inside)] {
        rig.move_to(from);
        rig.v.simulate_mouse_down(from, MouseButton::Left, NONE);
        rig.v.simulate_mouse_move(to, Some(MouseButton::Left), NONE);
        rig.v.simulate_mouse_up(to, MouseButton::Left, NONE);
        assert!(rig.opened().is_empty(), "{from:?} to {to:?}");
    }
    // The released press is spent.
    rig.v.simulate_mouse_up(inside, MouseButton::Left, NONE);
    assert!(rig.opened().is_empty());
}

#[gpui::test]
fn a_drag_over_the_link_selects_its_words_and_opens_nothing(cx: &mut TestAppContext) {
    let mut rig = Rig::reply(cx, 900.0, REPLY);
    let words = rig.words(URL);
    let y = words[0].center().y;
    let (from, to) = (
        point(words[0].left() + px(1.0), y),
        point(words[3].right() - px(1.0), y),
    );
    rig.move_to(from);
    rig.v.simulate_mouse_down(from, MouseButton::Left, NONE);
    for word in &words {
        rig.v
            .simulate_mouse_move(word.center(), Some(MouseButton::Left), NONE);
    }
    rig.v.simulate_mouse_move(to, Some(MouseButton::Left), NONE);
    rig.v.simulate_mouse_up(to, MouseButton::Left, NONE);
    rig.v.run_until_parked();
    assert_eq!(rig.selected(), "Open the Agents Marketplace");
    assert!(rig.opened().is_empty());
}

#[gpui::test]
fn two_links_to_one_address_answer_one_at_a_time(cx: &mut TestAppContext) {
    let text = format!("Try [the first one]({URL}) [the second one]({URL}) now.");
    let mut rig = Rig::new(cx, 900.0, vec![message("a1", &text), message("a2", &text)]);
    let words = rig.words(URL);
    assert_eq!(words.len(), 12);
    for own in words.chunks(3) {
        for word in own {
            rig.move_to(word.center());
            rig.assert_whole(own, "twin");
        }
    }
    // A press on one is not a press on the other.
    let gap = (words[2].right() + words[3].left()) / 2.0;
    let y = words[2].center().y;
    let (a, b) = (words[2].right() - px(1.0), words[3].left() + px(1.0));
    assert!(gap > a && gap < b);
    rig.move_to(point(a, y));
    rig.v
        .simulate_mouse_down(point(a, y), MouseButton::Left, NONE);
    rig.v
        .simulate_mouse_up(point(b, y), MouseButton::Left, NONE);
    assert!(rig.opened().is_empty());
}

#[gpui::test]
fn the_line_goes_when_the_link_scrolls_away_is_replaced_or_the_pointer_leaves(
    cx: &mut TestAppContext,
) {
    let mut messages = vec![message("a1", REPLY)];
    messages.extend((0..60).map(|i| message(&format!("b{i}"), "A line of plain words.")));
    let mut rig = Rig::new(cx, 900.0, messages);
    let words = rig.words(URL);
    let at = words[2].center();

    rig.move_to(at);
    rig.wait(250);
    assert!(rig.tooltip().is_some());
    rig.v.simulate_event(MouseExitEvent {
        position: point(px(-1.0), at.y),
        pressed_button: None,
        modifiers: NONE,
    });
    rig.v.run_until_parked();
    assert!(rig.underlines().is_empty(), "pointer left the window");
    assert_eq!(rig.tooltip(), None, "pointer left the window");
    rig.wait(1_000);
    rig.edit(|_| {});
    assert!(
        rig.underlines().is_empty(),
        "a redraw must not bring it back"
    );
    rig.move_to(at);
    rig.assert_whole(&words, "pointer came back");

    rig.edit(|chat| chat.scroll.set_offset(point(px(0.0), px(-400.0))));
    assert!(rig.underlines().is_empty(), "scrolled away");
    assert_eq!(rig.tooltip(), None, "scrolled away");
    rig.edit(|chat| chat.scroll.set_offset(point(px(0.0), px(0.0))));
    rig.move_to(at + point(px(1.0), px(0.0)));
    rig.assert_whole(&words, "scrolled back");

    rig.edit(|chat| {
        let mut all = chat.state.messages.to_vec();
        all[0].content = "No link here any more, only plain words in the same place.".into();
        chat.state.messages = all.into();
    });
    assert!(rig.underlines().is_empty(), "replaced");
    assert_eq!(rig.tooltip(), None, "replaced");
}

#[gpui::test]
fn the_wheel_takes_the_line_and_the_tooltip_away(cx: &mut TestAppContext) {
    let mut messages = vec![message("a1", REPLY)];
    messages.extend((0..60).map(|i| message(&format!("b{i}"), "A line of plain words.")));
    let mut rig = Rig::new(cx, 900.0, messages);
    let at = rig.words(URL)[1].center();
    rig.move_to(at);
    rig.wait(250);
    assert!(rig.tooltip().is_some());
    rig.v.simulate_event(gpui::ScrollEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
        ..Default::default()
    });
    rig.v.run_until_parked();
    let moved = rig.words(URL);
    assert!(
        moved.iter().all(|word| !word.contains(&at)),
        "the chat must have scrolled: {moved:?}"
    );
    assert!(rig.underlines().is_empty());
    assert_eq!(rig.tooltip(), None);
}

#[gpui::test]
fn a_press_does_not_open_an_address_that_replaced_the_pressed_one(cx: &mut TestAppContext) {
    let mut rig = Rig::reply(cx, 900.0, REPLY);
    let at = rig.words(URL)[1].center();
    rig.move_to(at);
    rig.v.simulate_mouse_down(at, MouseButton::Left, NONE);
    rig.edit(|chat| {
        let mut all = chat.state.messages.to_vec();
        all[0].content = REPLY.replace("agents)", "other)");
        chat.state.messages = all.into();
    });
    rig.v.simulate_mouse_up(at, MouseButton::Left, NONE);
    assert!(rig.opened().is_empty());
    // The same address drawn again keeps the press.
    let other = URL.replace("agents", "other");
    rig.v.simulate_mouse_down(at, MouseButton::Left, NONE);
    rig.edit(|_| {});
    rig.v.simulate_mouse_up(at, MouseButton::Left, NONE);
    assert_eq!(rig.opened(), [TranscriptAction::OpenUrl(other)]);
}

#[gpui::test]
fn a_reply_that_grows_keeps_the_line_and_the_tooltip(cx: &mut TestAppContext) {
    let mut reply = message("a1", REPLY);
    reply.streaming = true;
    let mut rig = Rig::new(cx, 900.0, vec![reply]);
    let words = rig.words(URL);
    rig.move_to(words[1].center());
    rig.wait(250);
    let tip = rig.tooltip().expect("tooltip");
    for part in 1..12 {
        rig.edit(|chat| {
            let mut all = chat.state.messages.to_vec();
            all[0].content = format!("{REPLY}{}", " More words follow.".repeat(part));
            all[0].streaming = part < 11;
            chat.state.messages = all.into();
        });
        let words = rig.words(URL);
        rig.assert_whole(&words, &format!("part {part}"));
        assert_eq!(rig.tooltip(), Some(tip), "part {part}");
    }
}
