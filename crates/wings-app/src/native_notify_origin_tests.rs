//! Tests for deferred Wings notification activation across starting destinations
//! (`Settings`, `Library`, group chat, `Chats`) with bot mode both on and off,
//! using the real forked-agent / `poll_pending_bot_open` completion paths.

use std::time::Instant;

use gpui::{BorrowAppContext, TestAppContext};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Phase;
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

use super::{force_bot_mode, has_pending, prepare_click, spawn_live_window};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::ConnectionMode;

#[derive(Clone, Copy, Debug)]
enum Start {
    Settings,
    Library,
    GroupChat,
    Chats,
}

fn take_fork(rx: &mut UnboundedReceiver<Command>) -> (u64, UnboundedReceiver<Command>) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { slot, commands } = cmd {
            return (slot, commands);
        }
    }
    panic!("expected Command::Fork for ops");
}

fn take_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> u64 {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == want
        {
            return id;
        }
    }
    panic!("expected rpc {want}");
}

fn slot_ev(cx: &mut TestAppContext, slot: u64, ev: Event) {
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Agent {
            slot,
            event: Box::new(ev),
        });
    });
}

fn setup_start(
    start: Start,
    win: &gpui::WindowHandle<crate::workspace::WingsWorkspace>,
    vcx: &mut gpui::VisualTestContext,
) {
    let _ = win.update(vcx, |ws, w, cx| match start {
        Start::Settings => ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx),
        Start::Library => ws.navigate_to(NavDestination::Library, Instant::now(), w, cx),
        Start::Chats => {}
        Start::GroupChat => {
            ws.sync_live_after(w, cx);
            crate::workspace_mutations::group_chat_glue::sync_for_render(ws, cx);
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
            assert!(ws.group_chats.active_room.is_some());
        }
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn pending_activate_succeeds_from_all_starts_in_both_bot_modes(cx: &mut TestAppContext) {
    let mut failures = Vec::new();
    for bot_mode in [true, false] {
        for start in [
            Start::Settings,
            Start::Library,
            Start::GroupChat,
            Start::Chats,
        ] {
            let _bot = force_bot_mode(bot_mode);
            let (win, mut vcx, mut rx) = spawn_live_window(cx, &["default", "ops"]);
            setup_start(start, &win, &mut vcx);
            while rx.try_recv().is_ok() {}

            let key = format!("orig:{bot_mode}:{start:?}");
            prepare_click(&mut vcx, &win, Some("ops"), Some("/inbox"), false, 7, &key);
            if !has_pending(&vcx) {
                failures.push(format!("bot={bot_mode} start={start:?}: not armed"));
                continue;
            }
            if bot_mode && matches!(start, Start::GroupChat) {
                assert!(
                    win.read_with(&vcx, |ws, _| ws.group_chats.active_room.is_some())
                        .unwrap(),
                    "group room must remain open while bot-mode switch is in flight"
                );
            }

            if bot_mode {
                let (slot, mut srx) = take_fork(&mut rx);
                slot_ev(cx, slot, Event::Connecting(String::new()));
                slot_ev(cx, slot, Event::Connected);
                let _ = win.update(&mut vcx, |ws, w, cx| {
                    let _ = ws.poll_live_housekeeping(w, cx);
                });
                let list_id = take_rpc(&mut srx, "session.list");
                slot_ev(
                    cx,
                    slot,
                    Event::Result {
                        id: list_id,
                        result: Ok(json!({
                            "scope": "stored",
                            "sessions": [{
                                "id": "bot-r",
                                "session_id": "bot-t",
                                "resolved_id": "bot-t",
                                "root_title": "Bot Chat",
                                "title": ""
                            }]
                        })),
                    },
                );
                let _ = win.update(&mut vcx, |ws, w, cx| {
                    let _ = ws.poll_live_housekeeping(w, cx);
                });
                let res_id = take_rpc(&mut srx, "session.resume");
                slot_ev(
                    cx,
                    slot,
                    Event::Result {
                        id: res_id,
                        result: Ok(json!({
                            "session_id": "bot-t",
                            "stored_session_id": "bot-t",
                            "subscription_id": "bot-s",
                            "messages": []
                        })),
                    },
                );
                let _ = win.update(&mut vcx, |ws, w, cx| {
                    let _ = ws.poll_pending_bot_open(w, cx);
                    ws.sync_live_after(w, cx);
                });
            } else {
                let _fork = take_fork(&mut rx);
                vcx.update(|_, cx| {
                    cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
                });
                let _ = win.update(&mut vcx, |ws, w, cx| {
                    ws.connection_mode = ConnectionMode::Connected;
                    ws.sync_live_after(w, cx);
                });
            }
            vcx.run_until_parked();
            let got = win.read_with(&vcx, |ws, _| ws.shell.active_nav).unwrap();
            let pend = has_pending(&vcx);
            if got != NavDestination::Inbox || pend {
                failures.push(format!(
                    "bot={bot_mode} start={start:?}: active_nav={got:?} pending={pend}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "failed origin matrix:\n{}",
        failures.join("\n")
    );
}

#[gpui::test]
fn pending_activate_survives_navigate_to_chats_on_online_and_still_cancels_on_user_nav(
    cx: &mut TestAppContext,
) {
    // 1) Bot mode off, Settings with `navigate_to_chats_on_online = true`: switch-driven move to
    // Chats when coming online must NOT cancel /inbox.
    {
        let _bot = force_bot_mode(false);
        let (win, mut vcx, mut rx) = spawn_live_window(cx, &["default", "ops"]);
        setup_start(Start::Settings, &win, &mut vcx);
        let _ = win.update(&mut vcx, |ws, _, _| {
            ws.live.navigate_to_chats_on_online = true;
            ws.live.last_phase = Some(Phase::Connecting);
        });
        while rx.try_recv().is_ok() {}
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "orig:online-nav",
        );
        assert!(has_pending(&vcx));
        let _fork = take_fork(&mut rx);
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        });
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.sync_live_after(w, cx);
        });
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, NavDestination::Inbox);
        })
        .unwrap();
    }

    // 2) User manually navigating from Settings to Library (or to Chats) while pending MUST cancel.
    for dest in [NavDestination::Library, NavDestination::Chats] {
        let _bot = force_bot_mode(false);
        let (win, mut vcx, mut rx) = spawn_live_window(cx, &["default", "ops"]);
        setup_start(Start::Settings, &win, &mut vcx);
        while rx.try_recv().is_ok() {}
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            &format!("orig:user-{dest:?}"),
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.navigate_to(dest, Instant::now(), w, cx);
            ws.sync_profile_switch_indicator(w, cx);
        });
        assert!(!has_pending(&vcx), "user nav to {dest:?} must cancel");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        });
        let _ = win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.sync_live_after(w, cx);
        });
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shell.active_nav, dest);
        })
        .unwrap();
    }

    // 3) User manually closing the group chat (or opening a second room) in bot mode MUST cancel.
    {
        let _bot = force_bot_mode(true);
        let (win, mut vcx, mut rx) = spawn_live_window(cx, &["default", "ops"]);
        setup_start(Start::GroupChat, &win, &mut vcx);
        while rx.try_recv().is_ok() {}
        prepare_click(
            &mut vcx,
            &win,
            Some("ops"),
            Some("/inbox"),
            false,
            7,
            "orig:user-room-close",
        );
        assert!(has_pending(&vcx));
        let _ = win.update(&mut vcx, |ws, w, cx| {
            crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
            ws.sync_profile_switch_indicator(w, cx);
        });
        assert!(!has_pending(&vcx), "user closing room must cancel");
    }
}

#[gpui::test]
fn closed_window_prunes_notify_window_state_and_pending_activate_immediately(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    let wid = win.window_id();
    prepare_click(
        &mut vcx,
        &win,
        Some("ops"),
        Some("/inbox"),
        false,
        7,
        "soak:close",
    );
    assert!(has_pending(&vcx));
    let had_state = vcx.read(|cx| {
        cx.try_global::<super::St>()
            .is_some_and(|st| st.window_states.values().any(|f| f.0 == wid))
    });
    assert!(had_state);
    let _ = win.update(&mut vcx, |_, w, _| w.remove_window());
    vcx.run_until_parked();
    let (still_state, still_pending) = vcx.read(|cx| {
        cx.try_global::<super::St>().map_or((false, false), |st| {
            (
                st.window_states.values().any(|f| f.0 == wid),
                st.pending_activate.is_some(),
            )
        })
    });
    assert!(!still_state, "closed window must leave window_states");
    assert!(!still_pending, "closed window must clear pending_activate");
}

#[gpui::test]
fn chat_notification_leaves_the_room_and_supersedes_a_pending_agent_jump(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    setup_start(Start::GroupChat, &win, &mut vcx);
    prepare_click(&mut vcx, &win, Some("ops"), Some("/inbox"), false, 7, "ops");
    assert!(has_pending(&vcx));
    let tag = vcx.update(|_, cx| {
        let mut req = super::Req::new(super::Kind::TurnDone, "Done", "Chat ready");
        req.profile = Some("default".into());
        req.session_id = Some("s1".into());
        cx.global_mut::<super::St>()
            .prepare_notification(
                req,
                &super::bg_ctx(),
                7,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .unwrap()
            .notification
            .tag
    });
    vcx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag,
        action_id: None,
    });
    vcx.run_until_parked();
    vcx.simulate_input("hello");
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(
            ws.group_chats.active_room.is_none(),
            "room still covers chat"
        );
        assert!(
            cx.global::<Pcg>().0.bot_pending().is_none(),
            "old agent lookup still active"
        );
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("s1"));
        assert_eq!(ws.workspace.composer.text, "hello");
    })
    .unwrap();
    assert!(!has_pending(&vcx));
}

#[gpui::test]
fn inbox_notification_cannot_jump_to_an_identically_named_agent_after_reconnect(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    setup_start(Start::Library, &win, &mut vcx);
    prepare_click(
        &mut vcx,
        &win,
        Some("default"),
        Some("/inbox"),
        false,
        6,
        "old-gateway",
    );
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Library)
    })
    .unwrap();
    prepare_click(
        &mut vcx,
        &win,
        Some("default"),
        Some("/inbox"),
        false,
        7,
        "new-gateway",
    );
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Inbox)
    })
    .unwrap();
}

#[gpui::test]
fn activating_a_page_does_not_dismiss_the_hidden_chat_notification(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default"]);
    setup_start(Start::Library, &win, &mut vcx);
    vcx.deactivate_window();
    vcx.run_until_parked();
    let tag = vcx.update(|_, cx| {
        let mut req = super::Req::new(super::Kind::Input, "Your turn", "Question");
        req.profile = Some("default".into());
        req.session_id = Some("s1".into());
        cx.global_mut::<super::St>()
            .prepare_notification(
                req,
                &super::bg_ctx(),
                7,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .unwrap()
            .notification
            .tag
    });
    vcx.update(|w, _| w.activate_window());
    vcx.run_until_parked();
    let pending = |c: &gpui::VisualTestContext| {
        c.read(|cx| {
            cx.global::<super::St>()
                .pending_routes
                .contains_key(tag.as_ref())
        })
    };
    assert!(pending(&vcx), "Library is not the chat");
    vcx.deactivate_window();
    win.update(&mut vcx, |ws, w, cx| {
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx)
    })
    .unwrap();
    vcx.update(|w, _| w.activate_window());
    vcx.run_until_parked();
    assert!(
        !pending(&vcx),
        "viewed chat should dismiss its own notification"
    );
}

fn click_after_close(cx: &mut TestAppContext, replace: bool) {
    use crate::live_bridge::native_notify as notify;
    let (origin, mut first, _rx) = spawn_live_window(cx, &["default"]);
    let other = super::add_ws_window(cx, if replace { 7 } else { 0 });
    let mut second = gpui::VisualTestContext::from_window(other.into(), cx);
    setup_start(Start::Library, &other, &mut second);
    first.simulate_window_visibility_change(origin.into(), gpui::WindowVisibility::Hidden);
    second.simulate_window_visibility_change(other.into(), gpui::WindowVisibility::Hidden);
    let tag = first.update(|_, cx| {
        // Neither window counter identifies the shared connection.
        cx.global_mut::<Pcg>().0.notification_generation = u64::MAX;
        let mut req = super::Req::new(super::Kind::Inbox, "Report", "Ready");
        req.global = true;
        req.profile = Some("default".into());
        req.activate = Some("/inbox".into());
        assert!(notify::emit_batch([req], &super::bg_ctx(), Some(origin.window_id()), &[], cx).0);
        cx.global::<super::St>()
            .pending_routes
            .keys()
            .next()
            .unwrap()
            .clone()
    });
    origin
        .update(&mut first, |_, w, _| w.remove_window())
        .unwrap();
    second.run_until_parked();
    if replace {
        second.update(|_, cx| {
            let client = &mut cx.global_mut::<Pcg>().0;
            client.disconnect();
            client.connect(wings_protocol::api::Connection {
                url: "http://127.0.0.1:8643".into(),
                profile: "default".into(),
                ..Default::default()
            });
            client.phase = Phase::Online;
        });
    }
    second.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: tag.into(),
        action_id: None,
    });
    second.run_until_parked();
    other
        .read_with(&second, |ws, _| {
            assert_eq!(
                ws.shell.active_nav,
                if replace {
                    NavDestination::Library
                } else {
                    NavDestination::Inbox
                }
            );
        })
        .unwrap();
}

#[gpui::test]
fn closed_origin_uses_same_gateway_despite_different_window_generation(cx: &mut TestAppContext) {
    click_after_close(cx, false);
}

#[gpui::test]
fn closed_origin_rejects_another_gateway_despite_matching_window_generation(
    cx: &mut TestAppContext,
) {
    click_after_close(cx, true);
}

#[gpui::test]
fn pending_inbox_does_not_follow_a_new_sign_in_on_the_same_gateway(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = spawn_live_window(cx, &["default", "ops"]);
    vcx.update(|_, cx| cx.global_mut::<Pcg>().0.notification_generation = u64::MAX);
    prepare_click(
        &mut vcx,
        &win,
        Some("ops"),
        Some("/inbox"),
        false,
        u64::MAX,
        "account-a",
    );
    assert!(has_pending(&vcx));
    vcx.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.reauthenticate("synthetic-new-account".into()).unwrap();
    });
    super::finish_bot_switch_to(&mut vcx, &win, "ops");
    assert!(!has_pending(&vcx));
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats)
    })
    .unwrap();
}
