//! Exercise the mounted editor and buttons with an inert client command channel.
use super::*;
use crate::workspace_actions::reply_glue;
use crate::workspace_mutations::paste_image::thumbs::live_chip_id;
use wings_protocol::core::{Attachment, ReplyTo, send_gate::SendGate};

const EDIT: &str = "composer-queue-edit";
const NOW: &str = "composer-queue-send-now";

fn quote(tag: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant", "excerpt":tag,"message_id":tag})).unwrap()
}

fn set_quote(chat: &mut Chat, tag: &str) {
    chat.update(|ws, w, cx| reply_glue::start_reply(ws, quote(tag), Some(w), cx));
    chat.repaint();
}

// Stage bytes before binding a session so each upload can be checked at send time.
fn stage(chat: &mut Chat, data: &[u8]) -> u64 {
    let id = chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let runtime = std::mem::take(&mut c.chat.id);
        let (tx, rx) = std::sync::mpsc::channel();
        let file = Attachment::Bytes {
            name: "same.txt".into(),
            data: data.to_vec(),
        };
        c.stage_files(c.view_id, vec![file], move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(c.poll_files());
        c.chat.id = runtime;
        c.files.items()[0].id()
    });
    chat.repaint();
    chat.quiet();
    id
}

fn editor(chat: &mut Chat, text: &str, reply: Option<&str>, file: Option<u64>) {
    chat.focused();
    chat.read(|ws, cx| {
        let c = &cx.global::<Pcg>().0;
        let input = ws.composer_input.read(cx);
        let cp = &ws.workspace.composer;
        assert_eq!(input.text(), text);
        assert_eq!(input.marked_range(), None);
        assert_eq!(input.selected_range(), text.len()..text.len());
        assert_eq!(cp.text, text);
        assert_eq!(c.draft, text);
        let (_, view, mirror) = ws.live_draft.as_ref().unwrap();
        assert_eq!(*view, c.view_id);
        assert_eq!(mirror, text);
        assert_eq!(cp.queue_ui.editing_id.as_deref(), c.queue.editing_id());
        assert_eq!(cp.pending_reply, reply.map(quote));
        assert_eq!(c.pending_reply(), reply.map(quote).as_ref());
        assert_eq!(c.edit_files().len(), usize::from(file.is_some()));
        assert_eq!(cp.attachments.len(), c.edit_files().len());
        if let Some(id) = file {
            assert_eq!(c.edit_files()[0].id(), id);
            assert_eq!(cp.attachments[0].id, live_chip_id(id));
        }
    });
    assert_pending_clear(chat);
}

fn row(chat: &mut Chat, text: &str, file: u64) -> String {
    chat.update(|_, _, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.queue.entries.len(), 1);
        let entry = &c.queue.entries[0];
        assert!(!entry.id.is_empty());
        assert_eq!(entry.text, text);
        assert_eq!(entry.attachments.len(), 1);
        assert_eq!(entry.attachments[0].id(), file);
        assert_eq!(entry.attachments[0].bytes(), b"row");
        assert_eq!(entry.reply_to, Some(quote("row")));
        entry.id.clone()
    })
}

fn rpc(chat: &mut Chat, expected: &str) -> (u64, Value) {
    let Command::Rpc { id, method, params } = chat.rx.try_recv().expect("missing command") else {
        panic!("expected {expected}")
    };
    eprintln!("{id} {method}: {params}");
    assert_eq!(method, expected, "{params}");
    (id, params)
}

fn queued_pair(cx: &mut TestAppContext) -> (Chat, u64, u64) {
    let mut chat = busy(cx, false);
    let queued = stage(&mut chat, b"row");
    set_quote(&mut chat, "row");
    fresh(&mut chat, QUEUE);
    chat.quiet();
    row(&mut chat, "same", queued);
    chat.commit("prior");
    let prior = stage(&mut chat, b"draft");
    assert_ne!(prior, queued);
    set_quote(&mut chat, "draft");
    editor(&mut chat, "prior", Some("draft"), Some(prior));
    expand(&mut chat);
    (chat, queued, prior)
}

#[gpui::test]
fn late_edit_commit_cannot_replace_the_restored_draft(cx: &mut TestAppContext) {
    let (mut chat, queued, prior) = queued_pair(cx);
    let row_id = row(&mut chat, "same", queued);
    fresh(&mut chat, EDIT);
    editor(&mut chat, "same", Some("row"), Some(queued));
    let mut outgoing = chat.adapter();
    release_during_commit(&mut chat, SAVE);
    chat.quiet();
    editor(&mut chat, FULL, Some("row"), Some(queued));
    check_draft(&chat, FULL, &["same"], true);
    fresh(&mut chat, SAVE);
    editor(&mut chat, "prior", Some("draft"), Some(prior));
    outgoing.replace_text_in_range(Some(0..1), "旧");
    chat.pause();
    editor(&mut chat, "prior", Some("draft"), Some(prior));
    assert_eq!(row(&mut chat, FULL, queued), row_id);
    chat.quiet();
    fresh(&mut chat, QUEUE);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.queue.entries.len(), 2);
        let new = &c.queue.entries[1];
        assert_ne!(new.id, row_id);
        assert_eq!(new.text, "prior");
        assert_eq!(new.reply_to, Some(quote("draft")));
        assert_eq!(new.attachments.len(), 1);
        assert_eq!(new.attachments[0].id(), prior);
        assert_eq!(new.attachments[0].bytes(), b"draft");
    });
    editor(&mut chat, "", None, None);
    chat.quiet();
}

#[gpui::test]
fn marked_candidate_is_not_stashed_as_a_draft_by_edit(cx: &mut TestAppContext) {
    let (mut chat, queued, prior) = queued_pair(cx);
    chat.vcx.simulate_keystrokes("secondary-a");
    chat.commit("");
    chat.mark("仮");
    expand(&mut chat);
    fresh(&mut chat, EDIT);
    chat.read(|ws, cx| {
        let input = ws.composer_input.read(cx);
        assert_eq!(input.text(), "仮");
        assert!(input.marked_range().is_some());
        assert!(cx.global::<Pcg>().0.queue.editing.is_none());
    });
    chat.commit("確定");
    expand(&mut chat);
    fresh(&mut chat, EDIT);
    editor(&mut chat, "same", Some("row"), Some(queued));
    fresh(&mut chat, CANCEL);
    editor(&mut chat, "確定", Some("draft"), Some(prior));
    chat.quiet();
}

#[gpui::test]
fn edit_during_commit_keeps_the_complete_interrupted_draft(cx: &mut TestAppContext) {
    let (mut chat, queued, prior) = queued_pair(cx);
    let at = chat.down(EDIT);
    chat.vcx.update(|w, cx| {
        w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "か", None, w, cx);
                i.replace_text_in_range(None, "かな", w, cx);
                assert_eq!(i.text(), "priorかな");
            });
            assert_eq!(ws.workspace.composer.text, "prior");
        });
        dispatch_left_up(w, at, cx);
    });
    chat.vcx.run_until_parked();
    editor(&mut chat, "same", Some("row"), Some(queued));
    fresh(&mut chat, CANCEL);
    editor(&mut chat, "priorかな", Some("draft"), Some(prior));
    row(&mut chat, "same", queued);
    chat.quiet();
}

// Check reads too: a second create, upload or submit must not be hidden by hydration.
fn traffic(chat: &mut Chat) -> Vec<(u64, String, Value)> {
    let mut calls = vec![];
    while !chat.rx.is_empty() {
        let Command::Rpc { id, method, params } = chat.rx.try_recv().unwrap() else {
            panic!("non-RPC command")
        };
        eprintln!("{id} {method}: {params}");
        match method.as_str() {
            "subagent.roster" => assert_eq!(params, json!({"profile":"default"})),
            "session.control.read"
            | "session.list"
            | "process.list"
            | "subagent.list"
            | "approval.pending" => {}
            "config.get" => assert_eq!(params["key"], "busy"),
            _ => calls.push((id, method, params)),
        }
    }
    calls
}

fn only(chat: &mut Chat, method: &str) -> (u64, Value) {
    let mut calls = traffic(chat);
    assert_eq!(calls.len(), 1, "expected {method}: {calls:?}");
    let (id, m, p) = calls.pop().unwrap();
    assert_eq!(m, method, "{p}");
    (id, p)
}

fn expand(chat: &mut Chat) {
    chat.update(|ws, _, cx| {
        if !ws.workspace.composer.queue_expanded {
            ws.handle_composer_action(ComposerAction::ToggleQueueSection, cx);
        }
    });
    chat.vcx.run_until_parked();
    let at = chat
        .vcx
        .debug_bounds("composer-queue-text")
        .expect("expanded row")
        .center();
    chat.vcx.simulate_mouse_move(at, None, Default::default());
    chat.vcx.run_until_parked();
}

// Mount without the plugin host, so the fixture controls when the send gate opens.
fn mounted(cx: &mut TestAppContext) -> Chat {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.chat.id = "sess-1".into();
    let options = RuntimeOptions {
        state_preset: Some("empty".into()),
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = Ws::from_loaded(
            crate::fixture_loader::LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            options,
            cx,
        );
        ws.project_client_now(cx);
        w.activate_window();
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let mut chat = Chat { win, vcx, rx };
    assert_eq!(traffic(&mut chat), []);
    chat
}

fn modern(chat: &mut Chat) {
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Connecting;
        c.event(Event::Notification {method: "event".into(), params: json!({
            "type":"gateway.ready", "payload":{"session_authority":true,"resumed_handshake":true}
        })});
        c.phase = Phase::Online;
        assert!(c.is_canonical_gateway());
    });
}

fn cold(cx: &mut TestAppContext) -> Chat {
    let mut chat = mounted(cx);
    modern(&mut chat);
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.chat = Default::default());
    chat.repaint();
    chat.quiet();
    chat
}

#[gpui::test]
fn held_first_send_refusal_cannot_take_the_new_composition(cx: &mut TestAppContext) {
    let mut chat = cold(cx);
    let file = stage(&mut chat, b"row");
    chat.commit("same");
    release_during_commit(&mut chat, SEND);
    chat.quiet();
    editor(&mut chat, FULL, None, Some(file));
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.set_send_gate(SendGate::Wait));
    fresh(&mut chat, SEND);
    chat.quiet();
    editor(&mut chat, "", None, None);
    chat.commit("next");
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.has_waiting());
        c.set_send_gate(SendGate::Open);
        assert!(c.files_locked());
    });
    chat.repaint();
    let (create, p) = only(&mut chat, "session.create");
    assert_eq!(p["profile"], "default");
    // Locked visibility is intentional, but the new draft can't consume this file.
    editor(&mut chat, "next", None, Some(file));
    let mut input = chat.adapter();
    input.replace_and_mark_text_in_range(None, "に", None);
    let at = chat.down(SEND);
    input.replace_text_in_range(None, "二");
    chat.release(SEND, at);
    chat.quiet();
    editor(&mut chat, "next二", None, Some(file));
    chat.update(|_, _, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: create,
            result: Err("refused".into()),
        })
    });
    chat.repaint();
    chat.quiet();
    editor(&mut chat, "next二", None, None);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.queue.entries.is_empty());
        assert_eq!(c.failed_submissions().len(), 1);
        let first = &c.failed_submissions()[0];
        assert_eq!(first.text, FULL);
        assert_eq!(first.attachments.len(), 1);
        assert_eq!(first.attachments[0].id(), file);
        assert_eq!(first.attachments[0].bytes(), b"row");
    });
}

#[gpui::test]
fn refused_queued_create_survives_edit_close_and_explicit_retry(cx: &mut TestAppContext) {
    let mut chat = cold(cx);
    let queued = stage(&mut chat, b"row");
    // A cold chat has no transcript row to quote. Seed an intact queued payload.
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.draft = "same".into();
        assert!(c.queue_current_draft_with_reply(Some(quote("row"))));
        c.queue.parked = true;
    });
    let row_id = row(&mut chat, "same", queued);
    let prior = stage(&mut chat, b"draft");
    chat.commit("prior");
    expand(&mut chat);
    fresh(&mut chat, NOW);
    let (create, p) = only(&mut chat, "session.create");
    assert_eq!(p["profile"], "default");
    editor(&mut chat, "prior", None, Some(prior));
    chat.update(|_, _, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: create,
            result: Err("refused".into()),
        })
    });
    chat.repaint();
    assert_eq!(traffic(&mut chat), []);
    assert_eq!(row(&mut chat, "same", queued), row_id);
    expand(&mut chat);
    fresh(&mut chat, EDIT);
    release_during_commit(&mut chat, SAVE);
    editor(&mut chat, FULL, Some("row"), Some(queued));
    let mut old = chat.adapter();
    let (view, id) = chat.update(|ws, _, cx| {
        (
            cx.global::<Pcg>().0.view_id,
            ws.shell.active_tab().unwrap().id.clone(),
        )
    });
    chat.action(ShellAction::CloseTab(id));
    chat.read(|_, cx| assert!(cx.global::<Pcg>().0.index_of(view).is_none()));
    chat.action(ShellAction::ReopenClosedTab);
    chat.pause();
    chat.repaint();
    old.replace_text_in_range(None, "gone");
    for (method, p) in [
        ("subagent.roster", json!({"profile":"default"})),
        ("projects.tree", json!({"profile":"default"})),
        ("inbox.list", json!({"limit":1,"profile":"default"})),
    ] {
        assert_eq!(rpc(&mut chat, method).1, p);
    }
    chat.quiet();
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_ne!(c.view_id, view);
        assert!(c.queue.parked && c.queue.editing.is_none());
    });
    editor(&mut chat, "prior", None, Some(prior));
    assert_eq!(row(&mut chat, FULL, queued), row_id);
    expand(&mut chat);
    fresh(&mut chat, NOW);
    let (retry, params) = only(&mut chat, "session.create");
    assert_ne!(retry, create);
    assert_eq!(params["profile"], "default");
    chat.answer(create, json!({"session_id":"stale"}));
    chat.quiet();
    chat.answer(retry, json!({"session_id":"fresh"}));
    let (upload, p) = only(&mut chat, "file.attach");
    assert_eq!(
        p,
        json!({"session_id":"fresh","profile":"default","name":"same.txt","data_url":"data:application/octet-stream;base64,cm93"})
    );
    chat.answer(
        upload,
        json!({"session_id":"fresh","attached":true,"ref_text":"@file:row"}),
    );
    let (_, p) = only(&mut chat, "prompt.submit");
    assert_eq!(
        p,
        json!({"session_id":"fresh","profile":"default","submission_id":row_id,"text":format!("@file:row\n\n{FULL}"),"queued":true,"reply_to":quote("row")})
    );
    editor(&mut chat, "prior", None, Some(prior));
    chat.read(|_, cx| assert!(cx.global::<Pcg>().0.queue.entries.is_empty()));
    chat.quiet();
}

fn resume(chat: &mut Chat, runtime: &str, landed: Option<&str>) {
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type":"session.replay_gap","session_id":c.chat.id,"payload":{}
            }),
        });
    });
    let (id, params) = only(chat, "session.resume");
    assert_eq!(params["session_id"], "saved");
    let messages = landed
        .map(|sid| json!({"role":"user","content":FULL,"display_metadata":{"submission_id":sid}}))
        .into_iter()
        .collect::<Vec<_>>();
    chat.answer(id,json!({
        "session_id":runtime,"stored_session_id":"saved","replay_epoch":runtime,"last_sequence":11,
        "execution_generation":2,"revision":11,"running":true,"pending":[],"queue_held":false,"messages":messages
    }));
    assert_eq!(traffic(chat), []);
}

fn reconnect_twins(cx: &mut TestAppContext, landed: bool) {
    let mut chat = mounted(cx);
    modern(&mut chat);
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.chat.stored = "saved".into();
        c.chat.epoch = "first".into();
        c.chat.seq = 1;
        c.busy_input_mode = Some(BusyInputMode::Queue);
    });
    set_quote(&mut chat, "match");
    chat.commit("same");
    release_during_commit(&mut chat, SEND);
    chat.quiet();
    editor(&mut chat, FULL, Some("match"), None);
    fresh(&mut chat, SEND);
    let (_, p) = rpc(&mut chat, "prompt.submit");
    let original = p["submission_id"].as_str().unwrap();
    assert!(!original.is_empty());
    assert_eq!(
        p,
        json!({"session_id":"sess-1","profile":"default","text":FULL,"submission_id":original,"reply_to":quote("match")})
    );
    chat.quiet();
    editor(&mut chat, "", None, None);
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.set_send_gate(SendGate::Wait));
    resume(&mut chat, "missing", None);
    editor(&mut chat, FULL, Some("match"), None);
    fresh(&mut chat, QUEUE);
    editor(&mut chat, "", None, None);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, original);
    });
    // Same body and same quote, but independently typed after the deliberate retry.
    set_quote(&mut chat, "match");
    chat.commit("same");
    release_during_commit(&mut chat, QUEUE);
    chat.quiet();
    editor(&mut chat, FULL, Some("match"), None);
    chat.read(|_, cx| assert_eq!(cx.global::<Pcg>().0.queue.entries.len(), 1));
    fresh(&mut chat, QUEUE);
    editor(&mut chat, "", None, None);
    let twin = chat.update(|_, _, cx| {
        let q = &cx.global::<Pcg>().0.queue.entries;
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].id, original);
        assert_ne!(q[1].id, original);
        assert!(!q[1].id.is_empty());
        for r in q {
            assert_eq!(r.text, FULL);
            assert_eq!(r.reply_to, Some(quote("match")));
            assert!(r.attachments.is_empty());
        }
        q[1].id.clone()
    });
    chat.quiet();
    resume(&mut chat, "last", landed.then_some(original));
    let ids = [original, twin.as_str()];
    let expected = &ids[usize::from(landed)..];
    chat.update(|_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(
            c.queue
                .entries
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        c.set_send_gate(SendGate::Open);
    });
    chat.repaint();
    for sid in expected {
        let (_, p) = rpc(&mut chat, "prompt.submit");
        assert_eq!(
            p,
            json!({"session_id":"last","profile":"default","submission_id":sid,"text":FULL,"queued":true,"reply_to":quote("match")})
        );
    }
    chat.quiet();
    editor(&mut chat, "", None, None);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.queue.entries.is_empty() && c.failed_submissions().is_empty());
    });
}

#[gpui::test]
fn late_receipt_retires_only_the_retry_not_the_identical_composition(cx: &mut TestAppContext) {
    reconnect_twins(cx, true);
}

#[gpui::test]
fn missing_receipt_keeps_both_deliberate_submissions(cx: &mut TestAppContext) {
    reconnect_twins(cx, false);
}
