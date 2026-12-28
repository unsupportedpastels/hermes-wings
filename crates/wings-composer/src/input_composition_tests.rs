use super::*;
use crate::menus::TriggerBounds;
use crate::menus::model_picker::model_picker_p2::{PickerAction, RowEditCaps};
use crate::model::{ComposerAction as CA, ComposerMenu, ComposerState, EffortLevel, ModelOption};
use gpui::{
    AppContext as _, Context, Entity, EntityInputHandler, Focusable, IntoElement, KeyDownEvent,
    Keystroke, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    WindowHandle, div,
};
use std::{cell::RefCell, rc::Rc};

fn press_keys<V: 'static>(vcx: &mut VisualTestContext, win: WindowHandle<V>, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    for token in spec.split_whitespace() {
        let ks = Keystroke::parse_with_os(token, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    }
}

struct InputHost {
    input: Entity<ComposerInput>,
    sibling: Entity<ComposerInput>,
    bubbled: Rc<RefCell<Vec<String>>>,
}

impl Render for InputHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bubbled = Rc::clone(&self.bubbled);
        div()
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                let k = ev.keystroke.key.clone();
                if matches!(k.as_str(), "up" | "down" | "enter" | "escape" | "tab") {
                    cx.stop_propagation();
                }
                bubbled.borrow_mut().push(k);
            })
            .child(self.input.clone())
            .child(self.sibling.clone())
    }
}

type MountedInput = (
    WindowHandle<InputHost>,
    VisualTestContext,
    Entity<ComposerInput>,
    Entity<ComposerInput>,
    Rc<RefCell<Vec<ComposerInputEvent>>>,
    Rc<RefCell<Vec<String>>>,
);

fn mount_input(cx: &mut TestAppContext, single_line: bool, list_owned: bool) -> MountedInput {
    wings_protocol::credentials::deny_os_keychain();
    let events = Rc::new(RefCell::new(Vec::new()));
    let bubbled = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&events);
    let bub = Rc::clone(&bubbled);
    let mut primary = None;
    let mut other = None;
    let win = cx.add_window(|w, cx| {
        Theme::dark().set_global(cx);
        let input = cx.new(|cx| {
            let mut inp = ComposerInput::new("", single_line, cx);
            if list_owned {
                inp.set_list_owned_keys(true);
            }
            inp
        });
        let sibling = cx.new(|cx| {
            let mut inp = ComposerInput::new("", false, cx);
            inp.set_text("unrelated draft", cx);
            inp
        });
        w.activate_window();
        w.focus(&input.focus_handle(cx), cx);
        w.subscribe(&input, cx, move |_, ev: &ComposerInputEvent, _, _| {
            if !matches!(ev, ComposerInputEvent::FocusChanged(_)) {
                seen.borrow_mut().push(ev.clone());
            }
        })
        .detach();
        primary = Some(input.clone());
        other = Some(sibling.clone());
        InputHost {
            input,
            sibling,
            bubbled: bub,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (win, vcx, primary.unwrap(), other.unwrap(), events, bubbled)
}

#[gpui::test]
fn composing_keeps_the_painted_range_until_a_real_commit(cx: &mut TestAppContext) {
    wings_protocol::credentials::deny_os_keychain();
    let events = Rc::new(RefCell::new(Vec::new()));
    let win = cx.add_window(|w, cx| {
        Theme::dark().set_global(cx);
        let mut input = ComposerInput::new("", false, cx);
        input.set_text("A😀 old!", cx);
        input.draft.select("A😀 old".len(), "A😀 ".len());
        w.activate_window();
        w.focus(&input.focus_handle(cx), cx);
        let seen = Rc::clone(&events);
        w.subscribe(
            &cx.entity(),
            cx,
            move |_, event: &ComposerInputEvent, _, _| {
                if !matches!(event, ComposerInputEvent::FocusChanged(_)) {
                    seen.borrow_mut().push(event.clone());
                }
            },
        )
        .detach();
        input
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    for (text, selection) in [("ni", 1..1), ("你好", 0..1)] {
        win.update(&mut vcx, |i, w, cx| {
            i.replace_and_mark_text_in_range(None, text, Some(selection), w, cx);
        })
        .unwrap();
    }
    let _ = vcx.refresh();
    vcx.run_until_parked();
    win.update(&mut vcx, |i, w, cx| {
        let painted = i.last_layout.as_ref().unwrap();
        assert_eq!(painted.text.as_ref(), "A😀 你好!");
        assert_eq!(painted.marked_range, Some("A😀 ".len().."A😀 你好".len()));
        assert_eq!(i.marked_text_range(w, cx), Some(4..6));
        assert_eq!(i.selected_text_range(false, w, cx).unwrap().range, 4..5);
    })
    .unwrap();
    assert!(events.borrow().is_empty(), "{:?}", events.borrow());
    // Moving the caret within the candidate is not a composition end.
    vcx.simulate_keystrokes("right");
    win.update(&mut vcx, |i, w, cx| {
        assert_eq!(i.selected_text_range(false, w, cx).unwrap().range, 5..5);
        assert_eq!(i.marked_text_range(w, cx), Some(4..6));
    })
    .unwrap();
    for key in ["enter", "shift-enter", "secondary-enter", "escape", "tab"] {
        vcx.simulate_keystrokes(key);
        win.update(&mut vcx, |i, w, cx| {
            assert_eq!(i.marked_text_range(w, cx), Some(4..6), "{key}");
            assert_eq!(i.text(), "A😀 你好!");
        })
        .unwrap();
        assert!(events.borrow().is_empty(), "{key}: {:?}", events.borrow());
    }
    win.update(&mut vcx, |i, w, cx| {
        i.replace_text_in_range(None, "你好", w, cx);
        assert_eq!(i.marked_range(), None);
        assert_eq!(i.selected_text_range(false, w, cx).unwrap().range, 6..6);
        i.unmark_text(w, cx);
    })
    .unwrap();
    // Cancel an insertion and reconvert unchanged text: neither is another draft edit.
    win.update(&mut vcx, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_and_mark_text_in_range(None, "", None, w, cx);
        i.replace_and_mark_text_in_range(Some(4..6), "你好", None, w, cx);
        i.unmark_text(w, cx);
    })
    .unwrap();
    vcx.simulate_keystrokes("enter");
    assert_eq!(
        *events.borrow(),
        [
            ComposerInputEvent::Changed("A😀 你好!".into()),
            ComposerInputEvent::Submit("A😀 你好!".into()),
        ]
    );
}

#[gpui::test]
fn single_line_marked_navigation_preserves_mark_and_clamps_to_range(cx: &mut TestAppContext) {
    let (win, mut vcx, input, sibling, events, bubbled) = mount_input(cx, true, false);
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "coder", Some(5..5), w, cx);
        });
    });
    vcx.run_until_parked();
    events.borrow_mut().clear();

    // No-op right at end of mark keeps mark and avoids resetting caret blink.
    let epoch = vcx.read(|cx| input.read(cx).blink_epoch);
    press_keys(&mut vcx, win, "right shift-right end");
    vcx.read(|cx| {
        let i = input.read(cx);
        assert_eq!(i.marked_range(), Some(0..5));
        assert_eq!(i.selected_range(), 5..5);
        assert_eq!(i.blink_epoch, epoch);
    });
    // Interior move preserves mark; plain up/down keep caret in place without bubbling.
    press_keys(&mut vcx, win, "left left");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), 3..3);
        assert_eq!(input.read(cx).marked_range(), Some(0..5));
    });
    let epoch_mid = vcx.read(|cx| input.read(cx).blink_epoch);
    press_keys(&mut vcx, win, "up down");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), 3..3);
        assert_eq!(input.read(cx).marked_range(), Some(0..5));
        assert_eq!(input.read(cx).blink_epoch, epoch_mid);
    });
    press_keys(&mut vcx, win, "enter shift-enter secondary-enter tab");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).marked_range(), Some(0..5));
        assert_eq!(sibling.read(cx).text(), "unrelated draft");
    });
    assert!(events.borrow().is_empty(), "{:?}", events.borrow());
    assert!(bubbled.borrow().is_empty(), "{:?}", bubbled.borrow());

    // Surrounding committed text: "pre coder post", mark 4..9.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.set_text("pre post", cx);
            i.set_cursor_offset(4, cx);
            i.replace_and_mark_text_in_range(Some(4..4), "coder ", Some(6..6), w, cx);
        });
    });
    vcx.run_until_parked();
    events.borrow_mut().clear();
    let epoch_end = vcx.read(|cx| input.read(cx).blink_epoch);
    press_keys(&mut vcx, win, "right down end shift-right");
    vcx.read(|cx| {
        let i = input.read(cx);
        assert_eq!(i.marked_range(), Some(4..10));
        assert_eq!(i.selected_range(), 10..10);
        assert_eq!(i.blink_epoch, epoch_end);
    });
    press_keys(&mut vcx, win, "home left up shift-left");
    vcx.read(|cx| {
        let i = input.read(cx);
        assert_eq!(i.marked_range(), Some(4..10));
        assert_eq!(i.selected_range(), 4..4);
    });
    // Word movement clamped to mark boundaries too.
    press_keys(&mut vcx, win, "alt-right ctrl-right end");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
        assert_eq!(input.read(cx).selected_range(), 10..10);
    });
    press_keys(&mut vcx, win, "alt-left ctrl-left");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
        assert_eq!(input.read(cx).selected_range(), 4..4);
    });
    // Reversed selection inside mark and collapse.
    press_keys(&mut vcx, win, "end shift-left shift-left");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), 8..10);
        assert!(input.read(cx).selection_reversed());
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
    });
    press_keys(&mut vcx, win, "right enter");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), 10..10);
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
    });
    assert!(events.borrow().is_empty());

    // Non-plain vertical arrow still moves within mark; plain up/down leave caret parked.
    press_keys(&mut vcx, win, "home right right");
    vcx.read(|cx| assert_eq!(input.read(cx).selected_range(), 6..6));
    press_keys(&mut vcx, win, "alt-up");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), 4..4);
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
    });
    // Non-key move_cursor (mouse path) keeps mark inside and finishes outside.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| i.move_cursor(7, false, false, true, w, cx));
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
        input.update(cx, |i, cx| i.move_cursor(0, false, false, true, w, cx));
        assert_eq!(input.read(cx).marked_range(), None);
        // Ordinary (unmarked) keyboard navigation still reaches both buffer edges.
        input.update(cx, |i, cx| i.set_cursor_offset(5, cx));
    });
    press_keys(&mut vcx, win, "home");
    vcx.read(|cx| assert_eq!(input.read(cx).selected_range(), 0..0));
    press_keys(&mut vcx, win, "end");
    vcx.read(|cx| {
        assert_eq!(
            input.read(cx).selected_range(),
            input.read(cx).text().len()..input.read(cx).text().len()
        );
    });
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(4..10), "coder ", Some(6..6), w, cx);
        });
    });

    // EntityInputHandler::set_selected_text_range inside keeps mark; outside finishes it.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| i.set_selected_text_range(5..8, w, cx));
        assert_eq!(input.read(cx).marked_range(), Some(4..10));
        assert_eq!(input.read(cx).selected_range(), 5..8);
        input.update(cx, |i, cx| i.set_selected_text_range(1..1, w, cx));
        assert_eq!(input.read(cx).marked_range(), None);
        assert_eq!(input.read(cx).selected_range(), 1..1);
    });

    // SelectAll across surrounding text finishes composition.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(4..9), "cod", Some(3..3), w, cx);
        });
        assert_eq!(input.read(cx).marked_range(), Some(4..7));
    });
    press_keys(&mut vcx, win, "secondary-a");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).marked_range(), None);
        assert_eq!(
            input.read(cx).selected_range(),
            0..input.read(cx).text().len()
        );
    });
}

#[gpui::test]
fn marked_navigation_handles_unicode_commit_and_cancel(cx: &mut TestAppContext) {
    let (win, mut vcx, input, _, events, _) = mount_input(cx, true, false);
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.set_text("A😀 !", cx);
            i.replace_and_mark_text_in_range(Some(4..4), "你好", Some(2..2), w, cx);
        });
    });
    vcx.run_until_parked();
    let mark_start = "A😀 ".len();
    let mark_mid = "A😀 你".len();
    let mark_end = "A😀 你好".len();
    events.borrow_mut().clear();

    press_keys(&mut vcx, win, "right down end");
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            assert_eq!(i.marked_range(), Some(mark_start..mark_end));
            assert_eq!(i.marked_text_range(w, cx), Some(4..6));
            assert_eq!(i.selected_range(), mark_end..mark_end);
        });
    });
    press_keys(&mut vcx, win, "left");
    vcx.read(|cx| assert_eq!(input.read(cx).selected_range(), mark_mid..mark_mid));
    press_keys(&mut vcx, win, "left left");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), mark_start..mark_start);
        assert_eq!(input.read(cx).marked_range(), Some(mark_start..mark_end));
    });
    // Explicit commit from interior replaces the whole mark, not mid-word.
    press_keys(&mut vcx, win, "right");
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| i.replace_text_in_range(None, "東京", w, cx));
    });
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert_eq!(input.read(cx).text(), "A😀 東京!");
        assert_eq!(input.read(cx).marked_range(), None);
    });
    assert_eq!(
        *events.borrow(),
        [ComposerInputEvent::Changed("A😀 東京!".into())]
    );
    events.borrow_mut().clear();

    // ZWJ emoji + combining acute grapheme stepping and cancel after right.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(4..6), "👨‍👩‍👧e\u{301}", None, w, cx);
        });
    });
    vcx.run_until_parked();
    events.borrow_mut().clear();
    let zwj_len = "👨‍👩‍👧".len();
    let full_len = "👨‍👩‍👧e\u{301}".len();
    press_keys(&mut vcx, win, "right left");
    vcx.read(|cx| {
        assert_eq!(
            input.read(cx).selected_range(),
            (mark_start + zwj_len)..(mark_start + zwj_len)
        );
        assert_eq!(
            input.read(cx).marked_range(),
            Some(mark_start..(mark_start + full_len))
        );
    });
    press_keys(&mut vcx, win, "right");
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "", None, w, cx)
        });
    });
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert_eq!(input.read(cx).text(), "A😀 !");
        assert_eq!(input.read(cx).marked_range(), None);
    });
    assert_eq!(
        *events.borrow(),
        [ComposerInputEvent::Changed("A😀 !".into())]
    );
    events.borrow_mut().clear();

    // Explicit unmark does not duplicate Changed on single-line and unlocks Submit.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.set_text("", cx);
            i.replace_and_mark_text_in_range(None, "coder", Some(5..5), w, cx);
        });
    });
    vcx.run_until_parked();
    events.borrow_mut().clear();
    press_keys(&mut vcx, win, "right");
    vcx.update(|w, cx| input.update(cx, |i, cx| i.unmark_text(w, cx)));
    vcx.run_until_parked();
    assert!(events.borrow().is_empty());
    press_keys(&mut vcx, win, "enter");
    assert_eq!(
        *events.borrow(),
        [ComposerInputEvent::Submit("coder".into())]
    );
}

#[gpui::test]
fn single_line_escape_blur_list_owned_and_non_edit_shortcuts(cx: &mut TestAppContext) {
    let (win, mut vcx, input, sibling, events, bubbled) = mount_input(cx, true, true);
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "coder", Some(5..5), w, cx);
        });
    });
    vcx.run_until_parked();
    events.borrow_mut().clear();
    bubbled.borrow_mut().clear();

    // Composing suppresses list-owned bubbling even after right.
    press_keys(&mut vcx, win, "right up down enter tab");
    assert!(bubbled.borrow().is_empty(), "{:?}", bubbled.borrow());
    assert_eq!(vcx.read(|cx| input.read(cx).marked_range()), Some(0..5));

    // Non-edit shortcuts are not broadly swallowed.
    press_keys(&mut vcx, win, "secondary-k secondary-b secondary-g");
    assert_eq!(*bubbled.borrow(), ["k", "b", "g"]);
    assert_eq!(vcx.read(|cx| input.read(cx).marked_range()), Some(0..5));
    bubbled.borrow_mut().clear();

    // Single-line Escape unmarks and stops propagation (keeps surrounding popup open).
    press_keys(&mut vcx, win, "escape");
    assert_eq!(vcx.read(|cx| input.read(cx).marked_range()), None);
    assert!(events.borrow().is_empty());
    assert!(bubbled.borrow().is_empty());
    // Now unmarked, list-owned keys bubble normally.
    press_keys(&mut vcx, win, "down enter escape");
    assert_eq!(*bubbled.borrow(), ["down", "enter", "escape"]);

    // Focus blur commits/unmarks without touching unrelated sibling draft.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..5), "coder", Some(5..5), w, cx);
        });
    });
    press_keys(&mut vcx, win, "right");
    assert_eq!(vcx.read(|cx| input.read(cx).marked_range()), Some(0..5));
    vcx.update(|w, cx| w.focus(&sibling.focus_handle(cx), cx));
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert_eq!(input.read(cx).marked_range(), None);
        assert_eq!(sibling.read(cx).text(), "unrelated draft");
    });
    vcx.update(|w, cx| w.focus(&input.focus_handle(cx), cx));
    vcx.run_until_parked();
    bubbled.borrow_mut().clear();
    press_keys(&mut vcx, win, "left right");
    assert_eq!(vcx.read(|cx| input.read(cx).selected_range()), 5..5);
    assert_eq!(vcx.read(|cx| input.read(cx).text().to_owned()), "coder");
    press_keys(&mut vcx, win, "enter");
    assert_eq!(*bubbled.borrow(), ["enter"]);
}

#[gpui::test]
fn multiline_marked_navigation_clamps_and_respects_completion(cx: &mut TestAppContext) {
    let (win, mut vcx, input, _, events, bubbled) = mount_input(cx, false, false);
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.set_text("line1\nA😀 !\nline3", cx);
            i.replace_and_mark_text_in_range(Some(10..10), "你好", Some(1..1), w, cx);
        });
    });
    vcx.run_until_parked();
    let start = "line1\nA😀 ".len();
    let mid = "line1\nA😀 你".len();
    let end = "line1\nA😀 你好".len();
    events.borrow_mut().clear();

    // With completion open, plain up/down leave interior caret and mark untouched.
    vcx.update(|_, cx| input.update(cx, |i, _| i.set_completion_open(true)));
    press_keys(&mut vcx, win, "up down");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), mid..mid);
        assert_eq!(input.read(cx).marked_range(), Some(start..end));
    });
    assert!(bubbled.borrow().is_empty());

    // Without completion open, vertical/horizontal/line navigation stays clamped inside mark.
    vcx.update(|_, cx| input.update(cx, |i, _| i.set_completion_open(false)));
    press_keys(&mut vcx, win, "up");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), start..start);
        assert_eq!(input.read(cx).marked_range(), Some(start..end));
    });
    press_keys(&mut vcx, win, "down right end");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), end..end);
        assert_eq!(input.read(cx).marked_range(), Some(start..end));
    });
    press_keys(
        &mut vcx,
        win,
        "enter shift-enter secondary-enter tab escape",
    );
    vcx.read(|cx| assert_eq!(input.read(cx).marked_range(), Some(start..end)));
    assert!(events.borrow().is_empty());

    // Single-row multiline (next_row == None) and unlaid-out fallback stay clamped to mark.
    vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.set_text("A😀 !", cx);
            i.replace_and_mark_text_in_range(Some(4..4), "你好", Some(1..1), w, cx);
        });
    });
    vcx.run_until_parked();
    let s0 = "A😀 ".len();
    let e0 = "A😀 你好".len();
    press_keys(&mut vcx, win, "up");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), s0..s0);
        assert_eq!(input.read(cx).marked_range(), Some(s0..e0));
    });
    press_keys(&mut vcx, win, "down");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), e0..e0);
        assert_eq!(input.read(cx).marked_range(), Some(s0..e0));
    });
    vcx.update(|_, cx| input.update(cx, |i, _| i.last_layout = None));
    press_keys(&mut vcx, win, "up");
    vcx.read(|cx| {
        assert_eq!(input.read(cx).selected_range(), s0..s0);
        assert_eq!(input.read(cx).marked_range(), Some(s0..e0));
    });
}

struct PickerHost {
    state: ComposerState,
    bounds: TriggerBounds,
    sent: Vec<CA>,
}

impl Render for PickerHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        div().size_full().flex().flex_col().justify_end().child(
            crate::view::render_composer_with_bounds(
                &self.state,
                None,
                &self.bounds,
                &Theme::dark(),
                move |a, _, cx| {
                    weak.update(cx, |host, cx| {
                        host.sent.push(a.clone());
                        host.state.apply_action(a);
                        cx.notify();
                    })
                    .unwrap();
                },
            ),
        )
    }
}

fn model_opt(id: &str, name: &str, selected: bool) -> ModelOption {
    ModelOption {
        id: id.into(),
        display_name: name.into(),
        provider: "Nous".into(),
        context_label: "128k".into(),
        is_selected: selected,
        badge: None,
    }
}

fn is_selection_or_menu_action(a: &CA) -> bool {
    matches!(
        a,
        CA::SelectActiveModel
            | CA::SelectModelFrom { .. }
            | CA::SelectModel(_)
            | CA::DismissMenu
            | CA::Picker(PickerAction::OpenActiveSubmenu | PickerAction::ToggleActiveFavorite)
    )
}

#[gpui::test]
fn mounted_model_search_marked_navigation_never_selects_or_opens_submenu(cx: &mut TestAppContext) {
    wings_protocol::credentials::deny_os_keychain();
    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "alpha".into(),
        available_models: vec![
            model_opt("alpha", "Alpha", true),
            model_opt("beta", "Beta", false),
            model_opt("coder", "Coder", false),
        ],
        ..Default::default()
    };
    state.model_picker.available_slugs = vec!["nous".into(); 3];
    state.model_picker.slug_grouped = true;
    state.model_picker.p2.row_caps.insert(
        "nous::beta".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EffortLevel::Low, EffortLevel::High],
            ..Default::default()
        },
    );
    state.model_picker.p2.row_caps.insert(
        "nous::coder".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EffortLevel::Low, EffortLevel::High],
            ..Default::default()
        },
    );
    let win = cx.add_window(|w, cx| {
        Theme::dark().set_global(cx);
        w.activate_window();
        PickerHost {
            state,
            bounds: TriggerBounds::new(),
            sent: Vec::new(),
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let search = win
        .read_with(&vcx, |h, _| h.bounds.model_search_input().unwrap())
        .unwrap();
    vcx.update(|w, cx| {
        w.focus(&search.focus_handle(cx), cx);
        search.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "coder", Some(5..5), w, cx);
        });
    });
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    win.update(&mut vcx, |h, _, _| h.sent.clear()).unwrap();

    // Forwarded right/arrows before Enter and Shift+Enter must keep IME ownership.
    press_keys(
        &mut vcx,
        win,
        "right down enter right up left right shift-enter",
    );
    win.read_with(&vcx, |h, cx| {
        assert_eq!(search.read(cx).marked_range(), Some(0..5));
        assert_eq!(h.state.open_menu, ComposerMenu::Model);
        assert_eq!(h.state.model_id, "alpha");
        assert_eq!(h.state.model_picker.p2.open_submenu_key, None);
        assert!(
            !h.sent.iter().any(is_selection_or_menu_action),
            "unexpected actions: {:?}",
            h.sent
        );
    })
    .unwrap();

    // Prefix + marked range: Up/Home cannot escape mark either.
    vcx.update(|w, cx| {
        search.update(cx, |i, cx| {
            i.set_text("co", cx);
            i.replace_and_mark_text_in_range(None, "der", Some(3..3), w, cx);
        });
    });
    vcx.run_until_parked();
    win.update(&mut vcx, |h, _, _| h.sent.clear()).unwrap();
    press_keys(&mut vcx, win, "up home right down end enter");
    win.read_with(&vcx, |h, cx| {
        assert_eq!(search.read(cx).marked_range(), Some(2..5));
        assert_eq!(h.state.open_menu, ComposerMenu::Model);
        assert!(
            !h.sent.iter().any(is_selection_or_menu_action),
            "unexpected actions: {:?}",
            h.sent
        );
    })
    .unwrap();

    // Explicit cancel removes only the marked range, and fresh commit lets Enter select.
    vcx.update(|w, cx| {
        search.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "", Some(0..0), w, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| search.read(cx).text().to_owned()), "co");
    vcx.update(|w, cx| {
        search.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "der", Some(3..3), w, cx);
            i.replace_text_in_range(None, "der", w, cx);
        });
    });
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    press_keys(&mut vcx, win, "enter");
    win.read_with(&vcx, |h, cx| {
        assert_eq!(search.read(cx).marked_range(), None);
        assert_eq!(h.state.open_menu, ComposerMenu::None);
        assert!(
            h.sent.iter().any(|a| matches!(
                a,
                CA::SelectModelFrom { id, .. } if id == "coder"
            ) || matches!(a, CA::SelectActiveModel)),
            "expected selection action, got {:?}",
            h.sent
        );
    })
    .unwrap();
}
