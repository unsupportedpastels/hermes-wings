//! Regression and randomized invariant tests for idempotent canonical group sends.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_composer::ComposerInputEvent;
use wings_i18n::generated::strings;
use wings_protocol::api::{ADMITTED_NOTHING, Command};
use wings_protocol::core::send_gate::{Answer, Passed, SendGate};
use wings_protocol::groups::attachments::{AttachmentKind, RoomAttachmentManifest};
use wings_protocol::groups_room as gr;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

use super::super::room_view::attachments::tests::{drain, reply, upd};
use super::super::room_view::attachments::{set_staged_attachments, staged_attachments};
use super::super::room_view::parity_tests::{Live, click, draw, room};
use super::super::{handle_group_action, sync_for_render};
use super::send_journal::{GroupSendJournalGlobal, RoomBinding, retire};
use super::{
    close_active_room, open_room_by_key, send_room_message_unguarded, stop_room_unguarded,
};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::draft_store::DraftStoreGlobal;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};

static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-gsend-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn type_in(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    upd(win, vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.clone().unwrap();
        input.update(cx, |i, cx| {
            i.set_text(text, cx);
            i.set_cursor_offset(text.len(), cx);
            cx.emit(ComposerInputEvent::Changed(text.to_owned()));
        });
    });
    vcx.run_until_parked();
}

fn box_text(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> String {
    let mut out = String::new();
    upd(win, vcx, |ws, cx| {
        out = ws
            .group_chats
            .room_composer
            .as_ref()
            .unwrap()
            .read(cx)
            .text()
            .to_owned();
    });
    out
}

fn sample_manifest(id_suffix: &str, name: &str) -> RoomAttachmentManifest {
    RoomAttachmentManifest {
        attachment_id: format!("att_{id_suffix:0<32}"),
        kind: AttachmentKind::File,
        name: name.to_owned(),
        mime: "text/plain".to_owned(),
        size: 12,
    }
}

fn drain_method(rx: &mut UnboundedReceiver<Command>, method: &str) -> Vec<(u64, Value)> {
    drain(rx)
        .into_iter()
        .filter(|(_, m, _)| m == method)
        .map(|(id, _, p)| (id, p))
        .collect()
}

fn drain_all_sends_and_stops(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    drain(rx)
        .into_iter()
        .filter(|(_, m, _)| m == gr::METHOD_GROUPS_SEND || m == gr::METHOD_GROUPS_STOP)
        .collect()
}

fn open_second_window(
    cx: &mut TestAppContext,
    rx: &mut UnboundedReceiver<Command>,
) -> (WindowHandle<Ws>, VisualTestContext) {
    let opts = RuntimeOptions::default();
    let mut base = LoadedWorkspace::empty(Some("local".into()));
    base.connection_id = "local".into();
    base.active_profile = "default".into();
    base.is_online = true;
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let key = "canonical:local:default:r1".to_owned();
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        let mut row = GroupChatRow::default();
        (row.key, row.room_id, row.name) = (key.clone(), "r1".into(), "Ops".into());
        (row.member_count, row.is_canonical) = (2, true);
        ws.group_chats.sidebar.rooms.push(row);
        handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.state_meta.driver_status = Some(gr::CanonicalDriverStatus::default());
        active.state_meta.loaded = true;
        active.state_meta.pushes = true;
        active.state_flight.reset();
        active.log_flight.reset();
    })
    .unwrap();
    vcx.run_until_parked();
    draw(win, &mut vcx);
    let _ = drain(rx);
    (win, vcx)
}

fn restart_room(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    rx: &mut UnboundedReceiver<Command>,
    draft_path: &Path,
    journal_path: &Path,
) {
    let mut key = String::new();
    upd(win, vcx, |ws, cx| {
        key.clone_from(&ws.group_chats.active_room.as_ref().unwrap().room_key);
        close_active_room(ws, cx);
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_path.to_path_buf()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_path.to_path_buf()));
    });
    win.update(vcx, |ws, w, cx| {
        open_room_by_key(ws, &key, Some(w), cx);
        if let Some(a) = ws.group_chats.active_room.as_mut() {
            a.state_meta.driver_status = Some(gr::CanonicalDriverStatus::default());
            a.state_meta.loaded = true;
            a.state_meta.pushes = true;
            a.state_flight.reset();
            a.log_flight.reset();
        }
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = drain(rx);
}

#[gpui::test]
fn edit_and_revert_during_send_keeps_event_id_on_unconfirmed_retry(cx: &mut TestAppContext) {
    let _live = Live::on();
    for with_file in [false, true] {
        let dir = temp_dir("repro");
        let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
        let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
        vcx.update(|_, cx| {
            cx.set_global(DraftStoreGlobal::for_path(draft_p.clone()));
            cx.set_global(GroupSendJournalGlobal::for_path(journal_p.clone()));
        });
        if with_file {
            upd(win, &mut vcx, |ws, cx| {
                let rg = ws.group_chats.active_room.as_ref().unwrap().room_gen;
                set_staged_attachments(ws, rg, vec![sample_manifest("a1", "spec.txt")], cx);
            });
        }
        type_in(win, &mut vcx, "hello team");
        let _ = drain(&mut rx);
        click(&mut vcx, "group-room-send");
        let s1 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
        assert_eq!(s1.len(), 1);
        let e1 = s1[0].1["event_id"].as_str().unwrap().to_owned();

        // While the send is in flight, change the text and change it back.
        type_in(win, &mut vcx, "something else");
        type_in(win, &mut vcx, "hello team");

        // Send ends unconfirmed (no ADMITTED_NOTHING marker).
        reply(&mut vcx, s1[0].0, Err("connection reset".into()));
        draw(win, &mut vcx);

        upd(win, &mut vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            assert_eq!(
                a.pending_send.as_ref().map(|p| p.event_id.as_str()),
                Some(e1.as_str())
            );
            assert!(a.held_draft.is_none());
            assert_eq!(
                a.send_hint.as_deref(),
                Some(strings::BOTS_CANONICAL_SEND_MAYBE)
            );
        });
        assert!(vcx.debug_bounds("group-room-send-hint").is_some());

        // Retry MUST reuse E1 (and same attachment if present).
        click(&mut vcx, "group-room-send");
        let s2 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
        assert_eq!(s2.len(), 1);
        assert_eq!(
            s2[0].1["event_id"].as_str(),
            Some(e1.as_str()),
            "Retry must keep original event_id (with_file={with_file})"
        );
        reply(
            &mut vcx,
            s2[0].0,
            Ok(json!({ "accepted": true, "client_event_id": e1 })),
        );
        let _ = drain(&mut rx);
        assert_eq!(box_text(win, &mut vcx), "");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[gpui::test]
fn typing_new_words_during_unconfirmed_send_holds_them_separately(cx: &mut TestAppContext) {
    let _live = Live::on();
    let dir = temp_dir("hold");
    let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.clone()));
    });
    type_in(win, &mut vcx, "first message");
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    let s1 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    let e1 = s1[0].1["event_id"].as_str().unwrap().to_owned();

    // User drafts a completely different message while the first is in flight.
    type_in(win, &mut vcx, "second draft");

    // First send ends unconfirmed -> composer shows first for Retry, second is held & visible.
    reply(&mut vcx, s1[0].0, Err("timeout".into()));
    draw(win, &mut vcx);
    assert_eq!(box_text(win, &mut vcx), "first message");
    assert!(vcx.debug_bounds("group-room-held-draft").is_some());
    upd(win, &mut vcx, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(
            a.held_draft.as_ref().map(|h| h.text.as_str()),
            Some("second draft")
        );
    });

    // Restart preserves BOTH the unconfirmed intent (E1) and the held draft.
    restart_room(win, &mut vcx, &mut rx, &draft_p, &journal_p);
    draw(win, &mut vcx);
    assert_eq!(box_text(win, &mut vcx), "first message");
    assert!(vcx.debug_bounds("group-room-restored-pending").is_some());
    assert!(vcx.debug_bounds("group-room-held-draft").is_some());

    // Retry sends ONLY "first message" with E1.
    click(&mut vcx, "group-room-send");
    let s2 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    assert_eq!(s2.len(), 1);
    assert_eq!(s2[0].1["event_id"], e1);
    assert_eq!(s2[0].1["payload"]["text"], "first message");

    // Confirm E1 -> "second draft" returns to the composer box.
    reply(
        &mut vcx,
        s2[0].0,
        Ok(json!({ "accepted": true, "client_event_id": e1 })),
    );
    let _ = drain(&mut rx);
    draw(win, &mut vcx);
    assert_eq!(box_text(win, &mut vcx), "second draft");
    assert!(vcx.debug_bounds("group-room-held-draft").is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn restart_keeps_attachments_reply_and_corrupt_journal_blocks_send(cx: &mut TestAppContext) {
    let _live = Live::on();
    let dir = temp_dir("restart-att");
    let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
    let events = json!([
        { "seq": 1, "event_id": "a1", "kind": "message.member",
          "actor": { "kind": "member", "id": "ada", "display_name": "Ada" },
          "payload": { "text": "Ready?", "thread_id": "thread-42" } }
    ]);
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), events);
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.clone()));
    });
    let manifest = sample_manifest("b2", "report.txt");
    click(&mut vcx, "group-room-reply-1");
    upd(win, &mut vcx, |ws, cx| {
        let rg = ws.group_chats.active_room.as_ref().unwrap().room_gen;
        set_staged_attachments(ws, rg, vec![manifest.clone()], cx);
    });
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    let s1 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    let e1 = s1[0].1["event_id"].as_str().unwrap().to_owned();
    assert_eq!(s1[0].1["payload"]["thread_id"], "thread-42");
    assert_eq!(
        s1[0].1["payload"]["attachments"][0]["attachment_id"],
        manifest.attachment_id
    );

    // Restart with an unconfirmed attachment + reply send.
    let saved_bytes = fs::read(&journal_p).unwrap();
    restart_room(win, &mut vcx, &mut rx, &draft_p, &journal_p);
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-room-reply-chip").is_some());
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        let (_, staged) = staged_attachments(ws, a.room_gen, cx);
        assert_eq!(staged, vec![manifest.clone()]);
    });
    click(&mut vcx, "group-room-send");
    let s2 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    assert_eq!(s2[0].1["event_id"], e1);
    assert_eq!(s2[0].1["payload"]["thread_id"], "thread-42");
    assert_eq!(
        s2[0].1["payload"]["attachments"][0]["attachment_id"],
        manifest.attachment_id
    );

    // Corrupt journal on disk pauses sending until fixed and reloaded.
    fs::write(&journal_p, b"{not valid json").unwrap();
    restart_room(win, &mut vcx, &mut rx, &draft_p, &journal_p);
    draw(win, &mut vcx);
    assert!(
        vcx.debug_bounds("group-room-journal-error-banner")
            .is_some()
    );
    upd(win, &mut vcx, |ws, cx| {
        assert!(!send_room_message_unguarded(ws, cx));
    });
    assert!(drain_method(&mut rx, gr::METHOD_GROUPS_SEND).is_empty());

    // Restore journal bytes and click "Try loading again" -> E1 returns cleanly.
    fs::write(&journal_p, &saved_bytes).unwrap();
    click(&mut vcx, "group-room-journal-reload");
    draw(win, &mut vcx);
    assert!(
        vcx.debug_bounds("group-room-journal-error-banner")
            .is_none()
    );
    upd(win, &mut vcx, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert!(a.journal_restored);
        assert_eq!(
            a.pending_send.as_ref().map(|p| p.event_id.as_str()),
            Some(e1.as_str())
        );
    });
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_converge_and_finished_elsewhere_restores_draft(cx: &mut TestAppContext) {
    let _live = Live::on();
    let dir = temp_dir("two-win");
    let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
    let (win_a, mut vcx_a, mut rx) = room(cx, json!({ "running": true }), json!([]));
    vcx_a.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.clone()));
    });
    let (win_b, mut vcx_b) = open_second_window(cx, &mut rx);

    // Window A sends "from A" -> claims journal slot with E1 (attempts = 1).
    type_in(win_a, &mut vcx_a, "from A");
    click(&mut vcx_a, "group-room-send");
    let sa = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    assert_eq!(sa.len(), 1);
    let e1 = sa[0].1["event_id"].as_str().unwrap().to_owned();

    // Window B types "from B" and clicks Send -> converges on E1, holds "from B".
    type_in(win_b, &mut vcx_b, "from B");
    click(&mut vcx_b, "group-room-send");
    let sb = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    assert_eq!(sb.len(), 1);
    assert_eq!(sb[0].1["event_id"], e1);
    assert_eq!(sb[0].1["payload"]["text"], "from A");
    upd(win_b, &mut vcx_b, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(
            a.held_draft.as_ref().map(|h| h.text.as_str()),
            Some("from B")
        );
        assert_eq!(a.pending_send.as_ref().map(|p| p.attempts), Some(2));
    });

    // Window B gets ADMITTED_NOTHING while Window A's attempt is still unknown:
    // attempts drops 2 -> 1, so Window B keeps E1 pending instead of handing back.
    reply(&mut vcx_b, sb[0].0, Err(format!("busy{ADMITTED_NOTHING}")));
    upd(win_b, &mut vcx_b, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(
            a.pending_send.as_ref().map(|p| p.event_id.as_str()),
            Some(e1.as_str())
        );
    });

    // Window A gets confirmed ACK -> retires E1.
    reply(
        &mut vcx_a,
        sa[0].0,
        Ok(json!({ "accepted": true, "client_event_id": e1 })),
    );
    let _ = drain(&mut rx);

    // Window B now clicks Retry -> journal no longer holds E1 -> "finished elsewhere",
    // sends 0 RPCs, and restores "from B" into Window B's box.
    draw(win_b, &mut vcx_b);
    click(&mut vcx_b, "group-room-send");
    assert!(drain_method(&mut rx, gr::METHOD_GROUPS_SEND).is_empty());
    assert_eq!(box_text(win_b, &mut vcx_b), "from B");
    upd(win_b, &mut vcx_b, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(
            a.send_hint.as_deref(),
            Some(strings::BOTS_CANONICAL_SEND_SETTLED_ELSEWHERE)
        );
    });

    // Window B sends "from B" -> fresh E2 != E1. A stale retire for E1 cannot delete E2.
    click(&mut vcx_b, "group-room-send");
    let sb2 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    let e2 = sb2[0].1["event_id"].as_str().unwrap().to_owned();
    assert_ne!(e2, e1);
    vcx_a.update(|_, cx| {
        let b = RoomBinding::new("local", "default", "r1");
        retire(None, &b, &e1, cx).unwrap();
    });
    reply(
        &mut vcx_b,
        sb2[0].0,
        Ok(json!({ "accepted": true, "client_event_id": e2 })),
    );
    let _ = drain(&mut rx);
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn stop_holds_pre_wire_send_and_fences_after_wire_send(cx: &mut TestAppContext) {
    let _live = Live::on();
    let dir = temp_dir("stop");
    let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.clone()));
        if cx.has_global::<crate::plugin_host::PluginHost>() {
            cx.remove_global::<crate::plugin_host::PluginHost>();
        }
        cx.update_global::<Pcg, _>(|g, _| g.0.set_send_gate(SendGate::Ask));
    });

    // 1. Send held behind middleware: Stop cancels before wire and emits 0 groups.send.
    type_in(win, &mut vcx, "hold me");
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    assert!(drain_method(&mut rx, gr::METHOD_GROUPS_SEND).is_empty());
    let asks = vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.take_asks()));
    assert_eq!(asks.len(), 1);
    upd(win, &mut vcx, |ws, cx| {
        assert!(stop_room_unguarded(ws, cx));
    });
    let rpcs = drain_all_sends_and_stops(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, gr::METHOD_GROUPS_STOP);
    reply(&mut vcx, rpcs[0].0, Ok(json!({ "cancelled": 0 })));
    let _ = drain(&mut rx);
    // Late middleware approval after Stop is ignored.
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.answer_ask(
                asks[0].seq,
                Answer::Send(Passed {
                    text: "hold me".into(),
                    ..Default::default()
                }),
            );
        });
    });
    vcx.run_until_parked();
    assert!(drain_method(&mut rx, gr::METHOD_GROUPS_SEND).is_empty());
    assert_eq!(box_text(win, &mut vcx), "hold me");
    upd(win, &mut vcx, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert!(a.pending_send.is_none());
        assert_eq!(
            a.send_hint.as_deref(),
            Some(strings::BOTS_CANONICAL_SEND_STOPPED)
        );
    });

    // 2. Open gate; Stop while groups.send is on the wire sends a second fresh cancel_id
    // once the send settles as confirmed (may have posted).
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.set_send_gate(SendGate::Open)));
    draw(win, &mut vcx);
    click(&mut vcx, "group-room-send");
    let s1 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    let e1 = s1[0].1["event_id"].as_str().unwrap().to_owned();
    upd(win, &mut vcx, |ws, cx| {
        assert!(stop_room_unguarded(ws, cx));
    });
    let st1 = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    assert_eq!(st1.len(), 1);
    let c1 = st1[0].1["cancel_id"].as_str().unwrap().to_owned();
    reply(&mut vcx, st1[0].0, Ok(json!({ "cancelled": 0 })));
    // Still stopping until the in-flight send settles!
    upd(win, &mut vcx, |ws, _| {
        assert!(ws.group_chats.active_room.as_ref().unwrap().stopping);
    });
    reply(
        &mut vcx,
        s1[0].0,
        Ok(json!({ "accepted": true, "client_event_id": e1 })),
    );
    let st2 = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    assert_eq!(st2.len(), 1);
    let c2 = st2[0].1["cancel_id"].as_str().unwrap().to_owned();
    assert_ne!(c2, c1, "post-send stop fence must use a fresh cancel_id");
    reply(&mut vcx, st2[0].0, Ok(json!({ "cancelled": 1 })));
    let _ = drain(&mut rx);
    upd(win, &mut vcx, |ws, _| {
        assert!(!ws.group_chats.active_room.as_ref().unwrap().stopping);
    });

    // 3. Stop while groups.send returns ADMITTED_NOTHING needs NO second stop.
    type_in(win, &mut vcx, "rejected");
    draw(win, &mut vcx);
    click(&mut vcx, "group-room-send");
    let s2 = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    upd(win, &mut vcx, |ws, cx| {
        assert!(stop_room_unguarded(ws, cx));
    });
    let st3 = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    assert_eq!(st3.len(), 1);
    reply(&mut vcx, s2[0].0, Err(format!("nope{ADMITTED_NOTHING}")));
    reply(&mut vcx, st3[0].0, Ok(json!({ "cancelled": 0 })));
    assert!(drain_method(&mut rx, gr::METHOD_GROUPS_STOP).is_empty());

    // 4. Stopping a RETRY while behind middleware must NOT decrement prior attempts (1 -> 1).
    draw(win, &mut vcx);
    click(&mut vcx, "group-room-send");
    let s_unc = drain_method(&mut rx, gr::METHOD_GROUPS_SEND);
    let e_unc = s_unc[0].1["event_id"].as_str().unwrap().to_owned();
    reply(&mut vcx, s_unc[0].0, Err("timeout".into()));
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.set_send_gate(SendGate::Ask)));
    draw(win, &mut vcx);
    click(&mut vcx, "group-room-send");
    upd(win, &mut vcx, |ws, cx| assert!(stop_room_unguarded(ws, cx)));
    let st_r = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    reply(&mut vcx, st_r[0].0, Ok(json!({ "cancelled": 0 })));
    let _ = drain(&mut rx);
    upd(win, &mut vcx, |ws, _| {
        let p = ws
            .group_chats
            .active_room
            .as_ref()
            .unwrap()
            .pending_send
            .as_ref()
            .unwrap();
        assert_eq!((p.event_id.as_str(), p.attempts), (e_unc.as_str(), 1));
    });
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.set_send_gate(SendGate::Open)));

    // 5. Unconfirmed Stop reuses its cancel_id on retry.
    upd(win, &mut vcx, |ws, cx| {
        assert!(stop_room_unguarded(ws, cx));
    });
    let st4 = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    let c4 = st4[0].1["cancel_id"].as_str().unwrap().to_owned();
    reply(&mut vcx, st4[0].0, Err("lost".into()));
    upd(win, &mut vcx, |ws, cx| {
        assert!(stop_room_unguarded(ws, cx));
    });
    let st5 = drain_method(&mut rx, gr::METHOD_GROUPS_STOP);
    assert_eq!(st5[0].1["cancel_id"], c4);
    reply(&mut vcx, st5[0].0, Ok(json!({ "cancelled": 1 })));
    let _ = drain(&mut rx);
    let _ = fs::remove_dir_all(&dir);
}

#[path = "group_chat_send_prop_tests.rs"]
mod prop;
