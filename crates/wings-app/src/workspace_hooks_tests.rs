use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext, point, px};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Session};
use wings_shell::model::NavDestination;
use wings_sidebar::model::{SidebarAction as SA, SidebarContextMenu};

use super::archive_undo;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_project::live_project_glue::{DIRTY_REFRESH_DEBOUNCE, drain_dirty_changes_at};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn start_counting_archived_server() -> (String, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let _ = ln.set_nonblocking(true);
    let url = format!("http://{}", ln.local_addr().expect("addr"));
    let count = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (c_bg, s_bg) = (Arc::clone(&count), Arc::clone(&stop));
    thread::spawn(move || {
        while !s_bg.load(Ordering::Relaxed) {
            match ln.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let (mut raw, mut buf) = (Vec::new(), [0u8; 2048]);
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        let Ok(n) = s.read(&mut buf) else { break };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let line = String::from_utf8_lossy(&raw)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let body = if line.starts_with("GET /api/profiles/sessions?") {
                        let k = c_bg.fetch_add(1, Ordering::SeqCst) + 1;
                        json!({"sessions": [{"id": format!("arch-{k}"), "title": format!("A{k}"), "archived": true}], "total": 1}).to_string()
                    } else {
                        r#"{"ok":true}"#.to_owned()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    (url, count, stop)
}

fn wait_settled_gt(
    win: gpui::WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    count: &AtomicUsize,
    prev: usize,
    label: &str,
) -> usize {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut saw_gt_at: Option<Instant> = None;
    loop {
        vcx.run_until_parked();
        let cur = count.load(Ordering::SeqCst);
        if cur > prev {
            saw_gt_at.get_or_insert_with(Instant::now);
        }
        let ids: Vec<String> = win
            .read_with(vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .clusters
                    .iter()
                    .map(|c| c.parent.id.clone())
                    .collect()
            })
            .expect("read");
        if cur > prev && ids.iter().any(|id| *id == format!("arch-{cur}")) {
            return cur;
        }
        // Only after the hook already sent a request (`cur > prev`), re-project if a
        // parallel test's unscoped `invalidate_archived_cache()` dropped our in-flight reply.
        if let Some(at) = saw_gt_at
            && at.elapsed() >= Duration::from_millis(250)
        {
            saw_gt_at = Some(Instant::now());
            let _ = win.update(vcx, |ws, _, cx| ws.project_client_now(cx));
        }
        assert!(
            Instant::now() < deadline,
            "no settled refetch after {label} (prev={prev}, cur={cur}, ids={ids:?})"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn archived_cache_invalidates_on_delete_rename_restore_and_sessions_changed(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (url, count, stop) = start_counting_archived_server();
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.connect(Connection {
        url: url.clone(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    cli.phase = Phase::Online;
    cli.sessions.push(Session {
        id: "active-1".into(),
        title: "Active".into(),
        detail: String::new(),
        busy: false,
        active_at: 10.0,
    });
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(cli));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            token: "tok".into(),
            ..Default::default()
        }));
        ws.live.last_phase = Some(Phase::Online);
        ws.handle_sidebar_action(SA::ToggleShowArchived, w, cx);
    })
    .expect("enable show_archived");
    let c1 = wait_settled_gt(win, &mut vcx, &count, 0, "initial toggle");

    win.update(&mut vcx, |ws, _, cx| {
        // Delete/archive of an archived row absent from `client.sessions`.
        ws.apply_live_session_delete("default", "arch-1", cx);
    })
    .expect("delete");
    let c2 = wait_settled_gt(win, &mut vcx, &count, c1, "delete/archive");

    win.update(&mut vcx, |ws, _, cx| {
        ws.apply_live_session_title("default", "arch-1", "Renamed", cx);
    })
    .expect("rename");
    let c3 = wait_settled_gt(win, &mut vcx, &count, c2, "rename");

    win.update(&mut vcx, |ws, _, cx| {
        // Unarchive/undo on a non-active profile does not bump active `client.sessions`.
        archive_undo::refresh_restored_live_session(ws, "ops", cx);
    })
    .expect("restore/undo");
    let c4 = wait_settled_gt(win, &mut vcx, &count, c3, "restore/undo");

    let now = Instant::now() + DIRTY_REFRESH_DEBOUNCE;
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.mail.dirty = true);
        drain_dirty_changes_at(ws, false, now, w, cx);
    })
    .expect("sessions.changed");
    let _ = wait_settled_gt(win, &mut vcx, &count, c4, "sessions.changed");
    stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn bypassing_sidebar_actions_close_filter_menu_while_filter_and_ctx_dismiss_keep_it(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let d = env!("CARGO_MANIFEST_DIR");
    let p = format!("{d}/../../fixtures/golden-state.json");
    let base = LoadedWorkspace::load_from_path(p.as_ref()).expect("fixture");
    let opts = RuntimeOptions::default();
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(cli));
    });
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let check_closes = |ws: &mut WingsWorkspace,
                            w: &mut gpui::Window,
                            cx: &mut gpui::Context<WingsWorkspace>,
                            act: SA,
                            label: &str| {
            ws.delete = None;
            ws.rename = None;
            ws.shell.active_nav = NavDestination::Chats;
            ws.workspace.sidebar.filter.menu_open = true;
            ws.handle_sidebar_action(act, w, cx);
            assert!(
                !ws.workspace.sidebar.filter.menu_open,
                "{label} left filter menu open"
            );
        };
        let sid = "chat-rich".to_owned();
        for (act, label) in [
            (SA::NewAgent, "NewAgent"),
            (SA::BranchSession(sid.clone()), "BranchSession"),
            (SA::SelectSession(sid.clone()), "SelectSession fixture"),
            (SA::NewChat, "NewChat fixture"),
            (SA::SelectAgent("bot-agent".into()), "SelectAgent fixture"),
            (SA::SelectAgent("missing-agent".into()), "SelectAgent miss"),
            (
                SA::NewChatForAgent("primary-agent".into()),
                "NewChatForAgent fixture",
            ),
            (SA::RenameSession(sid.clone()), "RenameSession"),
            (SA::DeleteSession(sid.clone()), "DeleteSession"),
            (SA::OpenSessionInNewTab(sid.clone()), "OpenSessionInNewTab"),
            (
                SA::OpenSessionInNewWindow(sid.clone()),
                "OpenSessionInNewWindow",
            ),
            (SA::CopySessionId(sid.clone()), "CopySessionId"),
            (SA::ToggleUnread(String::new()), "ToggleUnread empty"),
            (SA::ArchiveSession(sid.clone()), "ArchiveSession fixture"),
            (
                SA::UnarchiveSession(sid.clone()),
                "UnarchiveSession fixture",
            ),
            (SA::ExportSession(sid.clone()), "ExportSession"),
        ] {
            check_closes(ws, w, cx, act, label);
        }

        // Live-mode paths that bypass `SidebarState::apply`.
        ws.connection_mode = ConnectionMode::Connected;
        ws.secondary.upstream().set_connection(None);
        for (act, label) in [
            (SA::TogglePin(sid.clone()), "TogglePin live no http"),
            (SA::SelectSession(sid.clone()), "SelectSession live"),
            (SA::NewChat, "NewChat live"),
            (SA::SelectAgent("primary-agent".into()), "SelectAgent live"),
            (
                SA::NewChatForAgent("primary-agent".into()),
                "NewChatForAgent live",
            ),
            (SA::ArchiveSession(sid.clone()), "ArchiveSession live"),
            (SA::UnarchiveSession(sid), "UnarchiveSession live"),
        ] {
            check_closes(ws, w, cx, act, label);
        }

        // `DismissContextMenu` and filter toggles keep `filter.menu_open` open.
        ws.workspace.sidebar.filter.menu_open = true;
        ws.workspace.sidebar.context_menu = Some(SidebarContextMenu {
            session_id: "s".into(),
            pinned: false,
            archived: false,
            anchor: point(px(1.0), px(1.0)),
        });
        ws.handle_sidebar_action(SA::DismissContextMenu, w, cx);
        assert!(ws.workspace.sidebar.context_menu.is_none());
        assert!(ws.workspace.sidebar.filter.menu_open);

        ws.handle_sidebar_action(SA::ToggleHideMessaging, w, cx);
        assert!(ws.workspace.sidebar.filter.menu_open);
    })
    .expect("A16 sidebar filter menu assertions");
}
