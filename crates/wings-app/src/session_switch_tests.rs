//! Unit and headless GPUI tests for session-switch loading and landing gating.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    BorrowAppContext, Context, IntoElement, Render, Styled, TestAppContext, VisualTestContext,
    Window, WindowHandle, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_shell::frame::{can_center_landing, center_slot_background};
use wings_shell::model::ShellState;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{TranscriptMessage, TranscriptState};
use wings_transcript::view::render_transcript;
use wings_ui::Theme;

use super::{
    LoadingKey, SESSION_LOADING_DELAY, SpinnerDelay, is_landing_stage, is_session_loading,
};
use crate::fixture_loader::{LoadedWorkspace, apply_state_preset};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn online_client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    let conn = Connection {
        url: "http://127.0.0.1:18645".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    };
    client.connect(conn);
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn take_resume_rpc(rx: &mut UnboundedReceiver<Command>, session_id: &str) -> u64 {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
            && params["session_id"].as_str() == Some(session_id)
        {
            found = Some(id);
        }
    }
    found.unwrap_or_else(|| panic!("expected session.resume RPC for {session_id}"))
}

fn resume_payload(session_id: &str, messages: Value) -> Value {
    json!({
        "session_id": session_id,
        "stored_session_id": session_id,
        "subscription_id": format!("sub-{session_id}"),
        "replay_epoch": "ep-1",
        "execution_generation": 1,
        "messages": messages,
    })
}

fn open_live_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    open_live_workspace_sized(cx, 1280.0, 800.0)
}

fn open_live_workspace_sized(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (client, rx) = online_client();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.open_window(size(px(width), px(height)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn draw_frame(vcx: &mut VisualTestContext) {
    vcx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
    });
    vcx.run_until_parked();
}

struct TranscriptProbe(TranscriptState);

impl Render for TranscriptProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        render_transcript(&self.0, &Theme::light(), |_, _, _| {})
    }
}

#[test]
fn brand_new_session_and_empty_preset_show_landing() {
    install_test_guards();
    let default_tr = TranscriptState::default();
    assert!(!default_tr.session_loading && !default_tr.has_session);
    assert!(!default_tr.show_session_spinner);
    assert!(is_landing_stage(&default_tr, false));
    assert!(!is_landing_stage(&default_tr, true));

    let (client, _rx) = online_client();
    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    let mode = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(mode, ConnectionMode::Connected);
    assert!(!ws.transcript.session_loading && !ws.transcript.has_session);
    assert!(is_landing_stage(&ws.transcript, false));

    let light = Theme::light();
    assert_eq!(center_slot_background(true, &light), light.stage_landing());

    let fixture_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden-state.json");
    let mut fixture = LoadedWorkspace::load_from_path(&fixture_path).expect("load fixture");
    let (mut theme, mut fshell) = (Theme::light(), ShellState::default());
    for preset in ["shell-idle-dark-1440", "shell-idle-light-1440"] {
        assert!(apply_state_preset(
            &mut fixture,
            &mut theme,
            &mut fshell,
            preset
        ));
        assert!(!fixture.transcript.session_loading && !fixture.transcript.has_session);
        assert!(is_landing_stage(&fixture.transcript, false));
    }
}

#[test]
fn spinner_delay_quiet_window_resets_on_rapid_switches() {
    let t0 = Instant::now();
    let mut delay = SpinnerDelay::default();
    let key = |view_id: u64, sid: &str| LoadingKey {
        view_id,
        session_id: sid.to_owned(),
    };

    let u1 = delay.sync(Some(key(2, "sess-a")), t0);
    assert!(!u1.show);
    let (g1, wait1) = u1.schedule.expect("arm timer for A");
    assert_eq!(wait1, SESSION_LOADING_DELAY);

    let mid = delay.sync(Some(key(2, "sess-a")), t0 + Duration::from_millis(100));
    assert!(!mid.show && mid.schedule.is_none());

    let u2 = delay.sync(Some(key(3, "sess-b")), t0 + Duration::from_millis(100));
    assert!(!u2.show);
    let (g2, _) = u2.schedule.expect("re-arm timer for B");
    assert_ne!(g1, g2);
    assert!(!delay.reveal(g1), "stale A timer must not reveal during B");

    let b_mid = delay.sync(Some(key(3, "sess-b")), t0 + Duration::from_millis(200));
    assert!(!b_mid.show && b_mid.schedule.is_none());

    let u3 = delay.sync(Some(key(4, "sess-c")), t0 + Duration::from_millis(200));
    let (g3, _) = u3.schedule.expect("re-arm timer for C");
    assert!(!delay.reveal(g2), "stale B timer must not reveal during C");
    assert!(delay.reveal(g3));
    assert!(
        delay
            .sync(Some(key(4, "sess-c")), t0 + Duration::from_millis(210))
            .show
    );

    let settled = delay.sync(None, t0 + Duration::from_millis(220));
    assert!(!settled.show && settled.schedule.is_none());
    assert!(!delay.reveal(g3));

    // Clock already past 150ms reveals synchronously without re-arming.
    let u4 = delay.sync(Some(key(5, "sess-d")), t0 + Duration::from_millis(300));
    assert!(!u4.show && u4.schedule.is_some());
    let late = delay.sync(Some(key(5, "sess-d")), t0 + Duration::from_millis(450));
    assert!(late.show && late.schedule.is_none());
}

#[test]
fn empty_existing_session_and_errors_and_new_chat_settle_cleanly() {
    install_test_guards();
    let (mut client, mut rx) = online_client();
    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());

    // Open an existing session that will return 0 messages.
    client.open_session_in_place("sess-empty");
    let rpc_empty = take_resume_rpc(&mut rx, "sess-empty");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && ws.transcript.has_session);
    assert!(!ws.transcript.show_session_spinner);
    assert!(!is_landing_stage(&ws.transcript, false));

    // Simulate spinner having been revealed before resume arrived.
    ws.transcript.show_session_spinner = true;
    client.event(Event::Result {
        id: rpc_empty,
        result: Ok(resume_payload("sess-empty", json!([]))),
    });
    // Runs even if the transcript projection hits its cached early-return path.
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && !ws.transcript.show_session_spinner);
    assert!(ws.transcript.has_session && ws.transcript.messages.is_empty());
    assert!(!is_landing_stage(&ws.transcript, false));

    // Initial history read on an empty session keeps loading active until error/finish.
    let view_id = client.tabs[client.selected].view_id;
    client.history_around(view_id, 1);
    assert!(is_session_loading(
        &client,
        &client.tabs[client.selected],
        false
    ));
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading);
    client.tabs[client.selected].history.error = Some("history failed");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && !ws.transcript.show_session_spinner);

    // Failed resume clears loading cleanly without flashing welcome.
    client.open_session_in_place("sess-err");
    let rpc_err = take_resume_rpc(&mut rx, "sess-err");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && ws.transcript.has_session);
    client.event(Event::Result {
        id: rpc_err,
        result: Err("boom".into()),
    });
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && ws.transcript.has_session);
    assert!(ws.transcript.error_banner.is_some());
    assert!(!is_landing_stage(&ws.transcript, false));

    // Clicking New Chat returns immediately to the landing stage.
    client.new_tab();
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && !ws.transcript.has_session);
    assert!(is_landing_stage(&ws.transcript, false));

    // Empty tab list resets all loading flags cleanly.
    client.tabs.clear();
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && !ws.transcript.has_session);
    assert!(!ws.transcript.show_session_spinner);
}

#[test]
fn rapid_switch_a_b_c_ignores_stale_replies_and_keeps_active_tab_loading() {
    install_test_guards();
    let (mut client, mut rx) = online_client();
    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());

    client.open_session_in_place("sess-a");
    let rpc_a = take_resume_rpc(&mut rx, "sess-a");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && ws.transcript.has_session);
    ws.transcript.show_session_spinner = true;

    client.open_session_in_place("sess-b");
    let rpc_b = take_resume_rpc(&mut rx, "sess-b");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && !ws.transcript.show_session_spinner);
    assert!(!is_landing_stage(&ws.transcript, false));

    client.open_session_in_place("sess-c");
    let rpc_c = take_resume_rpc(&mut rx, "sess-c");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && !ws.transcript.show_session_spinner);

    // Stale A (empty) and B (populated) responses must not clear C's loading state.
    client.event(Event::Result {
        id: rpc_a,
        result: Ok(resume_payload("sess-a", json!([]))),
    });
    client.event(Event::Result {
        id: rpc_b,
        result: Ok(resume_payload(
            "sess-b",
            json!([{"role": "user", "content": "from B"}]),
        )),
    });
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && ws.transcript.has_session);
    assert!(ws.transcript.messages.is_empty());
    assert!(!is_landing_stage(&ws.transcript, false));

    // Once C resolves, loading clears and C's message appears.
    client.event(Event::Result {
        id: rpc_c,
        result: Ok(resume_payload(
            "sess-c",
            json!([{"role": "user", "content": "from C"}]),
        )),
    });
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && ws.transcript.has_session);
    assert_eq!(ws.transcript.messages.len(), 1);
    assert_eq!(ws.transcript.messages[0].content, "from C");

    // Multi-tab switch: background tab finishing does not drop active tab's loading flag.
    client.open_session("tab-a");
    let tab_a_rpc = take_resume_rpc(&mut rx, "tab-a");
    let tab_a_idx = client.selected;
    client.open_session("tab-c");
    let _tab_c_rpc = take_resume_rpc(&mut rx, "tab-c");
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading);
    client.event(Event::Result {
        id: tab_a_rpc,
        result: Ok(resume_payload("tab-a", json!([]))),
    });
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.session_loading && !is_landing_stage(&ws.transcript, false));
    client.select(tab_a_idx);
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.transcript.session_loading && ws.transcript.has_session);
}

#[test]
fn transcript_view_suppresses_welcome_and_transparent_bg_while_loading_or_bound() {
    for theme in [Theme::light(), Theme::dark()] {
        let fresh = TranscriptState::default();
        let mut fresh_el = render_transcript(&fresh, &theme, |_, _, _| {});
        assert_eq!(
            fresh_el.style().background,
            Some(theme.transparent().into())
        );

        let loading = TranscriptState {
            session_loading: true,
            has_session: true,
            ..Default::default()
        };
        let mut loading_el = render_transcript(&loading, &theme, |_, _, _| {});
        assert_eq!(loading_el.style().background, Some(theme.stage().into()));
        assert_eq!(
            center_slot_background(is_landing_stage(&loading, false), &theme),
            theme.stage()
        );

        let settled_empty = TranscriptState {
            session_loading: false,
            has_session: true,
            ..Default::default()
        };
        let mut settled_el = render_transcript(&settled_empty, &theme, |_, _, _| {});
        assert_eq!(settled_el.style().background, Some(theme.stage().into()));

        let populated = TranscriptState {
            messages: vec![TranscriptMessage {
                id: "m1".into(),
                content: "hello".into(),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let mut pop_el = render_transcript(&populated, &theme, |_, _, _| {});
        assert_eq!(pop_el.style().background, Some(theme.stage().into()));
    }
}

#[gpui::test]
fn live_workspace_session_switch_suppresses_welcome_and_reveals_delayed_spinner(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open_live_workspace(cx);
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-welcome").is_some());
    assert!(vcx.debug_bounds("transcript-session-loading").is_none());

    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("sess-live".into()), window, cx);
        let tr = &ws.workspace.transcript;
        assert!(tr.session_loading && tr.has_session && !tr.show_session_spinner);
        assert!(!is_landing_stage(tr, ws.show_connect()));
        assert!(!ws.show_connect());
    })
    .expect("select existing session");
    let rpc = take_resume_rpc(&mut rx, "sess-live");

    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-welcome").is_none());
    // `TranscriptPlaceholder` renders from frame 1 so switches never flash blank.
    assert!(vcx.debug_bounds("transcript-session-loading").is_some());

    vcx.background_executor
        .advance_clock(SESSION_LOADING_DELAY - Duration::from_millis(10));
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-loading").is_some());

    vcx.background_executor
        .advance_clock(Duration::from_millis(10));
    vcx.run_until_parked();
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-loading").is_some());
    assert!(vcx.debug_bounds("transcript-welcome").is_none());

    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc,
                result: Ok(resume_payload(
                    "sess-live",
                    json!([{"role": "assistant", "content": "loaded"}]),
                )),
            });
        });
        ws.sync_live_after(window, cx);
        let tr = &ws.workspace.transcript;
        assert!(!tr.session_loading && !tr.show_session_spinner && tr.has_session);
        assert_eq!(tr.messages.len(), 1);
    })
    .expect("finish resume");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-loading").is_none());
    assert!(vcx.debug_bounds("transcript-welcome").is_none());

    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::NewChat, window, cx);
        let tr = &ws.workspace.transcript;
        assert!(!tr.session_loading && !tr.has_session && is_landing_stage(tr, ws.show_connect()));
    })
    .expect("start new chat");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-welcome").is_some());
}

#[gpui::test]
fn short_window_and_disconnect_preserve_suppression_and_connect_card(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open_live_workspace_sized(cx, 1024.0, 260.0);
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-welcome").is_some());
    win.update(&mut vcx, |ws, window, cx| {
        let vh = f32::from(window.viewport_size().height);
        assert!(!can_center_landing(vh, &ws.shell));
        ws.handle_sidebar_action(
            SidebarAction::SelectSession("sess-short".into()),
            window,
            cx,
        );
    })
    .expect("open short window session");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("transcript-welcome").is_none());

    // Losing the connection clears session_loading so show_connect remains visible.
    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.lost("dropped".into());
            assert_eq!(g.0.phase, Phase::Lost);
        });
        ws.sync_live_after(window, cx);
        assert!(!ws.workspace.transcript.session_loading);
        assert!(ws.show_connect());
        assert!(!is_landing_stage(
            &ws.workspace.transcript,
            ws.show_connect()
        ));
    })
    .expect("disconnect clears loading");

    // Direct TranscriptProbe confirms welcome suppression for loading & settled empty sessions.
    let probe = cx.open_window(size(px(800.0), px(400.0)), |_, _| {
        TranscriptProbe(TranscriptState {
            session_loading: true,
            has_session: true,
            show_session_spinner: true,
            ..Default::default()
        })
    });
    let mut pvcx = VisualTestContext::from_window(probe.into(), cx);
    draw_frame(&mut pvcx);
    assert!(pvcx.debug_bounds("transcript-welcome").is_none());
    assert!(pvcx.debug_bounds("transcript-session-loading").is_some());
    probe
        .update(&mut pvcx, |view, _, _| {
            view.0.session_loading = false;
            view.0.show_session_spinner = false;
        })
        .expect("settle empty session");
    draw_frame(&mut pvcx);
    assert!(pvcx.debug_bounds("transcript-welcome").is_none());
    assert!(pvcx.debug_bounds("transcript-session-loading").is_none());
    probe
        .update(&mut pvcx, |view, _, _| {
            view.0.has_session = false;
        })
        .expect("fresh draft");
    draw_frame(&mut pvcx);
    assert!(pvcx.debug_bounds("transcript-welcome").is_some());
}
