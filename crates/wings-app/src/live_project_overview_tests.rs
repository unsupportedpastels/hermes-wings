use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;

use gpui::BorrowAppContext;
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_overview::model::OverviewAction;
use wings_protocol::api::Connection;
use wings_protocol::chat_items::ArtifactKind;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::{Client, Phase, RowMedia, Session, SessionExtras, ToolData};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::{NavDestination, ShellState};
use wings_sidebar::model::{SidebarOrdering, SidebarStatusBucket};
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use super::pinned::{SIDEBAR_USAGE_QUERY, fetch_sidebar_usage_and_pinned};
use super::project_client_at;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::live_client::LiveState;
use crate::live_rest::parse_routines;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::overview_actions::{
    build_add_routine_route, build_routine_route, tab_rows_for_items,
};
use crate::{RuntimeOptions, install_test_guards};

const NOW_S: i64 = 1_797_552_000;

fn fresh_env() -> (Client, LiveState, LoadedWorkspace, ShellState) {
    install_test_guards();
    let client = Client::new(unbounded_channel().0);
    let live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    (
        client,
        live,
        LoadedWorkspace::empty(None),
        ShellState::default(),
    )
}

#[test]
fn sidebar_usage_query_includes_exact_desktop_recents_exclude_and_sends_it() {
    install_test_guards();
    const EXPECTED: &[&str] = &[
        "acp",
        "cron",
        "kanban",
        "oneshot",
        "subagent",
        "tool",
        "telegram",
        "discord",
        "slack",
        "teams",
        "mattermost",
        "matrix",
        "signal",
        "whatsapp",
        "whatsapp_cloud",
        "bluebubbles",
        "photon",
        "homeassistant",
        "email",
        "sms",
        "irc",
        "line",
        "simplex",
        "buzz",
        "ntfy",
        "raft",
        "webhook",
        "api_server",
        "googlechat",
        "google_chat",
        "weixin",
        "wecom",
        "qqbot",
        "yuanbao",
        "dingtalk",
        "feishu",
    ];
    let excluded = SIDEBAR_USAGE_QUERY
        .split('&')
        .find_map(|p| p.strip_prefix("recents_exclude="))
        .expect("recents_exclude parameter");
    let got: Vec<&str> = excluded.split(',').collect();
    assert_eq!(got, EXPECTED);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let body = json!({"recents": {"profiles_usage": {"default": {"sessions": 88}}}}).to_string();
    let handle = std::thread::spawn(move || {
        let (mut stream, mut buf) = (listener.accept().expect("accept").0, [0u8; 4096]);
        let n = stream.read(&mut buf).unwrap_or(0);
        let reply = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).expect("write");
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    });
    let http = HttpProxyClient::new(Connection {
        url,
        ..Default::default()
    })
    .expect("proxy client");
    let (usage, _) = fetch_sidebar_usage_and_pinned(&http, "default");
    let req_line = handle.join().expect("server");
    let expected_suffix = format!("&recents_exclude={}", EXPECTED.join(","));
    assert!(req_line.contains(&expected_suffix), "req={req_line}");
    assert_eq!(usage.as_ref().and_then(|u| u.get("default")), Some(&88));
}

#[test]
fn filtered_agent_chat_count_overrides_usage_total_only_when_narrowing() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    client.phase = Phase::Online;
    client.roster_rows = vec![
        RosterAgent::from_name("default".into()),
        RosterAgent::from_name("ops".into()),
    ];
    let mk = |id: &str, title: &str, busy: bool| Session {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        active_at: NOW_S as f64,
        busy,
    };
    client.sessions = vec![
        mk("s-alpha", "Alpha plan", true),
        mk("s-beta", "Beta notes", false),
        mk("s-tg", "Alpha telegram", false),
    ];
    client.session_extras.insert(
        "s-tg".into(),
        SessionExtras {
            source: "telegram".into(),
            ..SessionExtras::default()
        },
    );
    live.cached_profile_usage = HashMap::from([("default".into(), 3101), ("ops".into(), 50)]);
    let counts = |ws: &LoadedWorkspace| {
        let def = ws
            .agents
            .iter()
            .find(|a| a.card.profile == "default")
            .unwrap();
        let ops = ws.agents.iter().find(|a| a.card.profile == "ops").unwrap();
        let sb_def = ws
            .sidebar
            .agents
            .iter()
            .find(|c| c.profile == "default")
            .unwrap();
        assert_eq!(def.card.active_chat_count, sb_def.active_chat_count);
        (def.card.active_chat_count, ops.card.active_chat_count)
    };

    // Unfiltered, whitespace search, sort-only, and all-5-buckets keep backend totals.
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (3101, 50));
    ws.sidebar.search_query = "   ".into();
    ws.sidebar.filter.ordering = SidebarOrdering::Created;
    ws.sidebar.filter.status_filter = SidebarStatusBucket::ALL.to_vec();
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (3101, 50));

    // Active search narrows to matching rows and invalidates sidebar cache once.
    ws.sidebar.filter.status_filter.clear();
    ws.sidebar.search_query = "alpha".into();
    let misses = live.project_cache.stats.sidebar_misses;
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (2, 0));
    assert_eq!(live.project_cache.stats.sidebar_misses, misses + 1);
    let hits = live.project_cache.stats.sidebar_hits;
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_hits, hits + 1);

    // Combining search + hide_messaging drops the telegram match.
    ws.sidebar.filter.hide_messaging = true;
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (1, 0));

    // hide_messaging alone overrides backend total with loaded non-messaging rows.
    ws.sidebar.search_query.clear();
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (2, 0));

    // Narrowing status filter counts only matching bucket.
    ws.sidebar.filter.hide_messaging = false;
    ws.sidebar.filter.status_filter = vec![SidebarStatusBucket::Working];
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (1, 0));

    // Clearing all filters restores backend totals.
    ws.sidebar.filter.status_filter.clear();
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(counts(&ws), (3101, 50));
}

#[test]
fn parse_routines_evaluates_state_before_enabled_matching_desktop() {
    install_test_guards();
    let payload = json!({
        "jobs": [
            {"id": "j-dis-true", "state": "disabled", "enabled": true},
            {"id": "j-pause-true", "state": "paused", "enabled": true},
            {"id": "j-trim-dis", "state": "  disabled  ", "enabled": true},
            {"id": "j-act-false", "state": "active", "enabled": false},
            {"id": "j-en-false", "state": "enabled", "enabled": false},
            {"id": "j-run-false", "state": "running", "enabled": false},
            {"id": "j-idle-false", "state": "idle", "enabled": false},
            {"id": "j-sched-false", "state": "scheduled", "enabled": false},
            {"id": "j-blank-false", "state": "   ", "enabled": false},
            {"id": "j-null-true", "state": null, "enabled": true},
            {"id": "j-miss-false", "enabled": false},
            {"id": "j-default"}
        ]
    });
    let got: HashMap<String, bool> = parse_routines(&payload)
        .into_iter()
        .map(|r| (r.id, r.enabled))
        .collect();
    for (id, want) in [
        ("j-dis-true", false),
        ("j-pause-true", false),
        ("j-trim-dis", false),
        ("j-act-false", true),
        ("j-en-false", true),
        ("j-run-false", true),
        ("j-idle-false", true),
        ("j-sched-false", true),
        ("j-blank-false", false),
        ("j-null-true", true),
        ("j-miss-false", false),
        ("j-default", true),
    ] {
        assert_eq!(got.get(id), Some(&want), "job={id}");
    }
}

#[test]
fn overview_items_retain_tool_outputs_media_and_timestamps() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    client.phase = Phase::Online;
    client.new_tab();
    let tab = &mut client.tabs[client.selected];
    tab.chat.stored = "sess-items".into();
    let ch = &mut tab.chat;

    // User rows must stay ignored even with paths/links/media.
    let u = ch.push(
        "user",
        "Saved /srv/ignored.pdf https://example.test/u".into(),
    );
    ch.rows[u].media.push(RowMedia {
        kind: "image",
        src: "/srv/user-ignored.png".into(),
        alt: String::new(),
    });

    let push_tool =
        |ch: &mut wings_protocol::core::Chat, name: &str, res: Option<&str>, ts: i64| {
            let i = ch.push("tool", String::new());
            ch.rows[i].completed_at_ms = Some(ts);
            ch.rows[i].tool = Some(ToolData {
                name: name.into(),
                result_json: res.map(str::to_owned),
                ..ToolData::default()
            });
            i
        };
    push_tool(
        ch,
        "write_file",
        Some(r#"{"path":"/srv/out/report.md"}"#),
        1_000,
    );
    push_tool(
        ch,
        "read_file",
        Some(r#"{"path":"/srv/in/read-only.md"}"#),
        1_100,
    );
    push_tool(
        ch,
        "execute_code",
        Some(r#"{"artifact_path":"/srv/out/chart.pdf"}"#),
        2_000,
    );
    push_tool(
        ch,
        "terminal",
        Some(r#"{"output":"Saved /srv/out/dump.json\n/srv/in/uncued.txt"}"#),
        3_000,
    );
    push_tool(
        ch,
        "browser_vision",
        Some(r#""Screenshot path: /srv/out/shot.png""#),
        4_000,
    );
    push_tool(
        ch,
        "image_generate",
        Some(r#"{"_multimodal":true,"meta":{"image_path":"/srv/out/gen.png"}}"#),
        5_000,
    );
    let fb = push_tool(ch, "create_file", None, 6_000);
    ch.rows[fb].tool.as_mut().unwrap().file_path = Some("/srv/out/fallback.csv".into());

    let err_i = push_tool(ch, "image_generate", None, 7_000);
    let err_t = ch.rows[err_i].tool.as_mut().unwrap();
    err_t.is_error = true;
    err_t.image_url = Some("/srv/out/failed.png".into());

    let a = ch.push("assistant", "See [spec](https://example.test/spec)".into());
    ch.rows[a].created_at_ms = Some(8_000);
    ch.rows[a].media.push(RowMedia {
        kind: "image",
        src: "/srv/out/attached.webp".into(),
        alt: String::new(),
    });
    assert!(!tab_rows_for_items(&ch.rows).is_empty());

    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let vals: Vec<&str> = ws
        .overview
        .items
        .items
        .iter()
        .map(|i| i.value.as_str())
        .collect();
    // Files precede links and sort newest-first by preserved row timestamp.
    assert_eq!(
        vals,
        vec![
            "/srv/out/attached.webp",
            "/srv/out/fallback.csv",
            "/srv/out/gen.png",
            "/srv/out/shot.png",
            "/srv/out/dump.json",
            "/srv/out/chart.pdf",
            "/srv/out/report.md",
            "https://example.test/spec",
        ]
    );
    assert_eq!(
        (ws.overview.items.file_count, ws.overview.items.web_count),
        (7, 1)
    );
    assert_eq!(
        ws.overview.items.items.last().unwrap().kind,
        ArtifactKind::Link
    );
}

#[gpui::test]
fn select_routine_builds_encoded_cron_route_with_profile(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    assert_eq!(
        build_routine_route("daily-brief", "ops").as_deref(),
        Some("/cron?job=daily-brief&profile=ops")
    );
    assert_eq!(
        build_routine_route("ops:job/1&x=2#h", "ops").as_deref(),
        Some("/cron?job=ops%3Ajob%2F1%26x%3D2%23h&profile=ops")
    );
    assert_eq!(
        build_routine_route("daily-brief", "../bad&x=1").as_deref(),
        Some("/cron?job=daily-brief")
    );
    for bad in ["", "   ", ".", "..", "../etc", "a\nb", &"x".repeat(129)] {
        assert_eq!(build_routine_route(bad, "ops"), None, "bad={bad:?}");
    }

    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.active_profile = "default".into();
    loaded.overview.agent.profile = "ops".into();
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let rec_clone = rec.clone();

    win.update(cx, |ws, window, cx| {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Routines, || {
                    Ok((Box::new(rec_clone), None))
                })
                .expect("mount");
            g.test_host_mut().mark_ready();
        });
        ws.handle_overview_action(
            OverviewAction::SelectRoutine("job/1&evil=1".into()),
            window,
            cx,
        );
        let st = ws.secondary.status(cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Routines);
        assert!(!ws.shell.show_tab_bar);
        assert_eq!(st.destination, Some(NavDestination::Routines));
        assert_eq!(
            st.route.as_deref(),
            Some("/cron?job=job%2F1%26evil%3D1&profile=ops")
        );

        ws.handle_overview_action(OverviewAction::SelectRoutine("../bad".into()), window, cx);
        assert_eq!(ws.secondary.status(cx).route.as_deref(), Some("/cron"));
        assert!(rec.calls().iter().any(|c| c.contains("job%2F1%26evil%3D1")));
    })
    .expect("update workspace");
}

#[test]
fn agent_chat_count_more_tracks_truncation_clears_stale_and_skips_when_filtered() {
    use wings_protocol::sidebar_model::SIDEBAR_SESSIONS_PAGE_SIZE;
    let (mut client, mut live, mut ws, mut sh) = fresh_env();
    client.phase = Phase::Online;
    client.cursor = "next-page".into();
    client.roster_rows = vec![
        RosterAgent::from_name("default".into()),
        RosterAgent::from_name("ops".into()),
    ];
    for i in 0..SIDEBAR_SESSIONS_PAGE_SIZE {
        client.sessions.push(Session {
            id: format!("s-{i}"),
            title: format!("chat {i}"),
            detail: String::new(),
            active_at: NOW_S as f64,
            busy: false,
        });
    }
    ws.sidebar.agent_chat_count_more.insert("stale".into());

    project_client_at(&client, &mut live, &mut ws, &mut sh, NOW_S);
    assert!(ws.sidebar.agent_chat_count_more.contains("default"));
    assert!(!ws.sidebar.agent_chat_count_more.contains("stale"));
    assert!(!ws.sidebar.agent_chat_count_more.contains("ops"));

    // Filtered counts replace totals and omit `more`.
    ws.sidebar.search_query = "chat 1".into();
    project_client_at(&client, &mut live, &mut ws, &mut sh, NOW_S);
    assert!(ws.sidebar.agent_chat_count_more.is_empty());

    // Clearing the filter restores `more`.
    ws.sidebar.search_query.clear();
    project_client_at(&client, &mut live, &mut ws, &mut sh, NOW_S);
    assert!(ws.sidebar.agent_chat_count_more.contains("default"));

    // Backend profile usage total resolves the exact count and clears `more`.
    live.cached_profile_usage.insert("default".into(), 120);
    project_client_at(&client, &mut live, &mut ws, &mut sh, NOW_S);
    assert!(ws.sidebar.agent_chat_count_more.is_empty());
    assert_eq!(ws.agent("default").unwrap().card.active_chat_count, 120);
}

fn test_runtime() -> (
    crate::runtime::RuntimeHandle,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    let (wire_tx, wire_rx) = unbounded_channel();
    let (_ev_tx, ev_rx) = std::sync::mpsc::channel();
    let (dtx, _drx) = unbounded_channel();
    let (_detx, derx) = std::sync::mpsc::channel();
    let (_, _, broker) = wings_platform::services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready_rx) = crate::runtime::Inbox::from_channel(ev_rx);
    (
        crate::runtime::RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker),
        wire_rx,
    )
}

#[gpui::test]
fn overview_screen_preview_click_emits_open_screen_and_retry_routines(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Context, IntoElement, Modifiers, Render, VisualTestContext, Window, px, size};
    use std::cell::RefCell;
    use std::rc::Rc;
    use wings_overview::model::{AgentOverviewModel, OverviewState};
    use wings_overview::screen_thumb::ScreenThumbnail;
    use wings_overview::view::render_overview;
    use wings_protocol::chat_items::ScreenTone;
    use wings_ui::Theme;

    install_test_guards();
    struct Host {
        state: OverviewState,
        actions: Rc<RefCell<Vec<OverviewAction>>>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log = Rc::clone(&self.actions);
            render_overview(&self.state, &Theme::dark(), move |act, _, _| {
                log.borrow_mut().push(act);
            })
        }
    }
    let thumb_url = concat!(
        "data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg=="
    );
    let thumb = ScreenThumbnail::new(
        super::display::parse_and_decode_thumbnail(thumb_url).expect("decode png"),
    );
    let actions = Rc::new(RefCell::new(Vec::new()));
    let state = OverviewState {
        agent: AgentOverviewModel {
            profile: "atlas".into(),
            display_name: "Atlas".into(),
            bot_mode_loaded: true,
            screen_tone: Some(ScreenTone::Off),
            screen_running: false,
            ..AgentOverviewModel::default()
        },
        screen_thumbnail: Some(thumb),
        routines_failure: true,
        ..OverviewState::default()
    };
    let win = cx.open_window(size(px(380.0), px(900.0)), |_, _| Host {
        state,
        actions: Rc::clone(&actions),
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let draw = |v: &mut VisualTestContext| {
        v.update(|w, a| {
            w.refresh();
            w.draw(a).clear(a);
        });
        v.run_until_parked();
    };
    draw(&mut vcx);
    // While off, thumbnail stays hidden and clicking preview emits OpenScreen (not StartScreen).
    assert!(vcx.debug_bounds("overview-screen-thumbnail").is_none());
    let preview = vcx
        .debug_bounds("overview-screen-preview")
        .expect("preview");
    vcx.simulate_click(preview.center(), Modifiers::none());
    let retry = vcx.debug_bounds("overview-routines-retry").expect("retry");
    vcx.simulate_click(retry.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        *actions.borrow(),
        vec![OverviewAction::OpenScreen, OverviewAction::RetryRoutines]
    );

    // Turning running=true renders the decoded thumbnail inside the preview box.
    win.update(&mut vcx, |h, _, cx| {
        h.state.agent.screen_running = true;
        h.state.agent.screen_tone = Some(ScreenTone::Live);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("overview-screen-thumbnail").is_some());
}

#[gpui::test]
fn add_routine_route_and_retry_routines_online_gate(cx: &mut gpui::TestAppContext) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use wings_protocol::api::Command;

    install_test_guards();
    assert_eq!(
        build_add_routine_route("ops").as_deref(),
        Some("/cron?profile=ops&create=1")
    );
    assert_eq!(
        build_add_routine_route("  ops-1.prod  ").as_deref(),
        Some("/cron?profile=ops-1.prod&create=1")
    );
    for bad in ["", "   ", ".", "..", "../bad", "ops&x=1", "a b"] {
        assert_eq!(build_add_routine_route(bad), None, "bad={bad:?}");
    }
    let (handle, mut wire_rx) = test_runtime();

    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.active_profile = "default".into();
    loaded.overview.agent.profile = "ops".into();
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let rec_clone = rec.clone();

    win.update(cx, |ws, w, cx| {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Routines, || {
                    Ok((Box::new(rec_clone), None))
                })
                .expect("mount");
            g.test_host_mut().mark_ready();
        });
        ws.handle_overview_action(OverviewAction::AddRoutine, w, cx);
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/cron?profile=ops&create=1")
        );
        ws.workspace.active_profile = "../bad".into();
        ws.workspace.overview.agent.profile.clear();
        ws.handle_overview_action(OverviewAction::AddRoutine, w, cx);
        assert_eq!(ws.secondary.status(cx).route.as_deref(), Some("/cron"));
        assert!(
            rec.calls()
                .iter()
                .any(|c| c.contains("profile=ops&create=1"))
        );

        // Offline and fixture mode skip RetryRoutines sidecar refresh.
        ws.workspace.active_profile = "ops".into();
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.handle_overview_action(OverviewAction::RetryRoutines, w, cx);
        ws.connection_mode = ConnectionMode::Fixture;
        ws.handle_overview_action(OverviewAction::RetryRoutines, w, cx);
        assert!(wire_rx.try_recv().is_err());

        // Online RetryRoutines triggers sidecar refresh (`projects.tree`) for the target profile.
        ws.connection_mode = ConnectionMode::Connected;
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        ws.handle_overview_action(OverviewAction::RetryRoutines, w, cx);
        let mut saw_tree = false;
        while let Ok(cmd) = wire_rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "projects.tree"
                && params["profile"] == json!("ops")
            {
                saw_tree = true;
            }
        }
        assert!(saw_tree, "expected projects.tree RPC on RetryRoutines");
    })
    .unwrap();
}

#[gpui::test]
fn display_thumbnail_fetches_guarded_fenced_and_lru_capped(cx: &mut gpui::TestAppContext) {
    use super::display::{
        METHOD_DISPLAY_THUMBNAIL, maybe_fetch_display_thumbnail,
        maybe_fetch_display_thumbnail_unguarded, parse_and_decode_thumbnail,
    };
    use super::live_project_glue::bump_connection_generation;
    use crate::globals::ProtocolClientGlobal as Pcg;
    use std::time::Instant;
    use wings_overview::screen_thumb::{MAX_SCREEN_THUMB_DATA_URL_BYTES, ScreenThumbnail};
    use wings_protocol::api::{Command, Event};

    install_test_guards();
    let jpg_url = concat!(
        "data:image/jpeg;base64,",
        "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAACAAIDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDkqKKK+rPmj//Z"
    );
    let decoded = parse_and_decode_thumbnail(jpg_url).expect("valid 2x2 jpeg");
    assert_eq!(
        (
            i32::from(decoded.size(0).width),
            i32::from(decoded.size(0).height)
        ),
        (2, 2)
    );
    assert!(parse_and_decode_thumbnail("").is_none());
    assert!(parse_and_decode_thumbnail("data:image/svg+xml;base64,PHN2Zz4=").is_none());
    assert!(parse_and_decode_thumbnail("data:image/png;base64,!!!").is_none());
    let huge = format!(
        "data:image/jpeg;base64,{}",
        "A".repeat(MAX_SCREEN_THUMB_DATA_URL_BYTES)
    );
    assert!(parse_and_decode_thumbnail(&huge).is_none());

    let (handle, mut wire_rx) = test_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let drain_thumb = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| -> Vec<u64> {
        let mut ids = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == METHOD_DISPLAY_THUMBNAIL
            {
                ids.push(id);
            }
        }
        ids
    };
    let now = Instant::now();
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Online;
            g.0.apply_display_status("default", &json!({"status": "running"}));
        });
    });
    win.update(cx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(!maybe_fetch_display_thumbnail(ws, "default", w, cx));
        assert!(maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
        assert!(!maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
        let _ = bump_connection_generation(ws);
    })
    .unwrap();
    let stale_id = drain_thumb(&mut wire_rx).pop().expect("stale rpc");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: stale_id,
                result: Ok(json!({"data_url": jpg_url})),
            });
        });
    });
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        assert_eq!(ws.live.display_status.thumbnail_len(), 0);
        assert!(maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    let live_id = drain_thumb(&mut wire_rx).pop().expect("live rpc");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: live_id,
                result: Ok(json!({"data_url": jpg_url})),
            });
        });
    });
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        assert!(ws.workspace.overview.screen_thumbnail.is_some());
        assert_eq!(ws.live.display_status.thumbnail_len(), 1);
        // Cached hit does not refetch on subsequent calls.
        assert!(!maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
        for i in 1..=9 {
            ws.live
                .display_status
                .insert_thumbnail_for_test(&format!("p{i}"), ScreenThumbnail::new(decoded.clone()));
        }
        assert_eq!(ws.live.display_status.thumbnail_len(), 8);
        assert!(!ws.live.display_status.has_thumbnail("default"));
        assert!(!ws.live.display_status.has_thumbnail("p1"));
        assert!(ws.live.display_status.has_thumbnail("p9"));
    })
    .unwrap();
    // Transitioning Off clears projected thumbnail; returning to Live refetches.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.apply_display_status("default", &json!({"status": "stopped"}));
        });
    });
    win.update(cx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(!maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
        assert!(ws.workspace.overview.screen_thumbnail.is_none());
    })
    .unwrap();
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.apply_display_status("default", &json!({"status": "running"}));
        });
    });
    win.update(cx, |ws, w, cx| {
        assert!(maybe_fetch_display_thumbnail_unguarded(
            ws, "default", now, w, cx
        ));
    })
    .unwrap();
    assert_eq!(drain_thumb(&mut wire_rx).len(), 1);
}
