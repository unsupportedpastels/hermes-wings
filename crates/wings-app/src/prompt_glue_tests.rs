use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_protocol::core::chat::Chat;

type Rx = UnboundedReceiver<Command>;

#[path = "inline_owner_tests.rs"]
mod inline_owner;
#[path = "prompt_edit_parity_tests.rs"]
mod parity_tests;

fn rows() -> Value {
    json!([
        {"role": "user", "text": "One", "row_id": 1},
        {"role": "assistant", "text": "First", "row_id": 2},
        {"role": "user", "text": "Two", "row_id": 3},
        {"role": "assistant", "text": "Second", "row_id": 4,
         "display_metadata": {"interrupted": true}},
    ])
}

fn chat(id: &str, rows: Value) -> Chat {
    Chat::snapshot(&json!({"session_id": id, "stored_session_id": id, "messages": rows}))
}

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext, Rx) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut tabs = vec![Tab::new(1), Tab::new(2)];
        tabs[0].chat = chat("sess-1", rows());
        tabs[1].chat = chat(
            "sess-2",
            json!([{"role": "user", "text": "Other", "row_id": 1}]),
        );
        client.tabs = tabs;
        cx.set_global(Pcg(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    show(win, &mut vcx, 0);
    (win, vcx, rx)
}

/// Brings tab `ix` to the front and draws a frame.
fn show(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, ix: usize) {
    win.update(vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = ix);
        ws.project_client_now(cx);
        sync(ws, w, cx);
    })
    .unwrap();
}

fn act(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, action: Ta) {
    win.update(vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(action, w, cx);
        sync(ws, w, cx);
    })
    .unwrap();
}

fn id(ws: &Ws, text: &str) -> String {
    let messages = &ws.workspace.transcript.messages;
    messages
        .iter()
        .find(|m| m.content == text)
        .unwrap()
        .id
        .clone()
}

fn prompt(win: WindowHandle<Ws>, vcx: &VisualTestContext, text: &str) -> String {
    win.read_with(vcx, |ws, _| id(ws, text)).unwrap()
}

fn type_in(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    win.update(vcx, |ws, _, cx| {
        ws.prompts.input.update(cx, |i, cx| i.set_text(text, cx));
        on_input(ws, &ComposerInputEvent::Changed(text.into()), cx);
    })
    .unwrap();
}

fn methods(rx: &mut Rx) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd {
            out.push((method, params));
        }
    }
    out
}

#[gpui::test]
fn a_click_opens_the_prompt_in_its_bubble_and_leaves_the_message_box_alone(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "my draft".into();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("my draft", cx));
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].draft = "my draft".into());
    })
    .unwrap();
    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::OpenPrompt(one.clone()));
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(slot(ws).unwrap().id, one);
        assert!(!slot(ws).unwrap().can_send, "nothing changed yet");
        assert!(ws.prompts.input.focus_handle(cx).is_focused(w));
        assert_eq!(ws.composer_input.read(cx).text(), "my draft");
    })
    .unwrap();
    type_in(win, &mut vcx, "One, but better");
    let _ = methods(&mut rx);
    act(win, &mut vcx, Ta::SendEdit);
    let sent = methods(&mut rx);
    let cut = sent.iter().find(|m| m.0 == "session.mutate").unwrap();
    assert_eq!(cut.1["payload"]["target_message_id"], 1);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(slot(ws).is_none());
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "my draft");
        assert_eq!(ws.workspace.transcript.messages.len(), 1);
    })
    .unwrap();
}

#[gpui::test]
fn a_change_survives_another_chat_a_new_reply_and_losing_the_focus(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open(cx);
    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::EditMessage(one.clone()));
    type_in(win, &mut vcx, "changed");
    show(win, &mut vcx, 1);
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_none()))
        .unwrap();
    show(win, &mut vcx, 0);
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), "changed");
        on_input(ws, &ComposerInputEvent::FocusChanged(false), cx);
        assert!(slot(ws).is_some());
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t"}}));
            chat.receive(&json!({"type": "message.delta", "payload": {"text": "News"}}));
        });
    })
    .unwrap();
    show(win, &mut vcx, 0);
    win.read_with(&vcx, |ws, _| {
        assert_eq!(slot(ws).unwrap().id, one);
        assert!(
            ws.workspace
                .transcript
                .messages
                .iter()
                .any(|m| m.content == "News")
        );
    })
    .unwrap();
    // Another prompt cannot take the place of an unsent change.
    let two = prompt(win, &vcx, "Two");
    act(win, &mut vcx, Ta::OpenPrompt(two.clone()));
    win.read_with(&vcx, |ws, _| assert_eq!(slot(ws).unwrap().id, one))
        .unwrap();
    act(win, &mut vcx, Ta::CancelEdit);
    act(win, &mut vcx, Ta::OpenPrompt(two.clone()));
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(slot(ws).unwrap().id, two);
        on_input(ws, &ComposerInputEvent::FocusChanged(false), cx);
        assert!(
            slot(ws).is_none(),
            "an unchanged editor closes when it is left"
        );
    })
    .unwrap();
}

#[gpui::test]
fn a_prompt_removed_elsewhere_returns_the_changed_words(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open(cx);
    let two = prompt(win, &vcx, "Two");
    act(win, &mut vcx, Ta::EditMessage(two));
    type_in(win, &mut vcx, "keep these words");
    win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.rows.truncate(2));
    })
    .unwrap();
    show(win, &mut vcx, 0);
    win.read_with(&vcx, |ws, cx| {
        assert!(slot(ws).is_none());
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "keep these words");
    })
    .unwrap();
}

/// A whole key press: buttons answer when the key comes up.
fn press(vcx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).expect("a key");
    vcx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    vcx.run_until_parked();
}

#[gpui::test]
fn restore_asks_first_and_never_runs_in_another_chat(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    let one = prompt(win, &vcx, "One");
    let _ = methods(&mut rx);
    let answer = |vcx: &mut VisualTestContext, yes| {
        win.update(vcx, |ws, _, cx| answer_restore(ws, yes, cx))
            .unwrap();
    };
    act(win, &mut vcx, Ta::RestorePrompt(one.clone()));
    assert!(methods(&mut rx).iter().all(|m| m.0 != "session.mutate"));
    vcx.run_until_parked();
    let size = win.update(&mut vcx, |_, w, _| w.viewport_size()).unwrap();
    let card = vcx
        .debug_bounds("confirm-dialog")
        .expect("the question is drawn");
    assert!(
        card.right() <= size.width && card.bottom() <= size.height,
        "{card:?}"
    );
    press(&mut vcx, "enter");
    assert!(methods(&mut rx).iter().all(|m| m.0 != "session.mutate"));
    win.read_with(&vcx, |ws, _| {
        assert!(ws.prompts.restore.is_none(), "Enter keeps the chat")
    })
    .unwrap();
    act(win, &mut vcx, Ta::RestorePrompt(one.clone()));
    answer(&mut vcx, false);
    act(win, &mut vcx, Ta::RestorePrompt(one.clone()));
    show(win, &mut vcx, 1);
    answer(&mut vcx, true);
    assert!(methods(&mut rx).iter().all(|m| m.0 != "session.mutate"));
    show(win, &mut vcx, 0);
    act(win, &mut vcx, Ta::RestorePrompt(one));
    vcx.run_until_parked();
    press(&mut vcx, "tab");
    press(&mut vcx, "enter");
    let sent = methods(&mut rx);
    let cuts: Vec<_> = sent.iter().filter(|m| m.0 == "session.mutate").collect();
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].1["operation"], "rewind");
}

#[gpui::test]
fn stops_and_branches_come_from_the_servers_data(cx: &mut TestAppContext) {
    use wings_protocol::core::SessionExtras;
    use wings_transcript::turn_facts::ReplyEnd;
    let (win, mut vcx, _rx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let end = ws.workspace.transcript.messages.last().unwrap().facts.end;
        assert_eq!(end, ReplyEnd::Stopped);
        cx.update_global::<Pcg, _>(|g, _| {
            let extras = SessionExtras {
                parent_session_id: Some("sess-2".into()),
                fork_after: Some(2),
                ..SessionExtras::default()
            };
            g.0.session_extras.insert("sess-1".into(), extras);
        });
        (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
        ws.project_client_now(cx);
        let marked: Vec<_> = ws.workspace.transcript.messages.iter().collect();
        let fork = marked[1].fork.as_ref().unwrap();
        assert_eq!((fork.parent_id.as_str(), fork.above), ("sess-2", false));
        assert!(
            marked
                .iter()
                .enumerate()
                .all(|(i, m)| i == 1 || m.fork.is_none())
        );
    })
    .unwrap();
}

#[gpui::test]
fn unpinning_shows_prompts_whole_and_lets_them_scroll_away(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open(cx);
    act(win, &mut vcx, Ta::TogglePromptPin);
    win.read_with(&vcx, |ws, _| {
        let facts = ws.workspace.transcript.messages[0].facts;
        assert!(facts.unpinned && facts.whole && facts.offer_pin);
    })
    .unwrap();
}

#[gpui::test]
fn a_heart_is_one_request_and_only_where_reactions_are_on(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    let reply = prompt(win, &vcx, "First");
    let _ = methods(&mut rx);
    let enable = |vcx: &mut VisualTestContext, on: bool| {
        win.update(vcx, |ws, _, _| {
            let messages = &mut ws.workspace.transcript.messages;
            messages.iter_mut().for_each(|m| m.reactions.enabled = on);
        })
        .unwrap();
    };
    enable(&mut vcx, false);
    act(win, &mut vcx, Ta::Heart(reply.clone()));
    assert!(methods(&mut rx).is_empty());
    enable(&mut vcx, true);
    act(win, &mut vcx, Ta::Heart(reply));
    let sent = methods(&mut rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1["emoji"], HEART);
}

#[gpui::test]
fn picked_files_join_the_edit_they_were_picked_for(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open(cx);
    let two = prompt(win, &vcx, "Two");
    act(win, &mut vcx, Ta::EditMessage(two));
    let (tx, rx) = async_channel::bounded::<Vec<std::path::PathBuf>>(1);
    win.update(&mut vcx, |ws, _, cx| {
        add_picked(ws, |_| Box::pin(async move { rx.recv().await.ok() }), cx);
    })
    .unwrap();
    // The chat changes while the picker is open.
    show(win, &mut vcx, 1);
    tx.try_send(vec!["/tmp/notes.txt".into()]).unwrap();
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_none()))
        .unwrap();
    show(win, &mut vcx, 0);
    win.read_with(&vcx, |ws, _| {
        let slot = slot(ws).expect("the edit is kept");
        assert_eq!(
            (slot.added.as_slice(), slot.can_send),
            (&["notes.txt".to_owned()][..], true)
        );
    })
    .unwrap();
}

#[test]
fn prompt_pin_preference_persists_across_restart() {
    crate::install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-prompt-pin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join(crate::prefs::PREFS_FILE_NAME);
    assert!(crate::prefs::is_allowed_shared_ui_pref_key(PINNED_KEY));
    for val in ["false", "true"] {
        let updates = [(PINNED_KEY.to_owned(), Some(val.to_owned()))]
            .into_iter()
            .collect();
        crate::prefs::schedule_shared_ui_prefs_update(&path, &updates).expect("schedule");
        crate::prefs::flush_pending_saves();
        let loaded = crate::prefs::load_shared_ui_prefs_from(&path);
        assert_eq!(loaded.get(PINNED_KEY).map(String::as_str), Some(val));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
#[gpui::test]
fn ime_dirty_edit_waits_for_commit_and_a_fresh_send(cx: &mut TestAppContext) {
    use gpui::{EntityInputHandler, MouseButton};
    let (win, mut vcx, mut rx) = open(cx);
    let one = prompt(win, &vcx, "One");
    let send: &str = format!("focus-target-msg-0-{one}-edit-send").leak();
    act(win, &mut vcx, Ta::EditMessage(one));
    win.update(&mut vcx, |ws, w, cx| {
        ws.prompts.input.update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..3), "revision", w, cx);
            i.replace_and_mark_text_in_range(None, "東京", None, w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = methods(&mut rx);
    let at = vcx.debug_bounds(send).unwrap().center();
    vcx.simulate_keystrokes("enter shift-enter secondary-enter alt-enter escape");
    vcx.simulate_click(at, Default::default());
    act(win, &mut vcx, Ta::SendEdit);
    assert!(methods(&mut rx).is_empty());
    vcx.simulate_mouse_down(at, MouseButton::Left, Default::default());
    win.update(&mut vcx, |ws, w, cx| {
        let p = &ws.prompts;
        assert_eq!(p.edits[&p.shown.unwrap()].text, "revision");
        assert!(p.input.focus_handle(cx).is_focused(w));
        p.input.update(cx, |i, cx| {
            assert_eq!(i.text(), "revision東京");
            assert_eq!(i.marked_range(), Some(8..14));
            i.replace_text_in_range(None, "東京", w, cx);
        });
    })
    .unwrap();
    assert_eq!(vcx.debug_bounds(send).unwrap().center(), at);
    vcx.simulate_mouse_up(at, MouseButton::Left, Default::default());
    vcx.run_until_parked();
    assert!(methods(&mut rx).is_empty());
    let at = vcx.debug_bounds(send).unwrap().center();
    vcx.simulate_click(at, Default::default());
    let sent = methods(&mut rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "session.mutate");
    assert_eq!(sent[0].1["payload"]["target_message_id"], 1);
    win.read_with(&vcx, |ws, _| {
        assert!(slot(ws).is_none());
        assert_eq!(ws.workspace.transcript.messages[0].content, "revision東京");
    })
    .unwrap();
}
