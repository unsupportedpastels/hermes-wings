//! Regression tests for deferred first-mount of offscreen chat action bars.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Context, Entity, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, ParentElement, Render, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource,
    StatefulInteractiveElement, Styled, TestAppContext, TouchPhase, VisualTestContext, Window, div,
    point, size,
};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::COUNTS;
use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use crate::message_actions::reactions;
use crate::model::{MessageRole, TranscriptAction, TranscriptMessage, TranscriptState};

struct Chat {
    state: TranscriptState,
    scroll: ScrollHandle,
    actions: Rc<RefCell<Vec<TranscriptAction>>>,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let actions = Rc::clone(&self.actions);
        // Pass `None` for windowing to force a full unwindowed column layout,
        // matching resize or unmeasured reopen paths.
        div()
            .id("action-slot-test")
            .size_full()
            .font_family(wings_ui::faces::body())
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(render_transcript_with_clarify_input_windowed(
                &self.state,
                None,
                None,
                None,
                None,
                &Theme::dark(),
                move |action, _, _| actions.borrow_mut().push(action),
            ))
    }
}

fn take_counts() -> (usize, usize) {
    COUNTS.with(|c| c.replace((0, 0)))
}

fn make_messages(count: usize, reactions_on_last: bool) -> TranscriptState {
    let mut state = TranscriptState::default();
    for i in 0..count {
        let role = if i % 2 == 0 {
            MessageRole::User
        } else {
            MessageRole::Assistant
        };
        let content = if role == MessageRole::User {
            format!("Prompt {i}: check the north crossing and report back.")
        } else {
            format!(
                "Reply {i}: trail marker confirmed. {}",
                "The harbor path stays clear after dusk. ".repeat(1 + i % 3)
            )
            .trim()
            .to_owned()
        };
        let mut msg = TranscriptMessage {
            id: format!("m{i}"),
            role,
            content,
            ..TranscriptMessage::default()
        };
        if reactions_on_last && i + 1 == count {
            msg.reactions.enabled = true;
        }
        state.messages.push(msg);
    }
    state
}

fn open(
    cx: &mut TestAppContext,
    count: usize,
    reactions_on_last: bool,
) -> (Entity<Chat>, &mut VisualTestContext) {
    let (chat, v) = cx.add_window_view(|_, _| Chat {
        state: TranscriptState::default(),
        scroll: ScrollHandle::new(),
        actions: Rc::new(RefCell::new(Vec::new())),
    });
    v.simulate_resize(size(px(700.0), px(320.0)));
    v.simulate_accessibility_activation();
    v.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::none());
    v.run_until_parked();
    let state = make_messages(count, reactions_on_last);
    chat.update(v, |c, cx| {
        c.state = state;
        cx.notify();
    });
    take_counts();
    v.run_until_parked();
    (chat, v)
}

fn press(v: &mut VisualTestContext, key: &'static str) {
    let stroke = Keystroke::parse(key).expect("valid keystroke");
    v.simulate_event(KeyDownEvent {
        keystroke: stroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    v.simulate_event(KeyUpEvent { keystroke: stroke });
    v.run_until_parked();
}

fn focused_element_contains(v: &mut VisualTestContext, needle: &str) -> bool {
    let Some(json) = v.update(|w, _| w.debug_a11y_tree_json()) else {
        return false;
    };
    let focus_id = json.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("\"gpui_focus\": \"")?;
        rest.split('"').next()
    });
    let Some(focus_id) = focus_id else {
        return false;
    };
    let header = format!("\"{focus_id}\": {{");
    let mut in_node = false;
    for line in json.lines() {
        let trimmed = line.trim();
        if !in_node {
            if trimmed.starts_with(&header) {
                in_node = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("\"element_id\": \"") {
            return rest.contains(needle);
        }
        if line.starts_with("    }") {
            break;
        }
    }
    false
}

#[gpui::test]
fn defers_offscreen_slots_and_mounts_all_when_visible(cx: &mut TestAppContext) {
    let (chat, v) = open(cx, 40, false);
    take_counts();
    chat.update(v, |_, cx| cx.notify());
    v.run_until_parked();
    let (mounted, deferred) = take_counts();
    assert!(mounted > 0, "visible rows must mount action slots");
    assert!(
        deferred >= 25,
        "expected most offscreen rows deferred, got mounted={mounted} deferred={deferred}"
    );
    assert!(mounted < 15, "too many slots mounted: {mounted}");
    let tree = v
        .update(|w, _| w.debug_a11y_tree_json())
        .expect("a11y tree active");
    assert!(tree.contains("msg-1-m1-copy"));
    assert!(!tree.contains("msg-39-m39-copy"));

    // Negative control: when every row fits inside the viewport, nothing is deferred.
    take_counts();
    chat.update(v, |c, cx| {
        c.state = make_messages(2, false);
        cx.notify();
    });
    v.run_until_parked();
    let (small_mounted, small_deferred) = take_counts();
    assert!(
        small_mounted >= 2,
        "expected both rows mounted, got mounted={small_mounted} deferred={small_deferred}"
    );
    assert_eq!(small_deferred, 0, "no row should defer when all fit");
}

#[gpui::test]
fn scroll_hover_copy_and_leave_preserve_height_and_actions(cx: &mut TestAppContext) {
    let (chat, v) = open(cx, 40, false);
    let expected = chat.read_with(v, |c, _| c.state.messages[39].content.clone());
    let actions = chat.read_with(v, |c, _| Rc::clone(&c.actions));
    let max_top = chat.read_with(v, |c, _| c.scroll.max_offset().y);
    assert!(
        max_top > px(500.0),
        "expected tall list, max_top={max_top:?}"
    );
    assert!(
        !v.update(|w, _| w.debug_a11y_tree_json())
            .expect("a11y tree active")
            .contains("msg-39-m39-copy")
    );

    chat.update(v, |c, cx| {
        c.scroll.set_offset(point(px(0.0), -max_top));
        cx.notify();
    });
    v.run_until_parked();
    let max_bottom = chat.read_with(v, |c, _| c.scroll.max_offset().y);
    assert_eq!(
        max_top, max_bottom,
        "reserving slot bounds must not shift total scroll height"
    );
    assert!(
        v.update(|w, _| w.debug_a11y_tree_json())
            .expect("a11y tree active")
            .contains("msg-39-m39-copy"),
        "scrolled-in row must mount its focus stub on the same frame"
    );

    let body = chat
        .read_with(v, |c, _| c.state.selection.debug_block_bounds())
        .into_iter()
        .find(|(_, text, _)| text.starts_with("Reply 39:"))
        .expect("bottom reply bounds")
        .2;
    v.simulate_mouse_move(body.center(), None, Modifiers::none());
    v.run_until_parked();
    let copy = v
        .debug_bounds("focus-target-msg-39-m39-copy")
        .expect("active copy button after hover");
    v.simulate_mouse_move(copy.center(), None, Modifiers::none());
    actions.borrow_mut().clear();
    v.simulate_click(copy.center(), Modifiers::none());
    v.run_until_parked();
    assert!(
        actions
            .borrow()
            .iter()
            .any(|a| matches!(a, TranscriptAction::CopyCode(text) if text == &expected)),
        "expected CopyCode for row 39, got {:?}",
        *actions.borrow()
    );

    // Leaving hides the bar; clicking the old location may focus the transcript margin,
    // but must not fire Copy or any other message action.
    v.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::none());
    v.run_until_parked();
    actions.borrow_mut().clear();
    v.simulate_click(copy.center(), Modifiers::none());
    v.run_until_parked();
    assert!(
        actions
            .borrow()
            .iter()
            .all(|a| matches!(a, TranscriptAction::FocusTranscript)),
        "expected no action besides FocusTranscript, got {:?}",
        *actions.borrow()
    );
}

#[gpui::test]
fn keeps_focused_slot_mounted_after_scrolling_offscreen(cx: &mut TestAppContext) {
    let (chat, v) = open(cx, 40, false);
    let expected = chat.read_with(v, |c, _| c.state.messages[1].content.clone());
    let actions = chat.read_with(v, |c, _| Rc::clone(&c.actions));
    let mut focused = None;
    for _ in 0..24 {
        v.update(|w, cx| w.focus_next(cx));
        v.run_until_parked();
        if focused_element_contains(v, "msg-1-m1-copy") {
            focused = v.update(|w, cx| w.focused(cx));
            break;
        }
    }
    let owner = focused.expect("reached msg-1-m1-copy via Tab");
    actions.borrow_mut().clear();
    press(v, "enter");
    assert!(
        actions
            .borrow()
            .iter()
            .any(|a| matches!(a, TranscriptAction::CopyCode(text) if text == &expected))
    );

    let viewport = chat.read_with(v, |c, _| c.scroll.bounds());
    chat.update(v, |c, cx| {
        c.scroll.set_offset(point(px(0.0), px(-700.0)));
        cx.notify();
    });
    v.run_until_parked();
    let (rendered, still_focused) = v.update(|w, _| (owner.is_rendered(w), owner.is_focused(w)));
    assert_eq!((rendered, still_focused), (true, true));
    let at = v
        .debug_bounds("focus-target-msg-1-m1-copy")
        .expect("focused target remains mounted while clipped");
    assert!(!viewport.intersects(&at));

    actions.borrow_mut().clear();
    press(v, "space");
    assert!(
        actions
            .borrow()
            .iter()
            .any(|a| matches!(a, TranscriptAction::CopyCode(text) if text == &expected))
    );
}

#[gpui::test]
fn mounts_offscreen_slot_when_reaction_picker_is_open(cx: &mut TestAppContext) {
    let (chat, v) = open(cx, 40, true);
    take_counts();
    chat.update(v, |_, cx| cx.notify());
    v.run_until_parked();
    let (before_mounted, before_deferred) = take_counts();
    assert!(before_deferred > 0);

    v.update(|w, cx| reactions::set_picker_open("msg-39-m39-react", true, w, cx));
    take_counts();
    chat.update(v, |_, cx| cx.notify());
    v.run_until_parked();
    let (after_mounted, after_deferred) = take_counts();
    assert_eq!(after_deferred + 1, before_deferred);
    assert_eq!(after_mounted, before_mounted + 1);

    // Once mounted, closing the picker keeps the slot alive for consecutive frames.
    v.update(|w, cx| {
        reactions::dismiss_all(w, cx);
    });
    take_counts();
    chat.update(v, |_, cx| cx.notify());
    v.run_until_parked();
    let (_, final_deferred) = take_counts();
    assert_eq!(final_deferred, after_deferred);
}

#[gpui::test]
fn arms_scroll_gate_when_all_slots_are_deferred_on_frame_one(cx: &mut TestAppContext) {
    let (chat, v) = open(cx, 0, false);
    // Tall non-actionable assistant row (empty id -> no hover bar) pushes every
    // settled row well past the 32px clip margin on frame 1.
    let mut state = TranscriptState::default();
    state.messages.push(TranscriptMessage {
        id: String::new(),
        role: MessageRole::Assistant,
        content: (0..22)
            .map(|i| format!("Filler line {i:02} occupying the initial viewport."))
            .collect::<Vec<_>>()
            .join("\n"),
        ..TranscriptMessage::default()
    });
    for i in 0..8 {
        state.messages.push(TranscriptMessage {
            id: format!("su{i}"),
            role: MessageRole::User,
            content: format!("Settled prompt {i}\nline two"),
            ..TranscriptMessage::default()
        });
        state.messages.push(TranscriptMessage {
            id: format!("sa{i}"),
            role: MessageRole::Assistant,
            content: format!("Settled reply {i}\nline two\nline three"),
            ..TranscriptMessage::default()
        });
    }
    take_counts();
    chat.update(v, |c, cx| {
        c.state = state;
        cx.notify();
    });
    v.run_until_parked();
    let (mounted, deferred) = take_counts();
    assert_eq!(mounted, 0, "expected zero mounted slots on frame 1");
    assert!(
        deferred >= 16,
        "expected all settled slots deferred, got {deferred}"
    );

    let vp = chat.read_with(v, |c, _| c.scroll.bounds());
    let rest = point(vp.center().x, vp.top() + px(160.0));
    v.simulate_mouse_move(rest, None, Modifiers::none());
    v.run_until_parked();

    // Scroll a settled row directly under the stationary pointer.
    let max_y = chat.read_with(v, |c, _| c.scroll.max_offset().y);
    assert!(
        max_y > px(500.0),
        "expected tall scroll range, max_y={max_y:?}"
    );
    let dy = -(max_y * 0.45);
    v.simulate_event(ScrollEvent {
        position: rest,
        delta: ScrollDelta::Pixels(point(px(0.0), dy)),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    v.run_until_parked();
    let (after_wheel_mounted, _) = take_counts();
    assert!(
        after_wheel_mounted > 0,
        "expected entering settled rows to mount"
    );
    const TARGETS: &[&str] = &[
        "focus-target-msg-1-su0-user-copy",
        "focus-target-msg-2-sa0-copy",
        "focus-target-msg-3-su1-user-copy",
        "focus-target-msg-4-sa1-copy",
        "focus-target-msg-5-su2-user-copy",
        "focus-target-msg-6-sa2-copy",
        "focus-target-msg-7-su3-user-copy",
        "focus-target-msg-8-sa3-copy",
        "focus-target-msg-9-su4-user-copy",
        "focus-target-msg-10-sa4-copy",
        "focus-target-msg-11-su5-user-copy",
        "focus-target-msg-12-sa5-copy",
        "focus-target-msg-13-su6-user-copy",
        "focus-target-msg-14-sa6-copy",
        "focus-target-msg-15-su7-user-copy",
        "focus-target-msg-16-sa7-copy",
    ];
    // Scroll gate must suppress waking any active hover target during the wheel.
    for &sel in TARGETS {
        assert!(
            v.debug_bounds(sel).is_none(),
            "{sel} woke during wheel despite stationary pointer"
        );
    }

    // A pointer move clears the scroll gate so hovering a visible row wakes it.
    v.simulate_mouse_move(
        point(rest.x + px(1.0), rest.y + px(1.0)),
        None,
        Modifiers::none(),
    );
    v.run_until_parked();
    assert!(
        TARGETS.iter().any(|&sel| v.debug_bounds(sel).is_some()),
        "expected pointer move after wheel to reveal hovered row"
    );
}
