//! Tests for the single-line [`ComposerInput`] backing the inline subagent steer field.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AppContext, ClipboardItem, Context, Entity, EntityInputHandler, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, Keystroke, Modifiers, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use wings_protocol::core::subagents::{
    SubagentControlFeedback, SubagentControlKind, SubagentControlStatus, SubagentProgress,
    SubagentStatus,
};
use wings_ui::Theme;

use crate::input::ComposerInput;
use crate::input_keys::{KeyCommand, resolve_key_command_for};
use crate::menus::TriggerBounds;
use crate::model::{ComposerAction, ComposerState};
use crate::status_stack_subagents_model::SubagentAction;
use crate::view::render_composer_with_bounds;

fn live_subagent(id: &str) -> SubagentProgress {
    SubagentProgress {
        id: id.into(),
        parent_id: None,
        goal: format!("goal {id}"),
        session_id: Some(format!("sess-{id}")),
        delegation_id: None,
        model: None,
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1_000,
        updated_at_ms: 1_000,
        duration_ms: None,
        summary: None,
        current_tool: Some("terminal".into()),
        stream: Vec::new(),
    }
}

struct SteerHost {
    state: ComposerState,
    bounds: TriggerBounds,
    input: Entity<ComposerInput>,
    actions: Rc<RefCell<Vec<ComposerAction>>>,
    leaked_keys: Rc<RefCell<Vec<String>>>,
}

impl Render for SteerHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::dark();
        let actions = Rc::clone(&self.actions);
        let entity = cx.entity().downgrade();
        let on_action = move |action: ComposerAction, _w: &mut Window, cx: &mut gpui::App| {
            actions.borrow_mut().push(action.clone());
            let _ = entity.update(cx, |host, cx| {
                if host.state.apply_action(action) {
                    cx.notify();
                }
            });
        };
        let leaked = Rc::clone(&self.leaked_keys);
        let composer = render_composer_with_bounds(
            &self.state,
            Some(self.input.clone().into_any_element()),
            &self.bounds,
            &theme,
            on_action,
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .on_key_down(move |ev: &KeyDownEvent, _, _| {
                leaked.borrow_mut().push(ev.keystroke.key.clone());
            })
            .child(composer)
    }
}

type SharedLog<T> = Rc<RefCell<Vec<T>>>;

fn open_host(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<SteerHost>,
    VisualTestContext,
    SharedLog<ComposerAction>,
    SharedLog<String>,
) {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let leaked = Rc::new(RefCell::new(Vec::new()));
    let a = Rc::clone(&actions);
    let l = Rc::clone(&leaked);
    let win = cx.open_window(size(px(900.0), px(640.0)), move |_w, cx| {
        let mut state = ComposerState {
            show_status_grip: true,
            status_drawer_open: true,
            ..ComposerState::default()
        };
        state.subagents.has_runtime = true;
        state.subagents.expanded = true;
        state.subagents.live = vec![live_subagent("sa-1"), live_subagent("sa-2")];
        state.subagents.selected_id = Some("sa-1".into());
        SteerHost {
            state,
            bounds: TriggerBounds::default(),
            input: cx.new(|cx| ComposerInput::new("Ask", false, cx)),
            actions: a,
            leaked_keys: l,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (win, vcx, actions, leaked)
}

fn send_key(win: gpui::WindowHandle<SteerHost>, vcx: &mut VisualTestContext, ks: Keystroke) {
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

fn key(k: &str, m: Modifiers) -> Keystroke {
    Keystroke {
        modifiers: m,
        key: k.into(),
        key_char: None,
    }
}

#[gpui::test]
fn steer_input_shares_composer_editing_keys_clipboard_and_ime(cx: &mut TestAppContext) {
    let (win, mut vcx, actions, leaked) = open_host(cx);
    let steer = win
        .read_with(&vcx, |h, _| {
            h.bounds
                .steer_input()
                .expect("steer input attached via ViewportStatusTray + TriggerBounds")
        })
        .unwrap();

    // Focus the steer input and type.
    win.update(&mut vcx, |_, w, cx| {
        w.focus(&steer.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |h, w, cx| {
        assert!(h.bounds.steer_input_focused(w, cx));
        assert!(steer.focus_handle(cx).is_focused(w));
    })
    .unwrap();

    vcx.simulate_input("alpha beta gamma");
    vcx.run_until_parked();
    let read_text = |vcx: &VisualTestContext| vcx.read(|cx| steer.read(cx).text().to_owned());
    let read_draft = |vcx: &VisualTestContext, id: &str| {
        win.read_with(vcx, |h, _| {
            h.state
                .subagents
                .drafts
                .get(id)
                .cloned()
                .unwrap_or_default()
        })
        .unwrap()
    };
    assert_eq!(read_text(&vcx), "alpha beta gamma");
    assert_eq!(read_draft(&vcx, "sa-1"), "alpha beta gamma");

    let cmd = Modifiers::command();
    let alt = Modifiers::alt();
    let none = Modifiers::none();
    let shift = Modifiers::shift();

    // Option+Left moves by word, Alt+Backspace deletes previous word.
    send_key(win, &mut vcx, key("left", alt));
    send_key(win, &mut vcx, key("backspace", alt));
    assert_eq!(read_text(&vcx), "alpha gamma");
    assert_eq!(read_draft(&vcx, "sa-1"), "alpha gamma");

    // Cmd+Left jumps to line start; Cmd+Right jumps to line end.
    send_key(win, &mut vcx, key("left", cmd));
    vcx.simulate_input("start ");
    vcx.run_until_parked();
    assert_eq!(read_text(&vcx), "start alpha gamma");
    send_key(win, &mut vcx, key("right", cmd));
    vcx.simulate_input(" end");
    vcx.run_until_parked();
    assert_eq!(read_text(&vcx), "start alpha gamma end");

    // Cmd+A selects all; Cmd+C copies; Cmd+X cuts; Cmd+V pastes.
    send_key(win, &mut vcx, key("a", cmd));
    vcx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
    send_key(win, &mut vcx, key("c", cmd));
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("start alpha gamma end")
    );
    send_key(win, &mut vcx, key("x", cmd));
    assert_eq!(read_text(&vcx), "");
    assert_eq!(read_draft(&vcx, "sa-1"), "");
    send_key(win, &mut vcx, key("v", cmd));
    assert_eq!(read_text(&vcx), "start alpha gamma end");

    // Undo / redo (Cmd+Z / Cmd+Shift+Z).
    send_key(win, &mut vcx, key("z", cmd));
    assert_eq!(read_text(&vcx), "");
    send_key(win, &mut vcx, key("z", Modifiers { shift: true, ..cmd }));
    assert_eq!(read_text(&vcx), "start alpha gamma end");

    // Cmd+Backspace clears line; word/line Shift selection + Delete removes selection.
    send_key(win, &mut vcx, key("backspace", cmd));
    assert_eq!(read_text(&vcx), "");
    vcx.simulate_input("one two");
    vcx.run_until_parked();
    send_key(win, &mut vcx, key("left", Modifiers { shift: true, ..alt }));
    send_key(win, &mut vcx, key("delete", none));
    assert_eq!(read_text(&vcx), "one ");

    // IME composition: mark text, Escape unmarks without blurring, commit updates draft.
    win.update(&mut vcx, |_, w, cx| {
        steer.update(cx, |inp, cx| {
            inp.replace_and_mark_text_in_range(None, "ni", None, w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.read(|cx| steer.read(cx).marked_range().is_some()));
    // External draft change must not clobber active IME composition on the same subagent.
    win.update(&mut vcx, |h, _, cx| {
        h.state
            .subagents
            .drafts
            .insert("sa-1".into(), "stale".into());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    assert_eq!(read_text(&vcx), "one ni");
    leaked.borrow_mut().clear();
    send_key(win, &mut vcx, key("escape", none));
    assert!(vcx.read(|cx| steer.read(cx).marked_range().is_none()));
    assert!(vcx.update(|w, cx| steer.focus_handle(cx).is_focused(w)));
    assert!(leaked.borrow().is_empty());

    win.update(&mut vcx, |_, w, cx| {
        steer.update(cx, |inp, cx| {
            inp.replace_and_mark_text_in_range(None, "hao", None, w, cx);
            inp.replace_text_in_range(None, "好", w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(read_text(&vcx), "one ni好");
    assert_eq!(read_draft(&vcx, "sa-1"), "one ni好");

    // Plain Enter emits SubagentAction::Steer; blank text does not.
    actions.borrow_mut().clear();
    send_key(win, &mut vcx, key("enter", none));
    assert!(
        actions
            .borrow()
            .contains(&ComposerAction::Subagent(SubagentAction::Steer(
                "sa-1".into()
            )))
    );

    // Switching subagent swaps the input text cleanly.
    win.update(&mut vcx, |h, _, cx| {
        h.state
            .subagents
            .drafts
            .insert("sa-2".into(), "second".into());
        h.state.subagents.selected_id = Some("sa-2".into());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    assert_eq!(read_text(&vcx), "second");

    // Plain Escape when not composing blurs without leaking to parent.
    leaked.borrow_mut().clear();
    send_key(win, &mut vcx, key("escape", none));
    assert!(vcx.update(|w, cx| !steer.focus_handle(cx).is_focused(w)));
    assert!(leaked.borrow().is_empty());

    // Shift+Enter in single-line mode still submits (no newline inserted).
    win.update(&mut vcx, |_, w, cx| {
        w.focus(&steer.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    actions.borrow_mut().clear();
    send_key(win, &mut vcx, key("enter", shift));
    assert!(
        actions
            .borrow()
            .contains(&ComposerAction::Subagent(SubagentAction::Steer(
                "sa-2".into()
            )))
    );
}

#[gpui::test]
fn steer_input_pending_blocks_edits_and_escape_blurs_without_leak(cx: &mut TestAppContext) {
    let (win, mut vcx, actions, leaked) = open_host(cx);
    let steer = win
        .read_with(&vcx, |h, _| h.bounds.steer_input().unwrap())
        .unwrap();
    win.update(&mut vcx, |h, w, cx| {
        h.state
            .subagents
            .drafts
            .insert("sa-1".into(), "keep".into());
        h.state.subagents.feedback.insert(
            "sa-1".into(),
            SubagentControlFeedback {
                kind: SubagentControlKind::Steer,
                status: SubagentControlStatus::Pending,
                pending: true,
                failed: false,
                detail: None,
            },
        );
        w.focus(&steer.focus_handle(cx), cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();

    actions.borrow_mut().clear();
    leaked.borrow_mut().clear();
    for ks in [
        key("backspace", Modifiers::none()),
        key("enter", Modifiers::none()),
        key("w", Modifiers::control()),
        key("u", Modifiers::control()),
        key("v", Modifiers::command()),
    ] {
        send_key(win, &mut vcx, ks);
    }
    assert!(actions.borrow().is_empty());
    assert!(leaked.borrow().is_empty());
    assert_eq!(
        win.read_with(&vcx, |h, _| h.state.subagents.drafts.get("sa-1").cloned())
            .unwrap()
            .as_deref(),
        Some("keep")
    );

    // Tab propagates while pending; plain Escape blurs and is consumed.
    send_key(win, &mut vcx, key("tab", Modifiers::none()));
    assert_eq!(leaked.borrow().as_slice(), &["tab"]);
    leaked.borrow_mut().clear();
    send_key(win, &mut vcx, key("escape", Modifiers::none()));
    assert!(vcx.update(|w, cx| !steer.focus_handle(cx).is_focused(w)));
    assert!(leaked.borrow().is_empty());
}

#[test]
fn shared_single_line_keymap_covers_macos_ctrl_a_e_and_cmd_a() {
    let ctrl = Modifiers::control();
    let cmd = Modifiers::command();
    let alt = Modifiers::alt();
    assert_eq!(
        resolve_key_command_for(&key("a", ctrl), true, true),
        Some(KeyCommand::MoveHome {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("e", ctrl), true, true),
        Some(KeyCommand::MoveEnd {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("a", cmd), true, true),
        Some(KeyCommand::SelectAll)
    );
    assert_eq!(
        resolve_key_command_for(&key("a", ctrl), true, false),
        Some(KeyCommand::SelectAll)
    );
    assert_eq!(
        resolve_key_command_for(&key("w", ctrl), true, true),
        Some(KeyCommand::DeleteBackward {
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("u", ctrl), true, true),
        Some(KeyCommand::DeleteBackward {
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("k", ctrl), true, true),
        Some(KeyCommand::DeleteForward {
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("left", alt), true, true),
        Some(KeyCommand::MoveLeft {
            shift: false,
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&key("right", cmd), true, true),
        Some(KeyCommand::MoveRight {
            shift: false,
            word: false,
            line: true,
        })
    );
}
