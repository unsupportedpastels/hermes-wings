//! Integration seam tests for milestone 14 step 7 (`roomperf2` × multi-window × `panels2` drops).

use gpui::{TestAppContext, VisualTestContext, point, px, size};
use serde_json::{Value, json};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

use super::super::attachments;
use super::{Live, Ws, draw, mixed_ev, room, upd};

#[gpui::test]
fn int14_s7_two_windows_same_room_keep_separate_heights_scroll_and_drop_insert(
    cx: &mut TestAppContext,
) {
    let _live = Live::on();
    let events: Value = Value::Array((1..=80).map(|s| mixed_ev(s, 8)).collect());
    let (w1, mut v1, mut rx) = room(cx, json!({ "running": true }), events);
    v1.simulate_resize(size(px(1200.0), px(800.0)));
    draw(w1, &mut v1);

    let w2 = cx.add_window(|_, cx| {
        let mut lw = crate::fixture_loader::LoadedWorkspace::empty(Some("fixture".into()));
        lw.is_online = true;
        Ws::from_loaded(
            lw,
            crate::workspace::ConnectionMode::Connected,
            crate::RuntimeOptions::default(),
            cx,
        )
    });
    let mut v2 = VisualTestContext::from_window(w2.into(), cx);
    v2.simulate_resize(size(px(760.0), px(800.0)));
    let (key, r_meta, drv, evs) = w1
        .read_with(&v1, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            (
                a.room_key.clone(),
                a.room.clone(),
                a.state_meta.driver_status.clone(),
                a.events.clone(),
            )
        })
        .unwrap();
    w2.update(&mut v2, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("main-keep", cx));
        ws.workspace.composer.text = "main-keep".into();
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: key.clone(),
            room_id: "r1".into(),
            name: "Ops".into(),
            member_count: 2,
            is_canonical: true,
            ..Default::default()
        });
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom(key),
            w,
            cx,
        );
        let a = ws.group_chats.active_room.as_mut().unwrap();
        (a.room, a.state_meta.driver_status) = (r_meta, drv);
        (a.state_meta.loaded, a.loading, a.journal_restored) = (true, false, true);
        a.events = evs;
        cx.notify();
    })
    .unwrap();
    draw(w2, &mut v2);
    let y2_before = w2
        .read_with(&v2, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .handle()
                .offset()
                .y
        })
        .unwrap();

    // Closing the room in w1 saves scroll & measured heights only for w1.
    upd(w1, &mut v1, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        a.scroll.handle().set_offset(point(px(0.0), px(-280.0)));
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
    });
    w1.read_with(&v1, |ws, _| {
        assert_eq!(ws.group_chats.saved_scroll.len(), 1);
        assert_eq!(ws.group_chats.saved_heights.len(), 1);
    })
    .unwrap();
    w2.read_with(&v2, |ws, _| {
        assert!(ws.group_chats.saved_scroll.is_empty());
        assert!(ws.group_chats.saved_heights.is_empty());
        assert_eq!(
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .handle()
                .offset()
                .y,
            y2_before
        );
    })
    .unwrap();

    // Atomic drop validation + upload in w2 coexist with insert_block without touching 1:1 draft.
    let dir = std::env::temp_dir().join(format!("wings-s7-drop-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    let (ok_file, sub) = (dir.join("note.txt"), dir.join("folder"));
    std::fs::write(&ok_file, b"hello").unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    while rx.try_recv().is_ok() {}
    w2.update(&mut v2, |ws, w, cx| {
        let rg = ws.group_chats.active_room.as_ref().unwrap().room_gen;
        assert!(!attachments::drop_paths(
            ws,
            rg,
            vec![ok_file.clone(), sub],
            cx
        ));
        assert!(ws.insert_block("from-panel-1", w, cx));
        assert!(attachments::drop_paths(ws, rg, vec![ok_file], cx));
        assert!(ws.insert_block("from-panel-2", w, cx));
    })
    .unwrap();
    w2.read_with(&v2, |ws, cx| {
        let txt = ws
            .group_chats
            .room_input()
            .unwrap()
            .read(cx)
            .text()
            .to_owned();
        assert!(
            txt.contains("from-panel-1") && txt.contains("from-panel-2"),
            "{txt:?}"
        );
        assert_eq!(ws.composer_input.read(cx).text(), "main-keep");
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
