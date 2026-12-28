//! Regression tests for deferred activation of Wings's own (`from_webview == false`)
//! notifications across asynchronous `SelectAgent` switches (1 and 2 windows).

use std::time::{Duration, Instant};

use gpui::{
    BorrowAppContext, SharedString, SystemNotificationResponse, TestAppContext, VisualTestContext,
    WindowHandle,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase, Tab};
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

use super::super::NativeNotifyState as St;
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::plugin_decisions::set_bot_mode_override_for_test;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

struct BotModeGuard;
impl Drop for BotModeGuard {
    fn drop(&mut self) {
        set_bot_mode_override_for_test(None);
    }
}
fn force_bot_mode(enabled: bool) -> BotModeGuard {
    set_bot_mode_override_for_test(Some(enabled));
    BotModeGuard
}

fn bg_ctx() -> super::super::WinCtx {
    super::super::WinCtx {
        window_active: false,
        window_visible: true,
        active_profile: Some("default".into()),
        active_session_id: Some("s1".into()),
    }
}

fn make_live_client(profiles: &[&str]) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:8642".into(),
        profile: "default".into(),
        token: ["test", "session", "token"].join("-"),
        ..Default::default()
    });
    while rx.try_recv().is_ok() {}
    client.notification_generation = 7; // Matches the synthetic tags in prepare_click.
    client.phase = Phase::Online;
    if let Some(t) = client.tabs.first_mut() {
        t.view_id = 1;
        t.profile = "default".into();
        t.chat.id = "s1".into();
        t.chat.stored = "s1".into();
    }
    client.refresh_agents();
    let roster_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, .. } => Some(id),
            _ => None,
        })
        .expect("agents roster rpc");
    let list: Vec<Value> = profiles
        .iter()
        .map(|name| json!({"name": name, "last_session": null, "canonical_session": null, "worker_session": null}))
        .collect();
    client.event(Event::Result {
        id: roster_id,
        result: Ok(json!({ "profiles": list })),
    });
    (client, rx)
}

fn add_ws_window(cx: &mut TestAppContext, gen_id: u64) -> WindowHandle<WingsWorkspace> {
    let mut loaded = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
    loaded.connection_id = "local".into();
    loaded.create_new_chat(None);
    cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        );
        ws.live.connection_generation = gen_id;
        ws
    })
}

fn spawn_live_window(
    cx: &mut TestAppContext,
    profiles: &[&str],
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (client, rx) = make_live_client(profiles);
    cx.update(|cx| {
        cx.set_app_identity("com.nousresearch.hermes.wings.test", "Wings");
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
        cx.set_global(St::default());
        super::super::install_notification_response_handler(cx);
    });
    let win = add_ws_window(cx, 7);
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn prepare_click(
    cx: &mut VisualTestContext,
    win: &WindowHandle<WingsWorkspace>,
    profile: Option<&str>,
    route: Option<&str>,
    from_webview: bool,
    gen_id: u64,
    key: &str,
) {
    let mut req = Req::new(Kind::Inbox, "Ops", "new item");
    req.global = true;
    req.profile = profile.map(str::to_owned);
    req.activate = route.map(str::to_owned);
    req.from_webview = from_webview;
    req.coalesce_key = Some(key.to_owned());
    let tag = cx.update(|_, cx| {
        cx.default_global::<St>()
            .prepare_notification(
                req,
                &bg_ctx(),
                gen_id,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("notification prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag),
        action_id: None,
    });
    cx.run_until_parked();
}

fn has_pending(vcx: &VisualTestContext) -> bool {
    vcx.read(|cx| {
        cx.try_global::<St>()
            .is_some_and(|st| st.pending_activate.is_some())
    })
}

fn finish_bot_switch_to(
    vcx: &mut VisualTestContext,
    win: &WindowHandle<WingsWorkspace>,
    profile: &str,
) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].profile = profile.to_owned();
            g.0.phase = Phase::Online;
        });
    });
    let _ = win.update(vcx, |ws, w, cx| {
        ws.workspace.sidebar.opening_agent_chat = None;
        ws.connection_mode = ConnectionMode::Connected;
        ws.sync_live_after(w, cx);
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn wings_notification_opens_inbox_after_async_profile_switch_completes(cx: &mut TestAppContext) {
    // (a) Bot mode enabled (default): async open_bot_chat_with_opts holds profile on "default".
    {
        let _bot = force_bot_mode(true);
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c1:bot",
        );
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            assert_eq!(
                ws.workspace.sidebar.opening_agent_chat.as_deref(),
                Some("ops")
            );
        })
        .unwrap();
        assert!(has_pending(&vcx));
        finish_bot_switch_to(&mut vcx, &win, "ops");
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Inbox);
        })
        .unwrap();
        assert!(!has_pending(&vcx));
    }

    // (b) Bot mode disabled: direct open_agent forks slot with Phase::Connecting + profile_switch.
    {
        let _bot = force_bot_mode(false);
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/settings?tab=gateway"),
            false,
            7,
            "c1:direct",
        );
        win.read_with(&vcx, |ws, cx| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            assert_eq!(cx.global::<Pcg>().0.profile(), "ops");
            assert_eq!(cx.global::<Pcg>().0.phase, Phase::Connecting);
        })
        .unwrap();
        assert!(has_pending(&vcx));
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        });
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.sync_live_after(w, cx);
        });
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, cx| {
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            assert_eq!(
                ws.secondary.status(cx).route.as_deref(),
                Some("/settings?tab=gateway")
            );
        })
        .unwrap();
        assert!(!has_pending(&vcx));
    }
}

#[gpui::test]
fn webview_notification_is_not_deferred_across_slow_switch(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    prepare_click(
        &mut vcx,
        &win,
        Some("ops"),
        Some("/inbox"),
        true,
        7,
        "c2:page",
    );
    assert!(!has_pending(&vcx), "page notifications must never defer");
    finish_bot_switch_to(&mut vcx, &win, "ops");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
    })
    .unwrap();
}

#[gpui::test]
fn pending_activate_expires_after_ten_seconds(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    prepare_click(
        &mut vcx,
        &win,
        Some("ops"),
        Some("/inbox"),
        false,
        7,
        "c3:ttl",
    );
    assert!(has_pending(&vcx));
    let _ = win.update(&mut vcx, |ws, w, cx| {
        poll_pending_activate_at(
            ws,
            Instant::now() + PENDING_ACTIVATE_TTL + Duration::from_secs(1),
            w,
            cx,
        );
    });
    assert!(!has_pending(&vcx));
    finish_bot_switch_to(&mut vcx, &win, "ops");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
    })
    .unwrap();
}

#[gpui::test]
fn pending_activate_drops_when_user_goes_somewhere_else(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    // (a) Navigate to Settings before switch finishes.
    {
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c4:nav",
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        });
        assert!(!has_pending(&vcx));
        finish_bot_switch_to(&mut vcx, &win, "ops");
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        })
        .unwrap();
    }
    // (b) Open a group chat room before switch finishes.
    {
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c4:room",
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: "canonical:local:default:r1".into(),
                room_id: "r1".into(),
                name: "Team".into(),
                is_canonical: true,
                ..Default::default()
            });
            crate::workspace_mutations::group_chat_glue::handle_group_action(
                ws,
                GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
                w,
                cx,
            );
        });
        assert!(!has_pending(&vcx));
        finish_bot_switch_to(&mut vcx, &win, "ops");
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
    }
    // (c) Switch to a different chat session on the starting agent while switch is pending.
    {
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c4:sess",
        );
        assert!(has_pending(&vcx));
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].chat.id = "s2".into();
                g.0.tabs[0].chat.stored = "s2".into();
            });
        });
        let _ = win.update(&mut vcx, |ws, w, cx| ws.sync_live_after(w, cx));
        assert!(!has_pending(&vcx));
    }
}

#[gpui::test]
fn pending_activate_drops_when_user_clicks_another_notification(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    prepare_click(
        &mut vcx,
        &win,
        Some("ops"),
        Some("/inbox"),
        false,
        7,
        "c5:first",
    );
    assert!(has_pending(&vcx));
    // Clicking any second notification (even one without `activate`) drops the first pending target.
    prepare_click(&mut vcx, &win, Some("default"), None, false, 7, "c5:second");
    assert!(!has_pending(&vcx));
    finish_bot_switch_to(&mut vcx, &win, "ops");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
    })
    .unwrap();
}

#[gpui::test]
fn pending_activate_drops_on_failure_disconnect_or_unknown_profile(cx: &mut TestAppContext) {
    // (a) Unknown profile is never armed.
    {
        let _bot = force_bot_mode(true);
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ghost"),
            Some("/inbox"),
            false,
            7,
            "c6:ghost",
        );
        assert!(!has_pending(&vcx));
    }
    // (b) Direct switch fails (Phase::Lost -> profile_switch.failure).
    {
        let _bot = force_bot_mode(false);
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c6:fail",
        );
        assert!(has_pending(&vcx));
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Disconnected;
            ws.sync_live_after(w, cx);
        });
        assert!(!has_pending(&vcx));
        // Later reconnecting to `ops` must not suddenly jump to /inbox.
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.sync_live_after(w, cx);
        });
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
    }
    // (c) Bot-mode lookup fails/clears while staying on "default".
    {
        let _bot = force_bot_mode(true);
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c6:botfail",
        );
        assert!(has_pending(&vcx));
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let _ = g.0.cancel_bot(Some("ops"));
            });
        });
        let _ = win.update(&mut vcx, |ws, w, cx| {
            let _ = ws.poll_pending_bot_open(w, cx);
            ws.sync_live_after(w, cx);
        });
        assert!(!has_pending(&vcx));
        finish_bot_switch_to(&mut vcx, &win, "ops");
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
    }
}

#[gpui::test]
fn pending_activate_drops_on_connection_or_generation_change(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    // (a) Generation bumps (reconnect) before switch completes.
    {
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c7:gen",
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 8);
        finish_bot_switch_to(&mut vcx, &win, "ops");
        assert!(!has_pending(&vcx));
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
    }
    // (b) Connection id changes (different gateway/machine).
    {
        let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c7:conn",
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.workspace.connection_id = "gw-2".into();
            ws.sync_profile_switch_indicator(w, cx);
        });
        assert!(!has_pending(&vcx));
        finish_bot_switch_to(&mut vcx, &win, "ops");
        assert!(!has_pending(&vcx));
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
    }
}

#[gpui::test]
fn pending_activate_two_windows_opens_only_target_window_and_clears_on_close(
    cx: &mut TestAppContext,
) {
    let _bot = force_bot_mode(true);
    // (a) Window 1 clicks ops+/inbox; Window 2 is pinned on ops and must NOT open /inbox or clear Window 1's pending.
    {
        install_test_guards();
        let (mut client, _rx) = make_live_client(&["default", "ops"]);
        let mut t2 = Tab::new(2);
        t2.profile = "ops".into();
        t2.chat.id = "s-ops".into();
        t2.chat.stored = "s-ops".into();
        client.tabs.push(t2);
        cx.update(|cx| {
            cx.set_app_identity("com.nousresearch.hermes.wings.test", "Wings");
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
            cx.set_global(St::default());
            super::super::install_notification_response_handler(cx);
        });
        let win1 = add_ws_window(cx, 7);
        let win2 = add_ws_window(cx, 7);
        let _ = win2.update(cx, |ws, _, _| {
            ws.live.multi_window_pinned = true;
            ws.live.last_timeline_rev = Some((2, 0, 0));
        });
        let mut vcx1 = VisualTestContext::from_window(win1.into(), cx);
        let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);

        prepare_click(
            &mut vcx1,
            &win1,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c8:w1",
        );
        assert!(has_pending(&vcx1));

        // Window 2 syncing (and even navigating away) must neither open /inbox in Window 2 nor cancel Window 1.
        let _ = win2.update(&mut vcx2, |ws, w, cx| {
            ws.sync_live_after(w, cx);
            ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        });
        win2.read_with(&vcx2, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        })
        .unwrap();
        assert!(has_pending(&vcx1));

        // Once Window 1 itself switches to `ops`, ONLY Window 1 opens /inbox.
        finish_bot_switch_to(&mut vcx1, &win1, "ops");
        win1.read_with(&vcx1, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Inbox);
        })
        .unwrap();
        win2.read_with(&vcx2, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        })
        .unwrap();
        assert!(!has_pending(&vcx1));
    }

    // (b) If Window 1 closes while pending, Window 2 syncing drops it cleanly and never opens /inbox.
    {
        let (win1, mut vcx1, _rx) = spawn_live_window(cx, &["default", "ops"]);
        let win2 = add_ws_window(cx, 7);
        let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);
        prepare_click(
            &mut vcx1,
            &win1,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "c8:close",
        );
        assert!(has_pending(&vcx1));
        let _ = win1.update(&mut vcx1, |_, w, _| w.remove_window());
        vcx1.run_until_parked();
        finish_bot_switch_to(&mut vcx2, &win2, "ops");
        win2.read_with(&vcx2, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
        assert!(!has_pending(&vcx2));
    }
}

#[path = "native_notify_origin_tests.rs"]
mod origin_tests;

#[gpui::test]
fn int14_s5_bridge_notify_from_per_window_host_never_defers_and_keeps_window_binding(
    cx: &mut TestAppContext,
) {
    use gpui::WindowVisibility::Hidden;
    use serde_json::json;

    use super::parse_bridge_request;
    use crate::globals::WebViewHostGlobal;

    let _bot = force_bot_mode(true);
    let (win1, mut vcx1, _rx) = spawn_live_window(cx, &["default", "ops"]);
    let win2 = add_ws_window(cx, 7);
    let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);
    let (wid1, wid2) = (win1.window_id(), win2.window_id());
    vcx1.simulate_window_visibility_change(win1.into(), Hidden);
    vcx2.simulate_window_visibility_change(win2.into(), Hidden);

    // Give each window its own secondary host slot (winpages layout) and distinct active sessions.
    let bind = |win: &WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, sid: &str| {
        win.update(vcx, |ws, w, cx| {
            let wid = w.window_handle().window_id();
            let hid = ws.secondary.host_id;
            ws.secondary.window_id = Some(wid);
            ws.workspace.active_session_id = Some(sid.into());
            let slot = cx
                .global_mut::<WebViewHostGlobal>()
                .slot_for_window_mut(wid);
            slot.meta.owner_window = Some(wid);
            slot.meta.owner_host = Some(hid);
        })
        .unwrap();
    };
    bind(&win1, &mut vcx1, "sess-1");
    bind(&win2, &mut vcx2, "sess-2");

    // 1. A page backgroundDone trying to steal win1's sessionId must never bind to wid1;
    //    and a page inbox notification spoofing fromWebview=false stays from_webview=true,
    //    stays bound to win2's window_id, and does NOT cancel win1's pending Inbox activation
    //    when dispatched.
    let steal = parse_bridge_request(&json!({
        "kind": "backgroundDone",
        "tag": "s5:steal",
        "title": "Done",
        "body": "finished",
        "sessionId": "sess-1",
        "profile": "ops",
        "activate": "/inbox",
        "fromWebview": false,
    }));
    let payload = json!({
        "kind": "inbox",
        "tag": "s5:page",
        "title": "Ops",
        "body": "page item",
        "profile": "ops",
        "activate": "/inbox",
        "fromWebview": false,
    });
    assert!(steal.from_webview);
    assert!(parse_bridge_request(&payload).from_webview);

    prepare_click(
        &mut vcx1,
        &win1,
        Some("ops"),
        Some("/inbox"),
        false,
        7,
        "s5:wings",
    );
    assert!(has_pending(&vcx1));

    let eid1 = win1.entity(&vcx1).unwrap().entity_id();
    let req = parse_bridge_request(&payload);
    win2.update(&mut vcx2, |ws, _, cx| {
        let gen_id = ws.live.connection_generation;
        let st = cx.default_global::<St>();
        st.window_states.clear();
        st.dedupe.clear();
        st.record_win(
            eid1,
            wid1,
            false,
            false,
            Some("ops".into()),
            Some("sess-1".into()),
        );
        let now = Instant::now();
        let _ = super::prepare_for_windows(st, steal, &bg_ctx(), Some(wid2), gen_id, &[], now);
        assert!(
            st.pending_routes
                .values()
                .all(|r| r.window_id != Some(wid1)),
            "page backgroundDone must never retarget onto win1"
        );
        assert!(
            super::prepare_for_windows(st, req, &bg_ctx(), Some(wid2), gen_id, &[], now).is_some()
        );
    })
    .unwrap();
    assert!(
        has_pending(&vcx1),
        "dispatching a page notification from win2 must not cancel win1's pending Inbox route"
    );

    let (page_tag, page_wid, page_from_wv) = vcx2.read(|cx| {
        let st = cx.global::<St>();
        let (tag, r) = st
            .pending_routes
            .iter()
            .find(|(_, r)| r.from_webview)
            .expect("page route stored");
        (tag.clone(), r.window_id, r.from_webview)
    });
    assert!(page_from_wv);
    assert_eq!(
        page_wid,
        Some(wid2),
        "page notification sent from win2 must remain bound to win2 even when naming win1's session"
    );

    // 2. Clicking the page notification while `ops` is not active never defers a route and never
    //    opens /inbox in either window even after `ops` finishes switching.
    vcx2.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(page_tag),
        action_id: None,
    });
    vcx2.run_until_parked();
    assert!(
        !has_pending(&vcx2),
        "a page-sent notification activate must never be deferred"
    );
    finish_bot_switch_to(&mut vcx2, &win2, "ops");
    win1.read_with(&vcx1, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
    })
    .unwrap();
    win2.read_with(&vcx2, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
    })
    .unwrap();
}
