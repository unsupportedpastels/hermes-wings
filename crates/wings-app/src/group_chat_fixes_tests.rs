//! Regression tests for group chat upload-guarded Alt+Enter submit (G4) and
//! payload-keyed `pending_send` retry event IDs (G5).

use std::fs;

use gpui::{EntityInputHandler, Focusable, TestAppContext};
use wings_protocol::groups_room::{self as gr, CanonicalDriverStatus};

use super::tests::{ATT_ID, caps, drain, rcpt, reply, setup, tdir, upd};
use super::{
    M_UP, Ws, WsCx, ar, enqueue_unguarded, ga, remove_staged, rm,
    send_room_message_with_attachments, with_st,
};

struct LiveSubmitGuard(bool);

impl LiveSubmitGuard {
    fn enable() -> Self {
        Self(rm::TEST_LIVE.replace(true))
    }
}

impl Drop for LiveSubmitGuard {
    fn drop(&mut self) {
        rm::TEST_LIVE.set(self.0);
    }
}

#[gpui::test]
fn alt_enter_submit_holds_during_upload_and_sends_staged_manifest(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx, "default", &[], Some(caps(&[M_UP], None)), None);
    let dir = tdir("alt-enter");
    let file = dir.join("note.txt");
    let data = b"attached".as_slice();
    fs::write(&file, data).unwrap();

    win.update(&mut vcx, |ws, w, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.state_meta.driver_status = Some(CanonicalDriverStatus::default());
        let input = ws.group_chats.room_composer.as_ref().unwrap().clone();
        input.update(cx, |i, cx| i.set_text("hello", cx));
        let fh = input.read(cx).focus_handle(cx);
        w.focus(&fh, cx);
        assert!(enqueue_unguarded(ws, vec![file.clone()], cx));
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.refresh().unwrap();

    let up = drain(&mut rx);
    assert_eq!((up.len(), up[0].1.as_str()), (1, M_UP));

    // Alt+Enter emits ComposerInputEvent::Submit while upload is still in flight: must hold.
    {
        let _live = LiveSubmitGuard::enable();
        vcx.simulate_keystrokes("alt-enter");
        vcx.run_until_parked();
    }
    assert!(drain(&mut rx).is_empty());
    upd(win, &mut vcx, |ws, _| {
        assert!(!ar(ws).unwrap().sending);
        assert_eq!(ar(ws).unwrap().draft, "hello");
    });

    // Complete upload; Alt+Enter now sends the full staged manifest with the text.
    reply(&mut vcx, up[0].0, Ok(rcpt(data, None, None)));
    {
        let _live = LiveSubmitGuard::enable();
        vcx.simulate_keystrokes("alt-enter");
        vcx.run_until_parked();
    }
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_SEND);
    assert_eq!(sent[0].2["payload"]["text"], "hello");
    assert_eq!(
        sent[0].2["payload"]["attachments"][0]["attachment_id"].as_str(),
        Some(ATT_ID)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Unconfirmed sends lock attachment edits and keep `event_id` until proven posted or
/// proven unadmitted (`ADMITTED_NOTHING`), matching Hermes Desktop
/// `canonical-group-workspace.tsx:569-593, 769, 896`.
#[gpui::test]
fn unconfirmed_send_keeps_id_across_attachment_edits_until_refused(cx: &mut TestAppContext) {
    use wings_protocol::api::ADMITTED_NOTHING;

    let (win, mut vcx, mut rx) = setup(cx, "default", &[], Some(caps(&[M_UP], None)), None);
    let dir = tdir("retry-id");
    let file = dir.join("note.txt");
    let data = b"payload".as_slice();
    fs::write(&file, data).unwrap();

    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.state_meta.driver_status = Some(CanonicalDriverStatus::default());
        a.draft = "hello".into();
        let input = ws.group_chats.room_composer.as_ref().unwrap().clone();
        input.update(cx, |i, cx| i.set_text("hello", cx));
        assert!(enqueue_unguarded(ws, vec![file.clone()], cx));
    });
    vcx.run_until_parked();
    let up = drain(&mut rx);
    assert_eq!(up.len(), 1);
    reply(&mut vcx, up[0].0, Ok(rcpt(data, None, None)));

    // First send ("hello" + [ATT_ID]) suffers an uncertain error (no ADMITTED_NOTHING).
    upd(win, &mut vcx, |ws, cx| {
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s1 = drain(&mut rx);
    assert_eq!(s1.len(), 1);
    let e1 = s1[0].2["event_id"].as_str().unwrap().to_owned();
    reply(&mut vcx, s1[0].0, Err("socket dropped".into()));

    // Unconfirmed: removing or adding an attachment is ignored, and Retry keeps E1.
    upd(win, &mut vcx, |ws, cx| {
        let pending = ar(ws).unwrap().pending_send.as_ref().unwrap();
        assert_eq!(pending.event_id, e1);
        assert_eq!(pending.attachments.len(), 1);
        remove_staged(ws, ATT_ID, cx);
        assert!(!enqueue_unguarded(ws, vec![file.clone()], cx));
        assert_eq!(
            ar(ws)
                .unwrap()
                .pending_send
                .as_ref()
                .map(|p| p.event_id.as_str()),
            Some(e1.as_str())
        );
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s_retry = drain(&mut rx);
    assert_eq!(s_retry.len(), 1);
    assert_eq!(s_retry[0].2["event_id"].as_str(), Some(e1.as_str()));
    assert_eq!(
        s_retry[0].2["payload"]["attachments"][0]["attachment_id"].as_str(),
        Some(ATT_ID)
    );
    // Single `ADMITTED_NOTHING` after an earlier uncertain attempt leaves `attempts == 1`,
    // so E1 still cannot be discarded until confirmed.
    reply(
        &mut vcx,
        s_retry[0].0,
        Err(format!("invalid{ADMITTED_NOTHING}")),
    );
    upd(win, &mut vcx, |ws, cx| {
        assert_eq!(
            ar(ws)
                .unwrap()
                .pending_send
                .as_ref()
                .map(|p| (p.event_id.as_str(), p.attempts)),
            Some((e1.as_str(), 1))
        );
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s_confirm = drain(&mut rx);
    assert_eq!(s_confirm[0].2["event_id"].as_str(), Some(e1.as_str()));
    reply(
        &mut vcx,
        s_confirm[0].0,
        Ok(serde_json::json!({ "accepted": true, "client_event_id": e1 })),
    );
    let _ = drain(&mut rx);

    // Fresh message proven unadmitted on its first attempt is handed back for editing.
    upd(win, &mut vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.as_ref().unwrap().clone();
        input.update(cx, |i, cx| i.set_text("hello", cx));
        ws.group_chats.active_room.as_mut().unwrap().draft = "hello".into();
        assert!(enqueue_unguarded(ws, vec![file.clone()], cx));
    });
    vcx.run_until_parked();
    let up2 = drain(&mut rx);
    reply(&mut vcx, up2[0].0, Ok(rcpt(data, None, None)));
    upd(win, &mut vcx, |ws, cx| {
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s2 = drain(&mut rx);
    let e2 = s2[0].2["event_id"].as_str().unwrap().to_owned();
    assert_ne!(e2, e1);
    reply(&mut vcx, s2[0].0, Err(format!("refused{ADMITTED_NOTHING}")));
    upd(win, &mut vcx, |ws, cx| {
        assert!(ar(ws).unwrap().pending_send.is_none());
        remove_staged(ws, ATT_ID, cx);
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s3 = drain(&mut rx);
    let e3 = s3[0].2["event_id"].as_str().unwrap().to_owned();
    assert_ne!(e3, e2);
    assert!(s3[0].2["payload"].get("attachments").is_none());
    let _ = fs::remove_dir_all(&dir);
}

/// Direct composer edits while a send is unconfirmed preserve `event_id` and its exact
/// payload; Retry never mixes new text into `E1`, holding it until `E1` is confirmed
/// (`canonical-group-workspace.tsx:84-93, 618-626`).
#[gpui::test]
fn edits_while_unconfirmed_preserve_retry_id_and_hold_new_text(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx, "default", &[], Some(caps(&[M_UP], None)), None);
    let dir = tdir("retry-ws");
    let file = dir.join("note.txt");
    let data = b"payload".as_slice();
    fs::write(&file, data).unwrap();

    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.state_meta.driver_status = Some(CanonicalDriverStatus::default());
        a.draft = "hello".into();
        let input = ws.group_chats.room_composer.as_ref().unwrap().clone();
        input.update(cx, |i, cx| i.set_text("hello", cx));
        assert!(enqueue_unguarded(ws, vec![file.clone()], cx));
    });
    vcx.run_until_parked();
    let up = drain(&mut rx);
    reply(&mut vcx, up[0].0, Ok(rcpt(data, None, None)));

    upd(win, &mut vcx, |ws, cx| {
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s1 = drain(&mut rx);
    let e1 = s1[0].2["event_id"].as_str().unwrap().to_owned();
    let manifest = s1[0].2["payload"]["attachments"].clone();
    reply(&mut vcx, s1[0].0, Err("socket dropped".into()));

    let edit = |vcx: &mut gpui::VisualTestContext, next: &str| {
        win.update(vcx, |ws, w, cx| {
            let input = ws.group_chats.room_composer.as_ref().unwrap().clone();
            input.update(cx, |i, cx| {
                i.select_all();
                EntityInputHandler::replace_text_in_range(i, None, next, w, cx);
            });
        })
        .unwrap();
        vcx.run_until_parked();
    };

    // Whitespace-only edit preserves E1 and creates no held draft.
    edit(&mut vcx, "hello ");
    upd(win, &mut vcx, |ws, cx| {
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
        assert!(ar(ws).unwrap().held_draft.is_none());
    });
    let s_ws = drain(&mut rx);
    assert_eq!(s_ws[0].2["event_id"].as_str(), Some(e1.as_str()));
    assert_eq!(s_ws[0].2["payload"]["text"], "hello");
    assert_eq!(s_ws[0].2["payload"]["attachments"], manifest);
    reply(&mut vcx, s_ws[0].0, Err("socket dropped".into()));

    // Replacing text with "hello!" keeps E1 intact; Retry resends "hello" + manifest
    // and holds "hello!" until E1 is confirmed, then restores "hello!" to the box.
    edit(&mut vcx, "hello!");
    upd(win, &mut vcx, |ws, cx| {
        assert_eq!(
            ar(ws)
                .unwrap()
                .pending_send
                .as_ref()
                .map(|p| p.event_id.as_str()),
            Some(e1.as_str())
        );
        let _live = LiveSubmitGuard::enable();
        assert!(send_room_message_with_attachments(ws, cx));
    });
    let s2 = drain(&mut rx);
    assert_eq!(s2[0].2["event_id"].as_str(), Some(e1.as_str()));
    assert_eq!(s2[0].2["payload"]["text"], "hello");
    assert_eq!(s2[0].2["payload"]["attachments"], manifest);
    reply(
        &mut vcx,
        s2[0].0,
        Ok(serde_json::json!({ "accepted": true, "client_event_id": e1 })),
    );
    let _ = drain(&mut rx);
    upd(win, &mut vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.as_ref().unwrap();
        assert_eq!(input.read(cx).text(), "hello!");
        assert_eq!(ar(ws).unwrap().draft, "hello!");
        assert!(ar(ws).unwrap().pending_send.is_none());
    });
    let _ = fs::remove_dir_all(&dir);
}

/// A file that is uploaded and waits for the send.
pub(in super::super) fn stage(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let rg = ar(ws).unwrap().room_gen;
    let receipt = super::tests::rcpt(b"note", None, None);
    let file = ga::parse_attachment_upload_result(&receipt).unwrap();
    with_st(ws, rg, cx, |st| st.staged.push(file.to_manifest()));
}
