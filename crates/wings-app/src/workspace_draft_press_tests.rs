//! The pointer callback runs immediately; input events wait for the outer update.
use super::*;
use wings_protocol::core::queue::{BusyInputMode, QueuedPrompt};

#[path = "workspace_draft_ownership_tests.rs"]
mod ownership;

const QUEUE: &str = "portal-composer-queue";
const STEER: &str = "portal-composer-steer";
const SAVE: &str = "composer-queue-edit-save";
const CANCEL: &str = "composer-queue-edit-cancel";
const FULL: &str = "same日本";

fn busy(cx: &mut TestAppContext, editing: bool) -> Chat {
    let mut chat = Chat::new(cx, true);
    chat.commit(if editing { "prior" } else { "same" });
    chat.update(|ws, _, cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        tab.busy_input_mode = Some(BusyInputMode::Queue);
        tab.chat.generation = 4;
        if editing {
            tab.queue.entries.push(QueuedPrompt {
                id: "q1".into(),
                text: "same".into(),
                ..Default::default()
            });
            ws.handle_composer_action(ComposerAction::EditQueuedMessage("q1".into()), cx);
        }
    });
    chat.repaint();
    chat.quiet();
    chat
}

fn check_draft(chat: &Chat, text: &str, queued: &[&str], editing: bool) {
    chat.read(|ws, cx| {
        let c = &cx.global::<Pcg>().0;
        let tab = &c.tabs[c.selected];
        let q = &tab.queue;
        let input = ws.composer_input.read(cx);
        assert_eq!(
            q.entries
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>(),
            queued
        );
        assert_eq!(q.editing.is_some(), editing);
        assert_eq!(ws.workspace.composer.queue_ui.editing_id.is_some(), editing);
        assert_eq!(input.marked_range(), None);
        assert_eq!(input.text(), text);
        assert_eq!(ws.workspace.composer.text, text);
        assert_eq!(tab.draft, text);
        let (_, view, mirror) = ws.live_draft.as_ref().unwrap();
        assert_eq!(*view, tab.view_id);
        assert_eq!(mirror, text);
        let key = tab_draft_key(tab).unwrap();
        let saved = cx.global::<DraftStoreGlobal>().store.get(&key);
        let persisted = if editing { "prior" } else { text };
        assert_eq!(saved, (!persisted.is_empty()).then_some(persisted));
    });
    assert_pending_clear(chat);
}

fn commit_suffix(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>) {
    ws.composer_input.update(cx, |i, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
        assert_eq!(i.text(), FULL);
        assert_eq!(i.marked_range(), None);
    });
    assert_eq!(ws.workspace.composer.text, "same");
}

fn release_during_commit(chat: &mut Chat, selector: &'static str) {
    let at = chat.down(selector);
    chat.vcx.update(|w, cx| {
        w.root::<Ws>()
            .flatten()
            .unwrap()
            .update(cx, |ws, cx| commit_suffix(ws, w, cx));
        dispatch_left_up(w, at, cx);
    });
    chat.vcx.run_until_parked();
    chat.focused();
}

fn fresh(chat: &mut Chat, selector: &'static str) {
    let at = chat.down(selector);
    chat.repaint();
    chat.release(selector, at);
}

#[gpui::test]
fn queue_waits_for_commit_and_undo_keeps_the_prefix(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    release_during_commit(&mut chat, QUEUE);
    chat.quiet();
    check_draft(&chat, FULL, &[], false);
    chat.vcx.simulate_keystrokes("secondary-z");
    chat.check("same", "same", false);
    chat.commit("世界");
    fresh(&mut chat, QUEUE);
    chat.pause();
    chat.repaint();
    check_draft(&chat, "", &["same世界"], false);
    chat.quiet();
}

// Hydrate B before measuring gestures so its first activation doesn't mix a
// delayed control read into the command count for the held button or receipt.
fn other_chat(chat: &mut Chat, text: &str) -> String {
    let (_, b) = chat.other(text);
    chat.update(|_, _, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.hydrate_session_control(client.tabs[1].view_id);
    });
    let Command::Rpc { method, params, .. } = chat.rx.try_recv().unwrap() else {
        panic!("expected control read")
    };
    assert_eq!(method, "session.control.read");
    assert_eq!(params, json!({"session_id":"sess-2", "profile":"default"}));
    chat.quiet();
    b
}

#[gpui::test]
fn steer_waits_for_commit_then_targets_the_original_turn(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    let b = other_chat(&mut chat, "other");
    release_during_commit(&mut chat, STEER);
    chat.quiet();
    chat.check(FULL, FULL, false);
    fresh(&mut chat, STEER);
    let Command::Rpc { id, method, params } = chat.rx.try_recv().unwrap() else {
        panic!("expected steer")
    };
    assert_eq!(method, "session.steer");
    assert_eq!(
        params,
        json!({"session_id":"sess-1", "profile":"default", "text":FULL, "execution_generation":4})
    );
    chat.quiet();
    chat.check("", "", false);
    chat.action(ShellAction::SelectTab(b));
    assert_eq!(chat.requests(), []);
    chat.commit("!");
    chat.answer(
        id,
        json!({"session_id":"sess-1", "status":"queued", "submission_id":"accepted"}),
    );
    chat.pause();
    chat.check("other!", "other!", false);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 1);
        assert!(c.tabs[0].draft.is_empty());
        assert_eq!(
            c.tabs[0]
                .chat
                .rows
                .iter()
                .filter(|r| r.text == FULL)
                .count(),
            1
        );
    });
    chat.quiet();
}

#[gpui::test]
fn save_waits_for_commit_and_restores_only_the_prior_draft(cx: &mut TestAppContext) {
    let mut chat = busy(cx, true);
    release_during_commit(&mut chat, SAVE);
    chat.quiet();
    check_draft(&chat, FULL, &["same"], true);
    fresh(&mut chat, SAVE);
    chat.pause();
    chat.repaint();
    check_draft(&chat, "prior", &[FULL], false);
    chat.quiet();
}

#[gpui::test]
fn cancel_during_commit_does_not_replay_the_abandoned_edit(cx: &mut TestAppContext) {
    let mut chat = busy(cx, true);
    release_during_commit(&mut chat, CANCEL);
    chat.pause();
    check_draft(&chat, "prior", &["same"], false);
    chat.commit("!");
    check_draft(&chat, "prior!", &["same"], false);
    chat.quiet();
}

#[gpui::test]
fn same_update_projection_retires_the_old_commit_and_press(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.commit("same");
    let at = chat.down(SEND);
    chat.vcx.update(|w, cx| {
        w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
            commit_suffix(ws, w, cx);
            cx.global_mut::<Pcg>().0.tabs[0].draft = "from-peer".into();
            ws.project_client_now(cx);
            assert_eq!(ws.composer_input.read(cx).text(), "from-peer");
        });
        dispatch_left_up(w, at, cx);
    });
    chat.vcx.run_until_parked();
    chat.focused();
    chat.quiet();
    chat.read(|ws, cx| {
        assert_eq!(ws.workspace.composer.text, "from-peer");
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "from-peer");
    });
    chat.vcx.simulate_keystrokes("secondary-z");
    chat.commit("!");
    chat.check("from-peer!", "from-peer!", false);
    fresh(&mut chat, SEND);
    chat.sent_once("sess-1", "from-peer!");
    chat.check("", "", false);
}

fn enter(w: &mut Window, cx: &mut gpui::App, queue: bool) {
    w.dispatch_event(
        gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke {
                key: "enter".into(),
                key_char: None,
                modifiers: gpui::Modifiers {
                    control: queue,
                    ..Default::default()
                },
            },
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    );
}

#[gpui::test]
fn keyboard_and_queue_click_in_one_update_admit_only_one_body(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    chat.mark("に");
    chat.commit("日本");
    let at = chat.vcx.debug_bounds(QUEUE).unwrap().center();
    chat.vcx.update(|w, cx| {
        enter(w, cx, true);
        dispatch_left_click(w, at, cx);
    });
    chat.vcx.run_until_parked();
    check_draft(&chat, "", &[FULL], false);
    chat.focused();
    chat.quiet();
}

#[gpui::test]
fn queue_press_while_marked_cannot_act_on_the_next_commit(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    chat.mark("に");
    let at = chat.down(QUEUE);
    chat.commit("日本");
    chat.release(QUEUE, at);
    chat.check(FULL, FULL, false);
    chat.vcx.simulate_keystrokes("secondary-enter");
    check_draft(&chat, "", &[FULL], false);
    chat.quiet();
}

#[gpui::test]
fn peer_projection_during_a_held_press_requires_a_fresh_click(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.commit("same");
    let peer = cx.add_window(|w, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let mut adapter = chat.adapter();
    let at = chat.down(SEND);
    adapter.replace_and_mark_text_in_range(None, "に", None);
    adapter.replace_text_in_range(None, "日本");
    chat.check(FULL, FULL, false);
    peer.update(cx, |ws, w, cx| {
        ws.project_client_now(cx);
        ws.composer_input.update(cx, |input, cx| {
            assert_eq!(input.text(), FULL);
            input.replace_text_in_range(Some(0..6), "newer", w, cx);
        });
    })
    .unwrap();
    chat.repaint();
    chat.check("newer", "newer", false);
    assert_eq!(chat.requests(), []);
    chat.release(SEND, at);
    chat.quiet();
    chat.check("newer", "newer", false);
    fresh(&mut chat, SEND);
    chat.sent_once("sess-1", "newer");
    chat.check("", "", false);
}

#[gpui::test]
fn queued_wire_actions_never_publish_a_prefix_or_replay_a_saved_edit(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    chat.update(|ws, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Connecting;
        c.event(Event::Notification {method: "event".into(), params: json!({
            "type":"gateway.ready", "payload":{"session_authority":true,"resumed_handshake":true}
        })});
        c.phase = Phase::Online;
        let tab = &mut c.tabs[0];
        tab.chat.epoch = "ep".into();
        tab.chat.seq = 1;
        tab.chat.hold_supported = true;
        c.event(Event::Notification {method: "event".into(), params: json!({
            "type":"session.info", "session_id":"sess-1", "replay_epoch":"ep", "seq":2,
            "payload":{"queue_held":false,"pending":[
                {"admission_id":"original","status":"queued","text":"same","controls":["replace"]}
            ]}
        })});
        ws.project_client_now(cx);
        cx.notify();
    });
    chat.vcx.run_until_parked();
    assert_eq!(chat.requests(), []);
    for selector in [QUEUE, SAVE] {
        let editing = selector == SAVE;
        if editing {
            chat.commit("prior");
            chat.update(|ws, _, cx| {
                ws.handle_composer_action(ComposerAction::EditQueuedMessage("original".into()), cx);
            });
            chat.vcx.run_until_parked();
        }
        release_during_commit(&mut chat, selector);
        chat.quiet();
        check_draft(&chat, FULL, &[], editing);
        fresh(&mut chat, selector);
        let Command::Rpc { method, params, .. } = chat.rx.try_recv().unwrap() else {
            panic!("expected a queued RPC")
        };
        let id = params["submission_id"].as_str().unwrap();
        assert!(!id.is_empty());
        let mut expected =
            json!({"profile":"default", "session_id":"sess-1", "submission_id":id, "text":FULL});
        if editing {
            assert_eq!(method, "prompt.replace_queued");
            expected["admission_id"] = json!("original");
        } else {
            assert_eq!(method, "prompt.submit");
            expected["queued"] = json!(true);
        }
        assert_eq!(params, expected);
        chat.pause();
        chat.quiet();
        check_draft(&chat, if editing { "prior" } else { "" }, &[], false);
    }
}

#[gpui::test]
fn queue_press_does_not_follow_an_identical_draft_after_repaint(cx: &mut TestAppContext) {
    let mut chat = busy(cx, false);
    other_chat(&mut chat, "same");
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.tabs[1].chat.busy = true);
    let at = chat.down(QUEUE);
    chat.update(|ws, _, cx| {
        cx.global_mut::<Pcg>().0.select(1);
        ws.project_client_now(cx);
        cx.notify();
    });
    chat.vcx.run_until_parked();
    assert_eq!(chat.requests(), []);
    chat.release(QUEUE, at);
    chat.quiet();
    chat.check("same", "same", false);
    fresh(&mut chat, QUEUE);
    check_draft(&chat, "", &["same"], false);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 1);
        assert_eq!(c.tabs[0].draft, "same");
        assert!(c.tabs[0].queue.entries.is_empty());
    });
    chat.quiet();
}
