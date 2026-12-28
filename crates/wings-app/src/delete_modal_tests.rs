use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gpui::VisualTestContext;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};
use wings_sidebar::model::SidebarAction;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn read_request_line(stream: &mut impl Read) -> String {
    let (mut buf, mut tmp) = (Vec::new(), [0u8; 1024]);
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let Ok(n) = stream.read(&mut tmp) else { break };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[gpui::test]
fn delete_state_with_profile_pins_profile_across_switch_and_keeps_new_compat(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let legacy = DeleteSessionState::new("s1".into(), "One".into());
    assert_eq!(legacy.profile, None);
    assert_eq!(legacy.resolved_profile("ops"), "ops");

    let pinned = DeleteSessionState::with_profile("s1".into(), "One".into(), "ops".into());
    assert_eq!(pinned.profile.as_deref(), Some("ops"));
    assert_eq!(pinned.resolved_profile("default"), "ops");

    let blank = DeleteSessionState::with_profile("s1".into(), "One".into(), String::new());
    assert_eq!(blank.resolved_profile("ops"), "");

    // Fixture mode: modal pins `ops` at open time and leaves `default` untouched after switch.
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    base.active_profile = "ops".into();
    let sid_ops = base.create_new_chat(None);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.active_profile = "default".into();
        let sid_def = ws.workspace.create_new_chat(Some(&mut ws.shell));
        ws.workspace.active_profile = "ops".into();
        ws.handle_sidebar_action(SidebarAction::ArchiveSession(sid_ops.clone()), w, cx);
        let ops_toast = ws.shell.toasts.last().expect("ops toast").id.clone();
        ws.workspace.active_profile = "default".into();
        ws.handle_sidebar_action(SidebarAction::ArchiveSession(sid_def.clone()), w, cx);
        let def_toast = ws.shell.toasts.last().expect("def toast").id.clone();

        ws.workspace.active_profile = "ops".into();
        ws.begin_delete_session(&sid_ops, w, cx);
        assert_eq!(
            ws.delete.as_ref().and_then(|d| d.profile.as_deref()),
            Some("ops")
        );
        ws.workspace.active_profile = "default".into();
        ws.confirm_delete_session(Some(w), cx);
        assert!(ws.delete.is_none());
        assert!(!ws.shell.toasts.iter().any(|t| t.id == ops_toast));
        assert!(ws.shell.toasts.iter().any(|t| t.id == def_toast));

        // Legacy `new()` without profile falls back to active_profile.
        ws.delete = Some(DeleteSessionState::new(sid_def, "Def".into()));
        ws.confirm_delete_session(Some(w), cx);
        assert!(!ws.shell.toasts.iter().any(|t| t.id == def_toast));

        // `finish_live_delete` ignores mismatched profile while matching `sid` is busy.
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.connection_generation = 7;
        let mut st = DeleteSessionState::with_profile("shared".into(), "S".into(), "other".into());
        st.busy = true;
        ws.delete = Some(st);
        finish_live_delete(ws, 7, "ops", "shared", Some(Ok(())), cx);
        assert!(matches_busy(&ws.delete, "shared"));
        finish_live_delete(ws, 7, "other", "shared", Some(Ok(())), cx);
        assert!(ws.delete.is_none());
    })
    .expect("fixture and guard assertions");
}

#[gpui::test]
fn live_delete_sends_pinned_profile_after_active_profile_changes(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen);
    let srv = thread::spawn(move || {
        for (status, body) in [
            ("200 OK", r#"{"revision":3}"#),
            ("200 OK", r#"{"ok":true}"#),
        ] {
            let (mut s, _) = ln.accept().expect("accept");
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            seen_bg
                .lock()
                .expect("lock")
                .push(read_request_line(&mut s));
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let opts = RuntimeOptions::default();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let mut base = LoadedWorkspace::empty(None);
    base.active_profile = "ops".into();
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            token: "tok".into(),
            ..Default::default()
        }));
        ws.begin_delete_session("sess-ops", w, cx);
        ws.workspace.active_profile = "default".into();
        ws.confirm_delete_session(Some(w), cx);
        assert!(matches_busy(&ws.delete, "sess-ops"));
    })
    .expect("confirm live delete");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        vcx.run_until_parked();
        if win.read_with(&vcx, |ws, _| ws.delete.is_none()).unwrap() {
            break;
        }
        assert!(Instant::now() < deadline, "live delete did not finish");
        thread::sleep(Duration::from_millis(5));
    }
    srv.join().expect("server");
    let reqs = seen.lock().expect("lock");
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0].contains("/api/sessions/sess-ops/mutation-snapshot?profile=ops"),
        "{}",
        reqs[0]
    );
    assert!(
        reqs[1].starts_with("DELETE /api/sessions/sess-ops?profile=ops&"),
        "{}",
        reqs[1]
    );
}

#[gpui::test]
fn fixture_delete_removes_non_selected_agent_chat_and_preserves_siblings(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let path = format!(
        "{}/../../fixtures/golden-state.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let base = LoadedWorkspace::load_from_path(path.as_ref()).expect("fixture");
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let has_row = |clusters: &[wings_sidebar::model::BranchClusterModel], id: &str| {
        clusters
            .iter()
            .any(|c| c.parent.id == id || c.children.iter().any(|ch| ch.id == id))
    };
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.active_profile, "primary-agent");
        assert_eq!(
            ws.workspace
                .sessions
                .get("bot-chat-001")
                .map(|r| r.profile.as_str()),
            Some("bot-agent")
        );
        assert!(
            ws.workspace
                .sidebar
                .agent_clusters
                .get("bot-agent")
                .is_some_and(|c| has_row(c, "bot-chat-001"))
        );
        assert!(
            ws.workspace
                .agent("bot-agent")
                .is_some_and(|a| has_row(&a.clusters, "bot-chat-001"))
        );

        ws.begin_delete_session("bot-chat-001", w, cx);
        assert_eq!(
            ws.delete.as_ref().and_then(|d| d.profile.as_deref()),
            Some("bot-agent")
        );
        ws.confirm_delete_session(Some(w), cx);
        assert!(ws.delete.is_none());
        assert!(!ws.workspace.sessions.contains_key("bot-chat-001"));
        assert!(
            ws.workspace
                .sidebar
                .agent_clusters
                .get("bot-agent")
                .is_some_and(|c| !has_row(c, "bot-chat-001"))
        );
        assert!(
            ws.workspace
                .agent("bot-agent")
                .is_some_and(|a| !has_row(&a.clusters, "bot-chat-001"))
        );
        assert!(ws.workspace.sessions.contains_key("bot-chat-002"));
        assert!(ws.workspace.sessions.contains_key("chat-rich"));
        assert_eq!(ws.workspace.active_profile, "primary-agent");
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some("Deleted chat")
        );

        // Pinning to the owning agent also survives switching active_profile before confirm.
        ws.begin_delete_session("bot-chat-002", w, cx);
        ws.workspace.active_profile = "secondary-agent".into();
        ws.confirm_delete_session(Some(w), cx);
        assert!(!ws.workspace.sessions.contains_key("bot-chat-002"));
        assert!(ws.workspace.sessions.contains_key("scout-chat-001"));
    })
    .expect("non-selected agent fixture delete");
}
