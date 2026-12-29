//! Unit tests for offline open-chat notice derivation, composer lock, retry, and recovery.

use super::connection_notice_glue::{
    GW_LOST_TOAST_ID, PAUSED_NOTICE_DELAY, RECONNECT_NOW_CMD, arm_retry_timer,
    derive_tab_connection_state, format_machine_unreachable, handle_window_wake,
    is_same_backend_redial, retry_active_connection, sync_composer_connection,
    sync_escalation_toast, tell_stopped,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::prompt_suggestion_glue::block_flags;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction, ConnectionNotice};
use wings_i18n::generated::strings;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::wake::{WakeAction, WakeSignal};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::{ShellAction, ShellState, ToastTone};
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::TranscriptAction;

const DROP: &str = "Gateway stopped responding";

fn conn(url: &str, profile: &str) -> Connection {
    Connection {
        url: url.into(),
        token: "tok-syn".into(),
        profile: profile.into(),
        oauth: false,
    }
}

fn bring_online(c: &mut Client, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> u64 {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let mut roster_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "profiles.list"
        {
            roster_id = Some(id);
        }
    }
    roster_id.expect("profiles.list RPC")
}

#[test]
fn offline_format_machine_unreachable_matches_desktop_ternary() {
    assert_eq!(format_machine_unreachable(""), "Machine unreachable");
    assert_eq!(
        format_machine_unreachable("   \t\n "),
        "Machine unreachable"
    );
    assert_eq!(
        format_machine_unreachable("Homelab"),
        "Homelab is unreachable"
    );
    assert_eq!(
        format_machine_unreachable("  homelab.example.test  "),
        "homelab.example.test is unreachable"
    );
}

#[test]
fn offline_derive_tab_connection_state_matrix_and_reconnect_copy() {
    assert_eq!(
        strings::DESKTOP_SESSION_RECONNECT_FAILED,
        "Couldn't reconnect to this chat"
    );
    // Planned restart stands down all notices and send holds.
    for (phase, retry) in [
        (Phase::Lost, false),
        (Phase::Setup, false),
        (Phase::Connecting, false),
        (Phase::Online, true),
    ] {
        assert_eq!(
            derive_tab_connection_state(phase, true, retry, true, true, Some("Homelab")),
            (false, None),
            "phase={phase:?} retry={retry}"
        );
    }

    assert_eq!(
        derive_tab_connection_state(Phase::Lost, false, false, true, true, Some("Homelab")),
        (
            true,
            Some(ConnectionNotice {
                message: "Homelab is unreachable".into(),
                can_retry: true,
                reconnecting: false,
            })
        )
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Lost, false, false, false, true, None),
        (
            true,
            Some(ConnectionNotice {
                message: "Machine unreachable".into(),
                can_retry: false,
                reconnecting: false,
            })
        )
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Setup, false, false, true, false, None),
        (
            true,
            Some(ConnectionNotice {
                message: "Machine unreachable".into(),
                can_retry: false,
                reconnecting: false,
            })
        )
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Connecting, false, false, true, true, Some("Homelab")),
        (true, None)
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Online, false, true, true, true, Some("Homelab")),
        (
            true,
            Some(ConnectionNotice {
                message: "Couldn't reconnect to this chat".into(),
                can_retry: true,
                reconnecting: false,
            })
        )
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Online, false, true, true, false, Some("Homelab")),
        (true, None)
    );
    assert_eq!(
        derive_tab_connection_state(Phase::Online, false, false, false, true, Some("Homelab")),
        (false, None)
    );
}

#[test]
fn offline_is_same_backend_redial_checks_url_profile_and_phase() {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(conn("https://gw.example.test:443", "writer"));
    let _ = rx.try_recv();
    let _ = bring_online(&mut c, &mut rx);
    assert!(!is_same_backend_redial(
        &c,
        &conn("https://gw.example.test", "writer")
    ));

    c.event(Event::Disconnected(DROP.into()));
    assert!(is_same_backend_redial(
        &c,
        &conn("HTTPS://GW.EXAMPLE.TEST/", "writer")
    ));
    assert!(!is_same_backend_redial(
        &c,
        &conn("https://gw.example.test", "")
    ));
    assert!(!is_same_backend_redial(
        &c,
        &conn("https://gw.example.test", "default")
    ));
    assert!(!is_same_backend_redial(
        &c,
        &conn("https://other.example.test", "writer")
    ));
    assert!(!is_same_backend_redial(
        &c,
        &conn("https://u:p@gw.example.test", "writer")
    ));

    // Default profile matches empty/whitespace profile.
    let (tx2, mut rx2) = unbounded_channel();
    let mut def = Client::new(tx2);
    def.connect(conn("http://127.0.0.1:8642", ""));
    let _ = rx2.try_recv();
    def.event(Event::Connecting(String::new()));
    def.event(Event::Disconnected(DROP.into()));
    assert!(is_same_backend_redial(
        &def,
        &conn("http://127.0.0.1:8642/?ticket=1", " ")
    ));
    assert!(!is_same_backend_redial(
        &def,
        &conn("http://127.0.0.1:8642", "writer")
    ));
}

#[gpui::test]
fn offline_open_chat_banner_retry_redial_and_online_recovery(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://homelab.example.test", "default"));
    let _ = rx.try_recv();
    let _ = bring_online(&mut client, &mut rx);
    client.tabs[0].chat.stored = "sess-1".into();
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.push("user", "hello".into());
    let mut row_key = client.tabs[0].chat.rows[0].key;
    client.tabs[0].chat.push("assistant", "world".into());

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    // Initial online projection: messages painted, send enabled, no notice.
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        while rx.try_recv().is_ok() {}
        assert_eq!(ws.workspace.transcript.messages.len(), 2);
        assert!(!ws.workspace.composer.send_disabled);
        assert!(ws.workspace.composer.connection_notice.is_none());

        // Drop to Lost: chat stays visible, draft preserved, Send held, duplicate banner hidden.
        ws.workspace.composer.text = "keep this draft".into();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("keep this draft", cx));
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Disconnected(DROP.into())));
        ws.sync_from_client(w, cx);
        assert!(!ws.show_connect());
        assert_eq!(ws.workspace.transcript.messages.len(), 2);
        assert!(ws.workspace.transcript.error_banner.is_none());
        assert!(ws.workspace.composer.send_disabled);
        assert!(!ws.workspace.composer.can_submit());
        assert_eq!(
            ws.workspace.composer.connection_notice,
            Some(ConnectionNotice {
                message: "homelab.example.test is unreachable".into(),
                can_retry: true,
                reconnecting: false,
            })
        );

        // Submitting while disabled does not send or wipe the draft; BranchFrom is refused.
        ws.submit_composer_draft(cx);
        assert_eq!(ws.workspace.composer.text, "keep this draft");
        assert_eq!(ws.composer_input.read(cx).text(), "keep this draft");
        ws.handle_transcript_action_in(
            TranscriptAction::BranchFrom(format!("row-{row_key}")),
            w,
            cx,
        );
        assert!(rx.try_recv().is_err());

        // Same-backend connect_connection redial keeps painted transcript and draft intact.
        ws.connect_connection(conn("https://homelab.example.test/", "default"), w, cx);
        assert_eq!(ws.workspace.transcript.messages.len(), 2);
        assert_eq!(ws.workspace.composer.text, "keep this draft");
        assert_eq!(ws.workspace.composer.connection_notice, None);
        assert!(!ws.workspace.composer.send_disabled);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));

        // Drop again, then click RetryConnection -> dials and preserves draft.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Disconnected(DROP.into()));
        });
        ws.sync_from_client(w, cx);
        ws.handle_composer_action_in(ComposerAction::RetryConnection, w, cx);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        assert_eq!(ws.workspace.composer.text, "keep this draft");
        assert_eq!(ws.workspace.composer.connection_notice, None);
        assert!(!ws.workspace.composer.send_disabled);
        assert!(rx.try_recv().is_err());

        // Recovery still permits the local queue.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
        use super::connection_notice_glue::reconnecting_tests as rt;
        let resume_id = rt::take_resume(&mut rx);
        while rx.try_recv().is_ok() {}
        // During resume only local queueing is permitted; no automatic send.
        ws.sync_from_client(w, cx);
        let cp = &ws.workspace.composer;
        assert!(!cp.send_disabled && cp.connection_notice.is_none() && cp.can_submit());
        let client = &cx.global::<Pcg>().0;
        assert!(client.can_queue_while_opening(client) && !client.idle());
        cx.update_global::<Pcg, _>(|g, _| {
            row_key = rt::finish_sess_1_resume_and_reopen(&mut g.0, resume_id, &mut rx);
        });
        ws.sync_from_client(w, cx);
        let cp = &ws.workspace.composer;
        assert!(!cp.send_disabled && cp.connection_notice.is_none() && cp.can_submit());
        // Online with failed resume (tab.retry=true) shows sessionReconnectFailed and retries resume.
        cx.update_global::<Pcg, _>(|g, _| g.0.refresh_chat());
        let retry_resume_id = rt::take_resume(&mut rx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: retry_resume_id,
                result: Err("resume timed out".into()),
            });
        });
        ws.sync_from_client(w, cx);
        while rx.try_recv().is_ok() {}
        assert!(ws.workspace.composer.send_disabled);
        assert!(ws.workspace.transcript.error_banner.is_none());
        assert_eq!(
            ws.workspace.composer.connection_notice,
            Some(ConnectionNotice {
                message: strings::DESKTOP_SESSION_RECONNECT_FAILED.to_owned(),
                can_retry: true,
                reconnecting: false,
            })
        );
        ws.handle_transcript_action_in(
            TranscriptAction::BranchFrom(format!("row-{row_key}")),
            w,
            cx,
        );
        assert!(rx.try_recv().is_err());
        ws.handle_composer_action_in(ComposerAction::RetryConnection, w, cx);
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(
            c,
            Command::Rpc { method, .. } if method == "session.resume"
        )));
    })
    .expect("offline lifecycle");
}

#[gpui::test]
fn offline_parked_slot_and_prompt_suggestion_and_empty_tabs(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://primary.example.test", "default"));
    let _ = rx.try_recv();
    let rid = bring_online(&mut client, &mut rx);
    client.event(Event::Result {
        id: rid,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "alpha", "last_session": null, "canonical_session": null, "worker_session": null}
            ]
        })),
    });
    assert!(client.new_agent_tab("alpha"));
    let (alpha_slot, mut arx) = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("fork alpha");
    let _ = arx.try_recv();
    client.event(Event::Agent {
        slot: alpha_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    client.event(Event::Agent {
        slot: alpha_slot,
        event: Box::new(Event::Connected),
    });
    while arx.try_recv().is_ok() {}
    // Keep slot 0 active (Online) while selecting alpha's tab and dropping alpha's slot.
    assert!(client.new_agent_tab("default"));
    while rx.try_recv().is_ok() {}
    let alpha_idx = client
        .tabs
        .iter()
        .position(|t| t.profile == "alpha")
        .unwrap();
    client.selected = alpha_idx;
    client.tabs[alpha_idx].chat.push("user", "ping".into());
    client.tabs[alpha_idx].chat.provider_wait = "waiting".into();
    client.event(Event::Agent {
        slot: alpha_slot,
        event: Box::new(Event::Disconnected(DROP.into())),
    });

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(ws.is_live_online(cx));
        assert!(!ws.is_active_tab_online(cx));
        assert!(ws.workspace.composer.send_disabled);
        assert!(ws.workspace.transcript.provider_wait.is_none());
        let g = &cx.global::<Pcg>().0;
        let flags = block_flags(g, &g.tabs[alpha_idx], &ws.live, &ws.workspace.composer);
        assert!(flags.input_disabled);
        assert!(
            ws.workspace
                .composer
                .connection_notice
                .as_ref()
                .is_some_and(|n| {
                    n.message == "primary.example.test is unreachable" && n.can_retry
                })
        );

        // Retry dials only alpha's parked slot and leaves slot 0 untouched.
        while rx.try_recv().is_ok() {}
        ws.handle_composer_action_in(ComposerAction::RetryConnection, w, cx);
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .all(|c| !matches!(c, Command::Connect(_) | Command::Disconnect))
        );
        assert!(matches!(arx.try_recv(), Ok(Command::Connect(a)) if a.profile == "alpha"));

        // Empty tabs branch clears send_disabled and connection_notice.
        let mut empty = Client::new(unbounded_channel().0);
        empty.tabs.clear();
        let up = GatewayPortalUpstream::offline();
        let mut live = LiveState::new(up.shared_client());
        let (mut lw, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
        lw.composer.send_disabled = true;
        lw.composer.connection_notice = Some(ConnectionNotice {
            message: "stale".into(),
            can_retry: true,
            reconnecting: false,
        });
        project_client(&empty, &mut live, &mut lw, &mut sh);
        assert!(!lw.composer.send_disabled && lw.composer.connection_notice.is_none());

        // Different profile redial via connect_connection clears draft.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Disconnected(DROP.into()));
            g.0.selected = 0;
        });
        ws.workspace.composer.text = "drop me".into();
        ws.connect_connection(conn("https://primary.example.test", "writer"), w, cx);
        assert!(ws.workspace.composer.text.is_empty());
    })
    .expect("parked slot checks");
}

#[gpui::test]
fn offline_retrying_tab_keeps_gateway_online_for_workspace_actions(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://homelab.example.test", "default"));
    let _ = rx.try_recv();
    let _ = bring_online(&mut client, &mut rx);
    let retrying_view = client.tabs[0].view_id;
    client.tabs[0].retry = true;

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        while rx.try_recv().is_ok() {}
        assert!(ws.is_live_online(cx));
        assert!(!ws.is_active_tab_online(cx));
        assert!(!ws.is_view_online(retrying_view, cx));

        // Tab-scoped submit and attach remain blocked while the active tab is retrying.
        ws.workspace.composer.text = "hold while retrying".into();
        ws.submit_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "hold while retrying");
        assert!(rx.try_recv().is_err());
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some("Connect to a Hermes server to send messages")
        );

        ws.attach_paths(vec![PathBuf::from("blocked.txt")], cx);
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some("Attach unavailable")
        );

        // Gateway-wide archive passes the online gate (no false-offline toast).
        ws.sidebar_extra(SidebarAction::ArchiveSession("sess-2".into()), w, cx);
        let archive_toast = ws.shell.toasts.last().expect("archive toast");
        assert_eq!(
            archive_toast.message.as_deref(),
            Some("Gateway HTTP client is not ready.")
        );

        // Gateway-wide new chat opens a second healthy tab instead of reporting offline.
        ws.start_new_chat(w, cx);
        let healthy_view = {
            let g = &cx.global::<Pcg>().0;
            assert_eq!(g.tabs.len(), 2);
            g.tabs[g.selected].view_id
        };
        assert_ne!(healthy_view, retrying_view);
        assert!(ws.is_live_online(cx));
        assert!(ws.is_active_tab_online(cx));
        assert!(ws.is_view_online(healthy_view, cx));
        assert!(!ws.is_view_online(retrying_view, cx));

        // Dropping the gateway itself marks both gateway-wide and tab checks offline.
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Disconnected(DROP.into())));
        assert!(!ws.is_live_online(cx));
        assert!(!ws.is_active_tab_online(cx));
        ws.start_new_chat(w, cx);
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some("Connect to a Hermes server first")
        );
    })
    .expect("retrying tab gateway checks");
}

#[test]
fn non_retryable_non_auth_lost_allows_manual_retry_unless_one_use() {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://homelab.example.test", "default"));
    let _ = rx.try_recv();
    client.event(Event::Connecting(String::new()));
    client.event(Event::Disconnected("Gateway TLS error".into()));
    assert!(!client.recovery.retryable);
    assert!(client.tab_can_manual_retry(&client.tabs[0]));

    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let mut lw = LoadedWorkspace::empty(None);
    sync_composer_connection(&client, &client.tabs[0], &mut live, &mut lw, true);
    assert_eq!(
        lw.composer.connection_notice,
        Some(ConnectionNotice {
            message: "homelab.example.test is unreachable".into(),
            can_retry: true,
            reconnecting: false,
        })
    );

    client.one_use = true;
    assert!(!client.tab_can_manual_retry(&client.tabs[0]));
    sync_composer_connection(&client, &client.tabs[0], &mut live, &mut lw, true);
    assert!(!lw.composer.connection_notice.as_ref().unwrap().can_retry);

    client.one_use = false;
    client.dial();
    let _ = rx.try_recv();
    client.event(Event::Connecting(String::new()));
    client.event(Event::Disconnected(
        "Gateway closed the connection (code 4401)".into(),
    ));
    sync_composer_connection(&client, &client.tabs[0], &mut live, &mut lw, true);
    assert_eq!(
        lw.composer.connection_notice,
        Some(ConnectionNotice {
            message: strings::BOOT_ERRORS_SIGN_IN_AGAIN.to_owned(),
            can_retry: false,
            reconnecting: false,
        })
    );
}

#[gpui::test]
fn escalation_toast_retry_timer_wake_and_command_wiring(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://homelab.example.test", "default"));
    let _ = rx.try_recv();
    let _ = bring_online(&mut client, &mut rx);
    while rx.try_recv().is_ok() {}

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        // Non-retryable escalation does not show the persistent retry toast.
        sync_escalation_toast(ws, Phase::Lost, true, false, cx);
        assert!(ws.shell.toasts.iter().all(|t| t.id != GW_LOST_TOAST_ID));

        // Escalated retryable outage pushes once with Reconnect now action; stays dismissed until Online.
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        let toast = ws
            .shell
            .toasts
            .iter()
            .find(|t| t.id == GW_LOST_TOAST_ID)
            .expect("escalation toast");
        assert_eq!(toast.tone, ToastTone::Warning);
        assert_eq!(toast.title, strings::BOOT_ERRORS_GATEWAY_CONNECTION_LOST);
        assert_eq!(
            toast.message.as_deref(),
            Some(strings::BOOT_ERRORS_GATEWAY_CONNECTION_LOST_DETAIL)
        );
        assert_eq!(
            toast.action_label.as_deref(),
            Some(strings::BOOT_ERRORS_RECONNECT_NOW)
        );
        assert_eq!(toast.action_command.as_deref(), Some(RECONNECT_NOW_CMD));

        ws.shell.dismiss_toast(GW_LOST_TOAST_ID);
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        assert!(ws.shell.toasts.iter().all(|t| t.id != GW_LOST_TOAST_ID));

        // Online resets and dismisses; a subsequent outage can push again.
        sync_escalation_toast(ws, Phase::Online, false, false, cx);
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        assert!(ws.shell.toasts.iter().any(|t| t.id == GW_LOST_TOAST_ID));
        sync_escalation_toast(ws, Phase::Online, false, false, cx);
        assert!(ws.shell.toasts.iter().all(|t| t.id != GW_LOST_TOAST_ID));

        // Flipping an escalated retryable outage to non-retryable Lost clears the toast.
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        assert!(ws.shell.toasts.iter().any(|t| t.id == GW_LOST_TOAST_ID));
        sync_escalation_toast(ws, Phase::Lost, true, false, cx);
        assert!(ws.shell.toasts.iter().all(|t| t.id != GW_LOST_TOAST_ID));

        // arm_retry_timer arms new IDs, preserves matching ID, and clears on None.
        arm_retry_timer(ws, Some((11, Duration::from_secs(60))), w, cx);
        assert_eq!(ws.live.last_retry_id, Some(11));
        arm_retry_timer(ws, Some((12, Duration::from_secs(60))), w, cx);
        assert_eq!(ws.live.last_retry_id, Some(12));
        arm_retry_timer(ws, None, w, cx);
        assert_eq!(ws.live.last_retry_id, None);

        // state_preset suppresses wake forwarding even in live mode.
        ws.options.state_preset = Some("01-empty".into());
        assert_eq!(
            handle_window_wake(ws, WakeSignal::WindowFocus, w, cx),
            WakeAction::Ignored
        );
        assert!(rx.try_recv().is_err());
        ws.options.state_preset = None;

        // handle_window_wake probes while Online and redials when Lost && retryable.
        assert_eq!(
            handle_window_wake(ws, WakeSignal::WindowFocus, w, cx),
            WakeAction::Probed
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ProbeLiveness)));

        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Disconnected(
                "Gateway closed the connection (code 1000)".into(),
            ));
        });
        assert_eq!(
            handle_window_wake(ws, WakeSignal::NetworkOnline, w, cx),
            WakeAction::Reconnected
        );
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));

        // Skips non-retryable and one_use Lost states (independent of holdoff).
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.wake = Default::default();
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Disconnected("Gateway TLS error".into()));
        });
        assert_eq!(
            handle_window_wake(ws, WakeSignal::PowerResume, w, cx),
            WakeAction::Ignored
        );
        assert!(rx.try_recv().is_err());

        // gateway:reconnect-now command reconnects and dismisses the escalation toast.
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        assert!(ws.shell.toasts.iter().any(|t| t.id == GW_LOST_TOAST_ID));
        ws.handle_shell_action(ShellAction::RunCommand(RECONNECT_NOW_CMD.into()), w, cx);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        assert!(ws.shell.toasts.iter().all(|t| t.id != GW_LOST_TOAST_ID));

        // Empty-tabs Lost falls back to force_reconnect; one_use stays ignored.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Disconnected("Gateway TLS error".into()));
            g.0.tabs.clear();
        });
        retry_active_connection(ws, Some(w), cx);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));

        cx.update_global::<Pcg, _>(|g, _| {
            g.0.wake = Default::default();
            g.0.phase = Phase::Lost;
            g.0.recovery.retryable = true;
            g.0.one_use = true;
        });
        assert_eq!(
            handle_window_wake(ws, WakeSignal::PowerResume, w, cx),
            WakeAction::Ignored
        );
        assert!(rx.try_recv().is_err());
    })
    .expect("escalation, timer, wake, and command wiring");
}

#[gpui::test]
fn a_painted_chat_says_updates_are_paused_only_after_two_seconds(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, _rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(conn("https://homelab.example.test", "default"));
        client.event(Event::Connecting(String::new()));
        client.tabs[0].chat.stored = "s1".into();
        client.tabs[0].chat.push("assistant", "painted".into());
        cx.set_global(Pcg(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let notice = |v: &mut VisualTestContext| {
        win.update(v, |ws, _, _| {
            ws.workspace.composer.connection_notice.clone()
        })
        .unwrap()
    };
    win.update(&mut v, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    assert_eq!(notice(&mut v), None);
    v.executor().advance_clock(PAUSED_NOTICE_DELAY / 2);
    v.run_until_parked();
    assert_eq!(notice(&mut v), None, "a normal switch stays quiet");
    v.executor().advance_clock(PAUSED_NOTICE_DELAY);
    v.run_until_parked();
    let shown = notice(&mut v).expect("reconnecting notice");
    // Desktop `connection-status.ts:193-198,212` shows calm `chatReconnecting` while waiting.
    assert_eq!(shown.message, strings::DESKTOP_CHAT_RECONNECTING);
    assert!(shown.reconnecting);
    assert!(!shown.can_retry);
}

#[gpui::test]
fn a_stopped_hermes_says_so_in_place_of_the_lost_connection(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let win = cx.add_window(|_, cx| {
        let base = LoadedWorkspace::empty(None);
        let options = RuntimeOptions::default();
        WingsWorkspace::from_loaded(base, ConnectionMode::Connected, options, cx)
    });
    win.update(cx, |ws, _, cx| {
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        tell_stopped(ws, cx);
        // The outage goes on; it stays one message.
        sync_escalation_toast(ws, Phase::Lost, true, true, cx);
        assert_eq!(ws.shell.toasts.len(), 1);
        let toast = &ws.shell.toasts[0];
        assert_eq!(toast.title, strings::BOOT_ERRORS_BACKEND_STOPPED);
        assert_eq!(toast.action_command.as_deref(), Some(RECONNECT_NOW_CMD));
        let label = toast.action_label.as_deref();
        assert_eq!(label, Some(strings::BOOT_ERRORS_RESTART_HERMES));
        // It leaves when Hermes is back.
        sync_escalation_toast(ws, Phase::Online, false, false, cx);
        assert!(ws.shell.toasts.is_empty());
    })
    .unwrap();
}
