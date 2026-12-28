use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gpui::{Modifiers, MouseButton, VisualTestContext as Vcx, WindowHandle, point, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_i18n::generated::strings as s;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};
use wings_protocol::sidebar_model::SidebarSession;
use wings_shell::model::ToastTone;
use wings_sidebar::filter::SidebarStatusBucket;
use wings_sidebar::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, SidebarAction as SA, session_drag as sd,
};

use super::*;
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

fn open_ws(
    cx: &mut gpui::TestAppContext,
    mode: ConnectionMode,
    cli: Option<Client>,
) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    wings_platform::deny_real_web_view();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(ClientGlobal(c));
        }
    });
    cx.add_window(|_, cx| WingsWorkspace::from_loaded(Lw::empty(None), mode, opts, cx))
}

fn chat_row(id: &str, profile: Option<&str>, conn_id: Option<&str>, pinned: bool) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("Chat {id}"),
        profile: profile.map(str::to_owned),
        connection_id: conn_id.map(str::to_owned),
        pinned,
        ..ChatRowModel::default()
    }
}

fn read_http_request(stream: &mut impl Read) -> (String, String) {
    let (mut buf, mut tmp) = (Vec::new(), [0u8; 2048]);
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        if let Some(end) = header_end
            && buf.len() >= end + content_len
        {
            break;
        }
        let Ok(n) = stream.read(&mut tmp) else { break };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&buf[..pos]);
            for line in head.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            header_end = Some(pos + 4);
        }
    }
    let end = header_end.unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..end]);
    let req_line = head.lines().next().unwrap_or_default().to_owned();
    let body = String::from_utf8_lossy(&buf[end..]).into_owned();
    (req_line, body)
}

#[gpui::test]
fn empty_pinned_shelf_mounts_on_session_drag_and_pins_first_row(cx: &mut gpui::TestAppContext) {
    let win = open_ws(cx, ConnectionMode::Fixture, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.workspace.active_profile = "default".into();
        ws.workspace.connection_id = "local".into();
        ws.workspace.sidebar.connection_id = Some("local".into());
        ws.workspace.sidebar.selected_agent = Some("default".into());
        ws.workspace.sidebar.agents = vec![AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            selected: true,
            ..AgentCardModel::default()
        }];
        ws.workspace
            .sidebar
            .clusters
            .push(BranchClusterModel::leaf(chat_row(
                "s-1",
                Some("default"),
                Some("local"),
                false,
            )));
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("sidebar-pinned").is_none());
    assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());

    let row_bounds = vcx.debug_bounds("sidebar-chat-row-s-1").unwrap();
    let start = row_bounds.center();
    let lift = point(start.x, start.y + px(12.0));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(lift, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();

    let shelf = vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).unwrap();
    assert!(shelf.size.height >= px(sd::EMPTY_PIN_SHELF_MIN_H_PX));
    assert!(shelf.size.width > px(0.0));

    // Releasing outside the shelf cancels the drag and hides the shelf without pinning.
    let outside = point(shelf.center().x, shelf.bottom() + px(180.0));
    vcx.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.sidebar.pinned.is_empty())
            .unwrap()
    );

    // Dropping onto the shelf pins the first session and hides the empty shelf.
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(lift, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();
    let shelf = vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).unwrap();
    vcx.simulate_mouse_move(shelf.center(), Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(shelf.center(), MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.sidebar.pinned.len(), 1);
        assert_eq!(ws.workspace.sidebar.pinned[0].id, "s-1");
    })
    .unwrap();

    // Active search or status filter suppresses the empty pin shelf during a drag.
    for set_filter in [true, false] {
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.sidebar.pinned.clear();
            ws.workspace.sidebar.clusters[0].parent.pinned = false;
            ws.workspace.sidebar.search_query = if set_filter { "Chat".into() } else { "".into() };
            ws.workspace.sidebar.filter.status_filter = if set_filter {
                Vec::new()
            } else {
                vec![SidebarStatusBucket::Working]
            };
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(lift, Some(MouseButton::Left), Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());
        vcx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    }

    // Dragging an agent card or a different-machine row does not reveal the empty pin shelf.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.search_query.clear();
        ws.workspace.sidebar.filter.status_filter.clear();
        ws.workspace.sidebar.clusters[0].parent.connection_id = Some("remote-node".into());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(lift, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());
    vcx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    let agent_card = vcx.debug_bounds("portal-agent-card-default").unwrap();
    let card_start = agent_card.center();
    vcx.simulate_mouse_down(card_start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(card_start.x, card_start.y + px(12.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(sd::EMPTY_PIN_SHELF_SELECTOR).is_none());
    vcx.simulate_mouse_up(card_start, MouseButton::Left, Modifiers::none());
}

#[gpui::test]
fn cross_profile_pin_drag_unpins_only_owner_profile_and_sends_owner_http(
    cx: &mut gpui::TestAppContext,
) {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_bg = Arc::clone(&seen);
    let srv = thread::spawn(move || {
        for (status, body) in [
            ("200 OK", r#"{"revision":7}"#),
            ("200 OK", r#"{"ok":true}"#),
        ] {
            let (mut stream, _) = ln.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            seen_bg.lock().unwrap().push(read_http_request(&mut stream));
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, ConnectionMode::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.workspace.is_online = true;
        ws.workspace.active_profile = "default".into();
        ws.workspace.connection_id = "local".into();
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            token: "tok".into(),
            ..Connection::default()
        }));
        ws.live
            .cached_pinned
            .insert("default".into(), HashSet::from(["shared".into()]));
        ws.live.cached_pinned.insert(
            "ops".into(),
            HashSet::from(["ops-pin".into(), "shared".into()]),
        );
        ws.workspace.sidebar.connection_id = Some("local".into());
        ws.workspace.sidebar.selected_agent = Some("default".into());
        ws.workspace.sidebar.agents = vec![AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            selected: true,
            ..AgentCardModel::default()
        }];
        ws.workspace.sidebar.pinned = vec![
            chat_row("ops-pin", Some("ops"), Some("local"), true),
            chat_row("shared", Some("default"), Some("local"), true),
        ];
        ws.workspace.sidebar.clusters = vec![BranchClusterModel::leaf(chat_row(
            "def-chat",
            Some("default"),
            Some("local"),
            false,
        ))];
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    let from = vcx
        .debug_bounds("sidebar-chat-row-ops-pin")
        .unwrap()
        .center();
    let to = vcx
        .debug_bounds("sidebar-chat-row-def-chat")
        .unwrap()
        .center();
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(from.x, from.y + px(8.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());

    for _ in 0..3_000 {
        vcx.run_until_parked();
        if seen.lock().unwrap().len() >= 2 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    srv.join().unwrap();
    vcx.run_until_parked();

    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0]
            .0
            .contains("/api/sessions/ops-pin/mutation-snapshot?profile=ops"),
        "unexpected snapshot request: {}",
        reqs[0].0
    );
    assert!(
        reqs[1].0.starts_with("PATCH /api/sessions/ops-pin "),
        "unexpected patch line: {}",
        reqs[1].0
    );
    let patch_body: serde_json::Value = serde_json::from_str(&reqs[1].1).unwrap();
    assert_eq!(patch_body["profile"].as_str(), Some("ops"));
    assert_eq!(patch_body["pinned"].as_bool(), Some(false));

    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.active_profile, "default");
        assert!(!ws.live.cached_pinned["ops"].contains("ops-pin"));
        assert!(ws.live.cached_pinned["ops"].contains("shared"));
        assert!(ws.live.cached_pinned["default"].contains("shared"));
    })
    .unwrap();
}

#[gpui::test]
fn cross_profile_pin_helpers_seed_uncached_meta_and_rollback_owner_only(
    cx: &mut gpui::TestAppContext,
) {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let srv = thread::spawn(move || {
        for (status, body) in [
            ("200 OK", r#"{"revision":2}"#),
            ("500 Internal Server Error", r#"{"error":"boom"}"#),
        ] {
            let (mut stream, _) = ln.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = read_http_request(&mut stream);
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, ConnectionMode::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.active_profile = "default".into();
        ws.workspace.connection_id = "local".into();
        ws.workspace.sidebar.connection_id = Some("local".into());
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            token: "tok".into(),
            ..Connection::default()
        }));
        ws.live
            .cached_pinned
            .insert("default".into(), HashSet::from(["def-only".into()]));
        ws.live.dirty_refresh.session_meta.replace(
            "ops",
            vec![
                SidebarSession {
                    id: "ops-1".into(),
                    pinned: true,
                    profile: Some("ops".into()),
                    ..SidebarSession::default()
                },
                SidebarSession {
                    id: "ops-keep".into(),
                    pinned: true,
                    profile: Some("ops".into()),
                    ..SidebarSession::default()
                },
            ],
        );
        ws.workspace.sidebar.pinned = vec![chat_row("ops-1", Some("ops"), Some("local"), true)];

        // Without a cached_pinned entry, `ops` resolves from sidebar/meta and stays pinned=true.
        assert_eq!(
            lp::resolve_pin_owner_profile(ws, "ops-1", false, None),
            "ops"
        );
        assert!(lp::is_live_session_pinned(ws, "ops", "ops-1"));
        assert!(lp::is_live_session_pinned(ws, "ops", "ops-keep"));

        // Explicit drag profile overrides active-profile collision.
        assert_eq!(
            lp::resolve_pin_owner_profile(ws, "def-only", false, Some("ops")),
            "ops"
        );

        // Unpinning `ops-1` optimistically seeds `ops-keep` from session_meta; 500 rolls back `ops` only.
        ws.handle_sidebar_action(
            SA::SetPinned {
                session_id: "ops-1".into(),
                pinned: false,
            },
            w,
            cx,
        );
        assert!(!ws.live.cached_pinned["ops"].contains("ops-1"));
        assert!(ws.live.cached_pinned["ops"].contains("ops-keep"));
        assert_eq!(
            ws.live.cached_pinned["default"],
            HashSet::from(["def-only".into()])
        );
    })
    .unwrap();

    srv.join().unwrap();
    for _ in 0..3_000 {
        vcx.run_until_parked();
        let rolled_back = win
            .read_with(&vcx, |ws, _| {
                ws.live
                    .cached_pinned
                    .get("ops")
                    .is_some_and(|set| set.contains("ops-1"))
            })
            .unwrap();
        if rolled_back {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    win.read_with(&vcx, |ws, _| {
        assert!(ws.live.cached_pinned["ops"].contains("ops-1"));
        assert!(ws.live.cached_pinned["ops"].contains("ops-keep"));
        assert_eq!(
            ws.live.cached_pinned["default"],
            HashSet::from(["def-only".into()])
        );
    })
    .unwrap();
}

#[gpui::test]
fn open_session_with_surfaces_spawn_error_toast_and_silences_denied(cx: &mut gpui::TestAppContext) {
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, ConnectionMode::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.connection_id = "local".into();
        ws.workspace.sidebar.connection_id = Some("local".into());
        ws.secondary.upstream().set_connection(Some(Connection {
            url: "http://127.0.0.1:8080".into(),
            ..Connection::default()
        }));
        open_session_with(
            ws,
            "s-1",
            |_| Err(OpenTerminalError::Spawn("No such file or directory".into())),
            w,
            cx,
        );
    })
    .unwrap();
    for _ in 0..3_000 {
        vcx.run_until_parked();
        if win
            .read_with(&vcx, |ws, _| !ws.shell.toasts.is_empty())
            .unwrap()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    win.update(&mut vcx, |ws, w, cx| {
        let toast = ws.shell.toasts.last().unwrap();
        assert_eq!(toast.title, s::SIDEBAR_ROW_OPEN_IN_TERMINAL);
        assert_eq!(toast.tone, ToastTone::Warning);
        assert!(
            toast
                .message
                .as_deref()
                .is_some_and(|m| m.contains("No such file or directory"))
        );
        ws.shell.toasts.clear();

        open_session_with(ws, "s-1", |_| Err(OpenTerminalError::Denied), w, cx);
        open_session_with(ws, "s-1", |_| Ok(()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.is_empty())
            .unwrap()
    );
}
