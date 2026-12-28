use super::*;
use gpui::AppContext;

#[gpui::test]
fn deleted_markers_bound_entries_and_windows_and_reset(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let ids: Vec<EntityId> = (0..=MAX_WINDOWS + 1)
        .map(|_| cx.update(|cx| cx.new(|_| ()).entity_id()))
        .collect();
    let (w0, w1, w2, mut map) = (ids[0], ids[1], ids[2], DeletedMap::new());
    let before = mutation_seq();
    record_deleted_into(&mut map, w0, 1, "  ", "s-0");
    assert!(was_deleted_in(&map, w0, 1, "default", "s-0", before));
    assert!(was_deleted_in(&map, w0, 1, "", "s-0", before));
    assert!(!was_deleted_in(&map, w0, 1, "other", "s-0", before));
    assert!(!was_deleted_in(&map, w0, 2, "default", "s-0", before));
    let after = mutation_seq();
    assert!(!was_deleted_in(&map, w0, 1, "default", "s-0", after));
    // Duplicate delete updates sequence without duplicating marker.
    record_deleted_into(&mut map, w0, 1, " default ", "s-0");
    assert_eq!(map[&w0].entries.len(), 1);
    assert!(was_deleted_in(&map, w0, 1, "default", "s-0", after));
    // Eviction beyond MAX_DELETED_MARKERS fails closed for older tokens only.
    for i in 1..=MAX_DELETED_MARKERS + 2 {
        record_deleted_into(&mut map, w0, 1, "default", &format!("s-{i}"));
    }
    assert_eq!(map[&w0].entries.len(), MAX_DELETED_MARKERS);
    assert!(was_deleted_in(&map, w0, 1, "default", "s-0", before));
    let fresh = mutation_seq();
    assert!(!was_deleted_in(&map, w0, 1, "default", "s-999", fresh));
    // New connection generation clears prior markers and evicted_seq.
    record_deleted_into(&mut map, w0, 2, "default", "s-new");
    assert_eq!(map[&w0].entries.len(), 1);
    assert_eq!(map[&w0].evicted_seq, 0);
    assert!(!was_deleted_in(&map, w0, 2, "default", "s-0", before));
    // Window cap evicts least recently updated window.
    map.clear();
    for &w in &ids[..=MAX_WINDOWS] {
        record_deleted_into(&mut map, w, 1, "default", "x");
    }
    assert!(map.len() == MAX_WINDOWS && !map.contains_key(&w0) && map.contains_key(&w1));
    record_deleted_into(&mut map, w1, 1, "default", "y");
    record_deleted_into(&mut map, ids[MAX_WINDOWS + 1], 1, "default", "z");
    assert!(map.len() == MAX_WINDOWS && map.contains_key(&w1) && !map.contains_key(&w2));
    // clear_window clears both undo stack and deleted markers.
    clear_window(w0);
    let t0 = mutation_seq();
    record_deleted(w0, 4, "default", "s-c");
    assert!(was_deleted_since(w0, 4, "default", "s-c", t0));
    clear_window(w0);
    assert!(!was_deleted_since(w0, 4, "default", "s-c", t0));
    // attach_undo_action falls back to CMD_UNDO_ARCHIVE only for blank toast IDs.
    for blank in ["", "   "] {
        let t = attach_undo_action(ToastItem::new(blank, "Archived", Tone::Success));
        assert_eq!(t.action_command.as_deref(), Some(CMD_UNDO_ARCHIVE));
    }
    let scoped = attach_undo_action(ToastItem::new("toast-9", "Archived", Tone::Success));
    assert_eq!(
        scoped.action_command.as_deref(),
        Some("cmd:undo-archive:toast-9")
    );
}

#[gpui::test]
fn undo_toast_dismissals_cancel_armed_toast_ttl(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::{Client, NotificationEvent, NotificationTone};
    use wings_sidebar::model::SidebarAction;

    use super::tests::{MockServer, Reply, SNAP_JSON, bind_http, wait_until};
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};

    install_test_guards();
    let (ok, snap) = (
        || Reply::new("200 OK", r#"{"ok":true}"#),
        || Reply::new("200 OK", SNAP_JSON),
    );
    let (gated, rel) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let srv = MockServer::start(vec![
        snap(),
        ok(),
        Reply::new("404 Not Found", ""),
        snap(),
        gated,
        snap(),
        ok(),
    ]);
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let sid_fix = base.create_new_chat(None);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ClientGlobal(cli));
    });
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();

    let arm = |ws: &mut WingsWorkspace, key: &str, cx: &mut Context<WingsWorkspace>| {
        let tid = format!("gw:{key}");
        let ev = NotificationEvent::Show {
            id: Some(key.into()),
            title: "Archived".into(),
            message: None,
            tone: NotificationTone::Info,
            duration_ms: Some(1_000),
            session_id: None,
        };
        crate::toast_ttl::apply(ws, vec![ev], &[], cx, |ws, _, _, _| {
            ws.shell
                .push_toast(ToastItem::new(&tid, "Archived", Tone::Success));
            true
        });
        tid
    };
    let assert_ttl_cancelled = |vcx: &mut gpui::VisualTestContext, tid: &str, label: &str| {
        let t = tid.to_owned();
        win.update(vcx, |ws, _, _| {
            assert!(
                !ws.shell.toasts.iter().any(|x| x.id == t),
                "{label}: present"
            );
            ws.shell.toasts.clear();
            ws.shell
                .push_toast(ToastItem::new(&t, "Reborn", Tone::Neutral));
        })
        .expect("reinsert");
        vcx.background_executor
            .advance_clock(Duration::from_millis(1_500));
        vcx.run_until_parked();
        let kept = win
            .read_with(vcx, |ws, _| ws.shell.toasts.iter().any(|x| x.id == tid))
            .expect("read");
        assert!(kept, "{label}: stale TTL fired");
    };

    // Control: an uncancelled 1000ms TTL toast fires after 1500ms.
    let t_ctrl = win
        .update(&mut vcx, |ws, _, cx| arm(ws, "u-ctrl", cx))
        .expect("arm ctrl");
    vcx.background_executor
        .advance_clock(Duration::from_millis(1_500));
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| !ws
            .shell
            .toasts
            .iter()
            .any(|t| t.id == t_ctrl))
            .expect("ctrl read")
    );

    let (eid, t_del) = win
        .update(&mut vcx, |ws, _, cx| {
            let eid = cx.entity_id();
            clear_window(eid);
            assert!(!dismiss_undo_toast(ws, "", cx));
            // 1. remove_archive_undo_session (widened `&mut Context<Self>`).
            let tid = arm(ws, "u-del", cx);
            let mut e = ArchiveUndoEntry::live("s-del".into(), "default".into(), 0);
            e.is_live = false;
            e.toast_id = tid.clone();
            push_entry(eid, e);
            ws.remove_archive_undo_session("default", "s-del", cx);
            (eid, tid)
        })
        .expect("remove_archive_undo_session");
    assert_ttl_cancelled(&mut vcx, &t_del, "remove_archive_undo_session");

    // 2. Fixture undo_archived_toast.
    let t_fix = win
        .update(&mut vcx, |ws, _, cx| {
            let tid = arm(ws, "u-fix", cx);
            let snap = take_fixture_session(ws, &sid_fix).expect("snap");
            let mut ef = ArchiveUndoEntry::fixture(sid_fix.clone(), "default".into(), 0, snap);
            ef.toast_id = tid.clone();
            push_entry(eid, ef);
            undo_archived_toast(ws, &tid, cx);
            tid
        })
        .expect("fixture undo");
    assert_ttl_cancelled(&mut vcx, &t_fix, "fixture undo");

    // 3. Already-evicted toast still cancels TTL.
    let t_evict = win
        .update(&mut vcx, |ws, _, cx| {
            let tid = arm(ws, "u-evict", cx);
            ws.shell.toasts.clear();
            assert!(!dismiss_undo_toast(ws, &tid, cx));
            tid
        })
        .expect("evicted");
    assert_ttl_cancelled(&mut vcx, &t_evict, "evicted toast");

    // 4-7. Live undo Ok, 404, was_deleted_since, and live UnarchiveSession (sequential).
    let wait_gone = |vcx: &mut gpui::VisualTestContext, tid: &str| {
        let t = tid.to_owned();
        wait_until(vcx, |c| {
            win.read_with(c, |ws, _| !ws.shell.toasts.iter().any(|x| x.id == t))
                .expect("read")
        });
    };
    let arm_live =
        |ws: &mut WingsWorkspace, sid: &str, key: &str, cx: &mut Context<WingsWorkspace>| {
            let tid = arm(ws, key, cx);
            let mut e = ArchiveUndoEntry::live(sid.into(), "default".into(), 2);
            e.toast_id = tid.clone();
            push_entry(eid, e);
            tid
        };
    let t_ok = win
        .update(&mut vcx, |ws, _, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.live.connection_generation = 2;
            bind_http(ws, &srv.url, "tok");
            let tid = arm_live(ws, "s-ok", "u-ok", cx);
            undo_archived_toast(ws, &tid, cx);
            tid
        })
        .expect("live undo ok");
    wait_gone(&mut vcx, &t_ok);
    assert_ttl_cancelled(&mut vcx, &t_ok, "live undo ok");

    let t_404 = win
        .update(&mut vcx, |ws, _, cx| {
            let tid = arm_live(ws, "s-404", "u-404", cx);
            undo_archived_toast(ws, &tid, cx);
            tid
        })
        .expect("live undo 404");
    wait_gone(&mut vcx, &t_404);
    assert_ttl_cancelled(&mut vcx, &t_404, "live undo 404");

    let t_gone = win
        .update(&mut vcx, |ws, _, cx| {
            let tid = arm_live(ws, "s-gone", "u-gone", cx);
            undo_archived_toast(ws, &tid, cx);
            tid
        })
        .expect("live undo gone");
    srv.skip_pair();
    srv.skip_pair();
    let _ = srv.next_req();
    record_deleted(eid, 2, "default", "s-gone");
    let _ = rel.send(());
    wait_gone(&mut vcx, &t_gone);
    assert_ttl_cancelled(&mut vcx, &t_gone, "live undo deleted_since");

    let t_un = win
        .update(&mut vcx, |ws, w, cx| {
            let tid = arm_live(ws, "s-un", "u-un", cx);
            ws.handle_sidebar_action(SidebarAction::UnarchiveSession("s-un".into()), w, cx);
            tid
        })
        .expect("live unarchive");
    wait_gone(&mut vcx, &t_un);
    assert_ttl_cancelled(&mut vcx, &t_un, "live unarchive");
    srv.finish();
    clear_window(eid);
}
