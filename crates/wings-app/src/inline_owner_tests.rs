//! Keep the painted editor, the pending edit and the eventual resend on one owner.
use super::*;
use gpui::{ElementInputHandler, EntityInputHandler, MouseButton::Left, PlatformInputHandler};
use wings_protocol::api::Event;

struct Editors {
    win: WindowHandle<Ws>,
    v: VisualTestContext,
    rx: Rx,
    row: String,
    send: &'static str,
}

impl Editors {
    fn new(cx: &mut TestAppContext) -> Self {
        let (win, mut v, mut rx) = open(cx);
        // Deliberately collide both the projected key and the durable rewind target.
        win.update(&mut v, |_, w, cx| {
            w.activate_window();
            let tabs = &mut cx.global_mut::<Pcg>().0.tabs;
            tabs[1].chat = chat("sess-2", rows());
            tabs[1].chat.rows[0].key = tabs[0].chat.rows[0].key;
        })
        .unwrap();
        let row = prompt(win, &v, "One");
        let send = format!("focus-target-msg-0-{row}-edit-send").leak();
        v.run_until_parked();
        let _ = methods(&mut rx);
        Self {
            win,
            v,
            rx,
            row,
            send,
        }
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
        self.win.update(&mut self.v, f).unwrap()
    }

    fn switch(&mut self, ix: usize) {
        show(self.win, &mut self.v, ix);
        self.v.run_until_parked();
    }

    fn begin(&mut self, text: &str) {
        act(self.win, &mut self.v, Ta::EditMessage(self.row.clone()));
        self.replace(text);
    }

    fn replace(&mut self, text: &str) {
        self.update(|ws, w, cx| {
            ws.prompts.input.update(cx, |i, cx| {
                assert!(i.focus_handle(cx).is_focused(w));
                i.select_all();
                i.replace_text_in_range(None, text, w, cx);
            })
        });
        self.v.run_until_parked();
    }

    fn adapter(&mut self) -> PlatformInputHandler {
        self.update(|ws, w, cx| {
            PlatformInputHandler::new(
                w.to_async(cx),
                Box::new(ElementInputHandler::new(
                    Default::default(),
                    ws.prompts.input.clone(),
                )),
            )
        })
    }

    fn check(&mut self, ix: usize, text: &str) {
        self.v.run_until_parked();
        let calls = methods(&mut self.rx);
        assert!(
            calls.iter().all(|(m, _)| m == "session.control.read"),
            "{calls:?}"
        );
        self.update(|ws, _, cx| {
            let view = cx.global::<Pcg>().0.tabs[ix].view_id;
            let p = &ws.prompts;
            assert_eq!(p.shown, Some(view));
            assert_eq!(p.edits[&view].text, text, "stored");
            assert_eq!(p.input.read(cx).text(), text, "visible");
            assert_eq!(p.input.read(cx).marked_range(), None);
        });
    }

    fn sent(&mut self, ix: usize, text: &str) {
        let session = if ix == 0 { "sess-1" } else { "sess-2" };
        self.v.run_until_parked();
        let Command::Rpc { id, method, params } = self.rx.try_recv().unwrap() else {
            panic!("missing rewind")
        };
        assert_eq!(method, "session.mutate");
        assert_eq!(params["operation"], "rewind");
        assert_eq!(params["profile"], "default");
        assert_eq!(params["session_id"], session);
        assert_eq!(params["payload"], json!({"target_message_id":1}));
        assert!(methods(&mut self.rx).is_empty());
        self.update(|ws, _, cx| {
            assert!(slot(ws).is_none());
            assert_eq!(ws.workspace.transcript.messages[0].content, text);
            let client = &mut cx.global_mut::<Pcg>().0;
            assert_eq!(client.tabs[ix].chat.rows[0].text, text);
            assert_eq!(client.tabs[1 - ix].chat.rows[0].text, "One");
            client.event(Event::Result {
                id,
                result: Ok(json!({"session_id":session,"operation":"rewind","revision":1})),
            });
        });
        let sent = methods(&mut self.rx);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "prompt.submit");
        assert_eq!(sent[0].1["profile"], "default");
        assert_eq!(sent[0].1["session_id"], session);
        assert_eq!(sent[0].1["text"], text);
    }
}

#[gpui::test]
fn equal_text_does_not_import_the_other_chats_undo_or_redo(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("A prior");
    e.replace("same");
    e.switch(1);
    e.begin("B prior");
    e.replace("same");
    e.switch(1);
    e.v.simulate_keystrokes("secondary-z");
    e.check(1, "B prior");
    e.v.simulate_keystrokes("secondary-shift-z");
    e.check(1, "same");
    for key in ["secondary-z", "secondary-shift-z"] {
        if key == "secondary-shift-z" {
            e.switch(1);
            e.update(|ws, w, cx| w.focus(&ws.prompts.input.focus_handle(cx), cx));
            e.replace("B future");
            e.v.simulate_keystrokes("secondary-z");
            e.check(1, "same");
        }
        e.switch(0);
        e.update(|ws, w, cx| w.focus(&ws.prompts.input.focus_handle(cx), cx));
        e.v.run_until_parked();
        e.v.simulate_keystrokes(key);
        e.check(0, "same");
    }
}

#[gpui::test]
fn departed_adapter_cannot_replace_an_equal_edit_or_its_return(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("same");
    let mut old = e.adapter();
    old.replace_and_mark_text_in_range(Some(0..1), "仮", None);
    e.switch(1);
    e.begin("same");
    old.paste(gpui::ClipboardItem::from(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        vec![1],
    )));
    e.update(|ws, _, _| assert!(slot(ws).unwrap().added.is_empty()));
    old.replace_text_in_range(Some(0..1), "日本");
    e.check(1, "same");
    e.switch(0);
    old.replace_text_in_range(None, "late");
    e.check(0, "same");
    e.switch(1);
    let at = e.v.debug_bounds(e.send).unwrap().center();
    e.v.simulate_click(at, Default::default());
    e.sent(1, "same");
}

#[gpui::test]
fn commit_then_new_mark_and_switch_in_one_update_only_saves_the_commit(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("same");
    e.switch(1);
    e.begin("same");
    e.update(|ws, w, cx| {
        ws.prompts.input.update(cx, |i, cx| {
            i.replace_text_in_range(None, "日本", w, cx);
            i.replace_and_mark_text_in_range(None, "仮", None, w, cx);
        });
        cx.global_mut::<Pcg>().0.selected = 0;
        ws.project_client_now(cx);
        sync(ws, w, cx);
    });
    e.check(0, "same");
    e.switch(1);
    e.check(1, "same日本");
}

#[gpui::test]
fn send_press_belongs_to_one_mount_even_with_same_row_and_draft(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("same");
    e.switch(1);
    e.begin("same");
    let at = e.v.debug_bounds(e.send).unwrap().center();
    for path in [&[0][..], &[1, 0]] {
        e.v.simulate_mouse_down(at, Left, Default::default());
        for &ix in path {
            e.switch(ix);
        }
        assert_eq!(e.v.debug_bounds(e.send).unwrap().center(), at);
        e.v.simulate_mouse_up(at, Left, Default::default());
        e.check(0, "same");
    }
    e.v.simulate_mouse_down(at, Left, Default::default());
    e.switch(0);
    e.v.simulate_mouse_up(at, Left, Default::default());
    e.sent(0, "same");
}

#[gpui::test]
fn cancel_and_reopen_retires_input_and_send_without_a_blank_frame(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("first");
    let mut old = e.adapter();
    let at = e.v.debug_bounds(e.send).unwrap().center();
    e.v.simulate_mouse_down(at, Left, Default::default());
    let row = e.row.clone();
    e.update(|ws, w, cx| {
        ws.handle_transcript_action_in(Ta::CancelEdit, w, cx);
        ws.handle_transcript_action_in(Ta::EditMessage(row), w, cx);
        sync(ws, w, cx);
        ws.prompts.input.update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..3), "second", w, cx)
        });
    });
    e.v.run_until_parked();
    assert_eq!(e.v.debug_bounds(e.send).unwrap().center(), at);
    e.v.simulate_mouse_up(at, Left, Default::default());
    old.replace_text_in_range(None, "late");
    e.check(0, "second");
    e.v.simulate_click(at, Default::default());
    e.sent(0, "second");
}

#[gpui::test]
fn generation_change_cannot_reuse_edit_from_a_matching_view(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("prior connection");
    let mut old = e.adapter();
    e.update(|ws, _, _| ws.live.connection_generation += 1);
    e.switch(0);
    e.update(|ws, _, cx| {
        assert!(slot(ws).is_none());
        assert!(cx.global::<Pcg>().0.tabs[0].draft.is_empty());
    });
    e.begin("new");
    old.replace_text_in_range(None, "late");
    e.check(0, "new");
    e.v.simulate_keystrokes("enter");
    e.sent(0, "new");
}

#[gpui::test]
fn retained_release_cannot_dispatch_into_an_unpainted_editor(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("same");
    e.switch(1);
    e.begin("same");
    let at = e.v.debug_bounds(e.send).unwrap().center();
    for synced in [false, true] {
        e.v.simulate_mouse_down(at, Left, Default::default());
        let ws = e.win.entity(&e.v).unwrap();
        // Deliver before GPUI can repaint, even when sync has already remounted the input.
        e.v.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                cx.global_mut::<Pcg>().0.selected = 0;
                ws.project_client_now(cx);
                if synced {
                    sync(ws, w, cx);
                }
            });
            w.dispatch_event(
                gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                    position: at,
                    button: Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        });
        e.check(0, "same");
        e.switch(1);
    }
    e.v.simulate_click(at, Default::default());
    e.sent(1, "same");
}

#[gpui::test]
fn same_owner_keeps_selection_preedit_history_and_pane_reuse(cx: &mut TestAppContext) {
    use crate::workspace::workspace_panes::take_pane_render_counts;
    let mut e = Editors::new(cx);
    e.begin("draft");
    let mut input = e.adapter();
    let updates = Rc::new(std::cell::Cell::new(0));
    let count = Rc::clone(&updates);
    let _sub = e.update(|_, _, cx| cx.observe_self(move |_, _| count.set(count.get() + 1)));
    let _ = take_pane_render_counts();
    for ch in ["1", "2", "3"] {
        input.replace_text_in_range(None, ch);
        e.v.run_until_parked();
    }
    let typed = take_pane_render_counts();
    assert_eq!(
        updates.get(),
        0,
        "the sendable edit did not change the surrounding UI"
    );
    e.v.simulate_keystrokes("left shift-left");
    let _ = take_pane_render_counts();
    for mark in ["に", "日本", "日本語"] {
        input.replace_and_mark_text_in_range(None, mark, None);
        e.v.run_until_parked();
    }
    let marked = take_pane_render_counts();
    for _ in 0..3 {
        e.update(sync);
        e.v.run_until_parked();
    }
    assert_eq!(take_pane_render_counts(), Default::default());
    e.switch(0);
    e.update(|ws, w, cx| {
        let i = ws.prompts.input.read(cx);
        assert!(i.focus_handle(cx).is_focused(w));
        assert_eq!(i.text(), "draft1日本語3");
        assert_eq!(i.marked_range(), Some(6..15));
        assert_eq!(i.selected_range(), 15..15);
        assert_eq!(ws.prompts.edits[&1].text, "draft123");
    });
    e.v.simulate_keystrokes("enter secondary-enter");
    input.replace_text_in_range(None, "日本語");
    e.check(0, "draft1日本語3");
    e.v.simulate_keystrokes("secondary-z");
    e.check(0, "draft123");
    e.v.simulate_keystrokes("secondary-shift-z");
    e.check(0, "draft1日本語3");
    e.v.simulate_keystrokes("enter");
    e.sent(0, "draft1日本語3");
    // The edited bubble itself is in the transcript. No extra pane builds per change.
    for counts in [typed, marked] {
        assert_eq!((counts.sidebar, counts.overview), (0, 0));
        assert!(counts.transcript <= 3, "{counts:?}");
    }
}

#[gpui::test]
fn delayed_pick_cannot_join_a_reopened_edit_of_the_same_row(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("same");
    let (tx, rx) = async_channel::bounded(1);
    e.update(|ws, _, cx| add_picked(ws, |_| Box::pin(async move { rx.recv().await.ok() }), cx));
    act(e.win, &mut e.v, Ta::CancelEdit);
    e.begin("same");
    tx.try_send(vec!["retired.txt".into()]).unwrap();
    e.check(0, "same");
    e.update(|ws, _, _| assert_eq!(slot(ws).unwrap().added, Vec::<String>::new()));
}

#[gpui::test]
fn clean_swap_retires_the_previous_prompt_within_a_chat(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("One");
    let mut old = e.adapter();
    let second = prompt(e.win, &e.v, "Two");
    act(e.win, &mut e.v, Ta::EditMessage(second));
    old.replace_text_in_range(None, "late");
    e.check(0, "Two");
}

#[gpui::test]
fn replaced_binding_cannot_accept_a_pending_send(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("old");
    let at = e.v.debug_bounds(e.send).unwrap().center();
    e.v.simulate_mouse_down(at, Left, Default::default());
    let mut old = e.adapter();
    e.update(|_, _, cx| cx.global_mut::<Pcg>().0.tabs[0].binding += 1);
    e.v.simulate_mouse_up(at, Left, Default::default());
    assert!(methods(&mut e.rx).is_empty());
    e.switch(0);
    old.replace_text_in_range(None, "late");
    e.check(0, "old");
    e.begin("new");
    e.v.simulate_click(at, Default::default());
    e.sent(0, "new");
}

#[gpui::test]
fn commit_before_a_different_prompt_opens_protects_the_dirty_edit(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("One");
    let second = prompt(e.win, &e.v, "Two");
    e.update(|ws, w, cx| {
        ws.prompts
            .input
            .update(cx, |i, cx| i.replace_text_in_range(None, "!", w, cx));
        ws.handle_transcript_action_in(Ta::EditMessage(second), w, cx);
    });
    e.check(0, "One!");
}

#[gpui::test]
fn refreshing_the_same_chat_does_not_discard_its_edit(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("not sent");
    let mut old = e.adapter();
    e.update(|_, _, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        let prior = client.tabs[0].binding;
        client.refresh_chat();
        assert_ne!(client.tabs[0].binding, prior);
    });
    let Command::Rpc { id, method, params } = e.rx.try_recv().unwrap() else {
        panic!("missing resume")
    };
    assert_eq!(method, "session.resume");
    assert_eq!(params["session_id"], "sess-1");
    assert!(methods(&mut e.rx).is_empty());
    e.switch(0);
    e.check(0, "not sent");
    old.replace_text_in_range(None, "late");
    e.check(0, "not sent");
    let mut during = e.adapter();
    e.update(|_, _, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.event(Event::Result {
            id,
            result: Ok(
                json!({"session_id":"new-runtime","stored_session_id":"sess-1","messages":rows()}),
            ),
        });
        assert_eq!(client.tabs[0].chat.id, "new-runtime");
    });
    let readbacks = methods(&mut e.rx);
    assert!(
        !readbacks
            .iter()
            .any(|(m, _)| matches!(m.as_str(), "session.mutate" | "prompt.submit"))
    );
    e.switch(0);
    e.check(0, "not sent");
    during.replace_text_in_range(None, "late again");
    e.check(0, "not sent");
}

#[gpui::test]
fn pinned_edit_sends_and_projects_on_the_displayed_chat_only(cx: &mut TestAppContext) {
    let mut e = Editors::new(cx);
    e.begin("this chat");
    let at = e.v.debug_bounds(e.send).unwrap().center();
    e.update(|ws, _, cx| {
        ws.live.multi_window_pinned = true;
        cx.global_mut::<Pcg>().0.selected = 1;
    });
    e.v.simulate_click(at, Default::default());
    e.sent(0, "this chat");
    e.update(|_, _, cx| assert_eq!(cx.global::<Pcg>().0.selected, 1));
}
