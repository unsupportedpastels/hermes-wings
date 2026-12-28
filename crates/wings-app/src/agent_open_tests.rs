use std::time::Instant;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::remote_owner;
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::model::{
    BotChatFocus, ProfileMenuAction, ProfileMenuKind, SidebarAction, encode_fleet_agent_target,
};

use super::*;
use crate::globals::register_globals;
use crate::plugin_decisions::set_bot_mode_override_for_test;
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

fn take_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> (u64, Value) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == want
        {
            return (id, params);
        }
    }
    panic!("expected rpc {want}");
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>, want: &str) -> Vec<(u64, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == want
        {
            out.push((id, params));
        }
    }
    out
}

fn take_fork(rx: &mut UnboundedReceiver<Command>) -> (u64, UnboundedReceiver<Command>) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { slot, commands } = cmd {
            return (slot, commands);
        }
    }
    panic!("expected Command::Fork");
}

fn found(root: &str, tip: &str) -> Value {
    json!({"scope":"stored","sessions":[{"id":root,"session_id":tip,"resolved_id":tip,"root_title":"Bot Chat","title":""}]})
}

fn snap(tip: &str, sub: &str) -> Value {
    json!({"session_id":tip,"stored_session_id":tip,"subscription_id":sub,"messages":[]})
}

fn toast_titles(ws: &WingsWorkspace) -> Vec<String> {
    ws.shell.toasts.iter().map(|t| t.title.clone()).collect()
}

fn setup_online(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18649".into(),
        token: "tok".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let (roster_id, _) = take_rpc(&mut rx, "profiles.list");
    client.event(Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "display_name": "Hermes", "is_default": true, "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "birch", "display_name": "Birch", "last_session": null, "canonical_session": null, "worker_session": null},
            ]
        })),
    });
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.sync_from_client(w, cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn deliver(c: &mut Client, slot: Option<u64>, ev: Event) {
    if let Some(s) = slot {
        c.event(Event::Agent {
            slot: s,
            event: Box::new(ev),
        });
    } else {
        c.event(ev);
    }
}

fn connect_slot(c: &mut Client, slot: u64) {
    deliver(c, Some(slot), Event::Connecting(String::new()));
    deliver(c, Some(slot), Event::Connected);
}

fn complete_bot_open(
    cx: &mut TestAppContext,
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    rx: &mut UnboundedReceiver<Command>,
    slot: Option<u64>,
    (root, tip, sub): (&str, &str, &str),
) {
    let (list_id, params) = take_rpc(rx, "session.list");
    assert_eq!(params["title"], "Bot Chat");
    assert_eq!(params["include_hidden"], true);
    assert_eq!(params["limit"], 200);
    cx.update(|cx| {
        deliver(
            &mut cx.global_mut::<Pcg>().0,
            slot,
            Event::Result {
                id: list_id,
                result: Ok(found(root, tip)),
            },
        );
    });
    win.update(vcx, |ws, w, cx| {
        let _ = ws.poll_live_housekeeping(w, cx);
    })
    .unwrap();
    let (res_id, _) = take_rpc(rx, "session.resume");
    cx.update(|cx| {
        deliver(
            &mut cx.global_mut::<Pcg>().0,
            slot,
            Event::Result {
                id: res_id,
                result: Ok(snap(tip, sub)),
            },
        );
    });
    win.update(vcx, |ws, w, cx| {
        assert!(ws.poll_pending_bot_open(w, cx));
    })
    .unwrap();
}

#[gpui::test]
fn clicking_agent_card_opens_canonical_bot_chat_instead_of_empty_tab(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
        assert_eq!(
            ws.workspace.sidebar.opening_agent_chat.as_deref(),
            Some("default")
        );
    })
    .unwrap();

    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(
            c.tabs.len(),
            1,
            "card click must not create an empty draft tab"
        );
        assert_eq!(c.bot_pending(), Some("default"));
    });

    complete_bot_open(
        cx,
        win,
        &mut vcx,
        &mut rx,
        None,
        ("bot-r", "bot-t", "bot-s"),
    );

    win.update(&mut vcx, |ws, _, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 1, "idle chat replaced in place");
        assert_eq!(c.tabs[0].bot_root.as_deref(), Some("bot-r"));
        assert_eq!(c.tabs[0].chat.id, "bot-t");
        assert_eq!(ws.workspace.sidebar.opening_agent_chat, None);
        assert_eq!(
            ws.workspace.sidebar.bot_chat_focus,
            BotChatFocus::Live(Some("default".into()))
        );
    })
    .unwrap();
}

#[gpui::test]
fn clicking_agent_card_fronts_and_refreshes_already_open_bot_chat(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.id = "bot-t".into();
        c.tabs[0].chat.stored = "bot-t".into();
        c.tabs[0].bot_root = Some("bot-r".into());
        // Open a regular '+' side tab on the same agent; it must stay open and not match.
        assert!(c.new_agent_tab("default"));
        c.tabs[1].chat.id = "side-1".into();
        c.tabs[1].chat.stored = "side-1".into();
    });
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(
            ws.workspace.sidebar.bot_chat_focus,
            BotChatFocus::Live(None)
        );
    })
    .unwrap();
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();

    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "must not open a duplicate tab");
        assert_eq!(c.selected, 0, "existing Bot Chat fronted");
        assert_eq!(c.tabs[1].chat.id, "side-1", "side tab stays open");
    });
    let resumes = drain_rpcs(&mut rx, "session.resume");
    assert!(!resumes.is_empty(), "fronting must refresh the Bot Chat");
}

#[gpui::test]
fn cmd_click_and_menu_open_beside_current_tab(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgentInNewTab("default".into()), w, cx);
    })
    .unwrap();
    complete_bot_open(
        cx,
        win,
        &mut vcx,
        &mut rx,
        None,
        ("bot-r", "bot-t", "bot-s"),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "Cmd/Ctrl+click opens beside current chat");
        assert_eq!(c.tabs[0].chat.id, "sess-1");
        assert_eq!(c.tabs[1].bot_root.as_deref(), Some("bot-r"));
    });

    // 'Open in new tab' menu item on birch also opens beside current tabs.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(
            SidebarAction::ProfileMenu(ProfileMenuAction {
                connection_id: None,
                profile: Some("birch".into()),
                kind: ProfileMenuKind::OpenChatTab,
            }),
            w,
            cx,
        );
    })
    .unwrap();
    let (slot, mut brx) = take_fork(&mut rx);
    cx.update(|cx| connect_slot(&mut cx.global_mut::<Pcg>().0, slot));
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
    })
    .unwrap();
    complete_bot_open(
        cx,
        win,
        &mut vcx,
        &mut brx,
        Some(slot),
        ("b-r", "b-t", "b-s"),
    );
    cx.update(|cx| {
        assert_eq!(cx.global::<Pcg>().0.tabs.len(), 3);
    });
}

#[gpui::test]
fn missing_bot_chat_creates_once_and_double_click_coalesces(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    let lists = drain_rpcs(&mut rx, "session.list");
    assert_eq!(lists.len(), 1, "double click sends only one lookup");

    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: lists[0].0,
            result: Ok(json!({"scope": "stored", "sessions": []})),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
        // Third click while create is in flight must not create a second chat.
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    let creates = drain_rpcs(&mut rx, "session.create");
    assert_eq!(creates.len(), 1, "only one session.create emitted");
    assert_eq!(creates[0].1["title"], "Bot Chat");
}

#[gpui::test]
fn failure_stays_on_current_chat_preserves_error_and_toasts_agent_name(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    let (list_id, _) = take_rpc(&mut rx, "session.list");
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: list_id,
            result: Err("boom".into()),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.poll_pending_bot_open(w, cx));
        assert_eq!(ws.workspace.sidebar.opening_agent_chat, None);
        assert_eq!(toast_titles(ws), ["Could not open Hermes’s chat"]);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 1);
        assert_eq!(c.tabs[0].chat.id, "sess-1");
        assert!(c.tabs[0].error.is_empty(), "old chat error not scarred");
    });

    // Offline home machine fails immediately with toast naming the agent.
    cx.update(|cx| cx.global_mut::<Pcg>().0.phase = Phase::Lost);
    win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.handle_sidebar_action(SidebarAction::SelectAgent("birch".into()), w, cx);
        assert_eq!(ws.workspace.sidebar.opening_agent_chat, None);
        assert_eq!(
            toast_titles(ws).last().map(String::as_str),
            Some("Could not open Birch’s chat")
        );
    })
    .unwrap();
}

#[gpui::test]
fn later_click_elsewhere_wins_and_group_chat_survives_failure(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    // Open a group chat room before clicking an agent.
    win.update(&mut vcx, |ws, w, cx| {
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: "room-1".into(),
            room_id: "room-1".into(),
            name: "Team".into(),
            ..GroupChatRow::default()
        });
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom("room-1".into()),
            w,
            cx,
        );
        assert!(ws.group_chats.active_room.is_some());
    })
    .unwrap();
    while rx.try_recv().is_ok() {}

    // Dispatch through group_chat_glue so premature room close would be caught.
    win.update(&mut vcx, |ws, w, cx| {
        crate::workspace_mutations::group_chat_glue::dispatch_sidebar_or_hover(
            ws,
            SidebarAction::SelectAgent("default".into()),
            w,
            cx,
        );
        assert!(
            ws.group_chats.active_room.is_some(),
            "group chat stays open while lookup runs"
        );
    })
    .unwrap();
    let (list_id, _) = take_rpc(&mut rx, "session.list");
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: list_id,
            result: Err("timeout".into()),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
        assert!(
            ws.group_chats.active_room.is_some(),
            "group chat survives failed lookup"
        );
    })
    .unwrap();

    // Clicking a session or navigating away cancels a slow earlier lookup.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
        assert_eq!(
            ws.workspace.sidebar.opening_agent_chat.as_deref(),
            Some("default")
        );
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert_eq!(ws.workspace.sidebar.opening_agent_chat, None);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.bot_pending(), None));

    // When a subsequent lookup succeeds from a group chat, the group chat closes on open.
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, w, cx| {
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom("room-1".into()),
            w,
            cx,
        );
        assert!(ws.group_chats.active_room.is_some());
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    complete_bot_open(
        cx,
        win,
        &mut vcx,
        &mut rx,
        None,
        ("bot-r", "bot-t", "bot-s"),
    );
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.group_chats.active_room.is_none());
        assert_eq!(ws.group_chats.sidebar.selected_key, None);
    })
    .unwrap();
}

#[gpui::test]
fn preserves_draft_and_bot_mode_off_falls_back_to_new_chat(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.id.clear();
        c.tabs[0].chat.stored.clear();
        c.tabs[0].draft = "unsent note".into();
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.text = "unsent note".into();
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    complete_bot_open(
        cx,
        win,
        &mut vcx,
        &mut rx,
        None,
        ("bot-r", "bot-t", "bot-s"),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "empty drafted tab is preserved");
        assert_eq!(c.tabs[0].draft, "unsent note");
        assert_eq!(c.tabs[1].bot_root.as_deref(), Some("bot-r"));
    });

    // With Bot Mode off, clicking an agent card opens a new chat via open_agent.
    let _off = force_bot_mode(false);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("birch".into()), w, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 3);
        assert_eq!(c.bot_pending(), None);
    });
}

#[gpui::test]
fn signed_out_remote_and_profile_switch_and_two_windows(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    // Signed-out remote machine in isolated mode stays on current chat and toasts agent name.
    let remote_key = encode_fleet_agent_target("jarvis-signed-out", "default");
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .sidebar
            .fleet
            .needs_sign_in
            .insert("jarvis-signed-out".into());
        ws.handle_sidebar_action(SidebarAction::SelectAgent(remote_key.clone()), w, cx);
        assert!(!toast_titles(ws).is_empty());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.tabs[0].chat.id, "sess-1"));

    // Registered remote route stays isolated (does not re-home).
    let ok_remote = encode_fleet_agent_target("jarvis-live-test", "default");
    remote_owner::register(
        &ok_remote,
        &Connection {
            profile: "default".into(),
            url: "http://127.0.0.1:18651".into(),
            oauth: false,
            token: "rtok".into(),
        },
    );
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent(ok_remote.clone()), w, cx);
        assert_eq!(
            ws.workspace.sidebar.opening_agent_chat.as_deref(),
            Some(ok_remote.as_str())
        );
    })
    .unwrap();
    // Cancel before two-window check.
    win.update(&mut vcx, |ws, _, cx| agent_open::cancel(ws, cx))
        .unwrap();

    // Two windows: when Window 2 views the same view_id as Window 1, clicking an agent opens a
    // new tab instead of overwriting Window 1's tab.
    let shared_view = cx.update(|cx| cx.global::<Pcg>().0.tabs[0].view_id);
    win.update(&mut vcx, |ws, _, _| {
        ws.live.multi_window_pinned = true;
        ws.live_draft = Some((ws.live.connection_generation, shared_view, String::new()));
    })
    .unwrap();
    let win2 = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.multi_window_pinned = true;
        ws.live_draft = Some((ws.live.connection_generation, shared_view, String::new()));
        ws
    });
    let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);
    while rx.try_recv().is_ok() {}

    // Window 1 starts a pending open on default; Window 2 supersedes it with birch (on shared tab).
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
        assert_eq!(
            ws.workspace.sidebar.opening_agent_chat.as_deref(),
            Some("default")
        );
    })
    .unwrap();
    win2.update(&mut vcx2, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("birch".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(
            ws.workspace.sidebar.opening_agent_chat, None,
            "superseded window spinner clears"
        );
    })
    .unwrap();
    let (slot, mut brx) = take_fork(&mut rx);
    cx.update(|cx| connect_slot(&mut cx.global_mut::<Pcg>().0, slot));
    win2.update(&mut vcx2, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
    })
    .unwrap();
    complete_bot_open(
        cx,
        win2,
        &mut vcx2,
        &mut brx,
        Some(slot),
        ("b-r", "b-t", "b-s"),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "shared source tab is not overwritten");
        assert_eq!(c.tabs[0].view_id, shared_view);
        assert_eq!(c.tabs[1].bot_root.as_deref(), Some("b-r"));
    });
}

#[gpui::test]
fn profile_shortcuts_and_first_start_and_default_agent_note_pick(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);

    // 1. profile.switch.1 opens birch via open_agent (profile switch), NOT Bot Chat lookup.
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "profile.switch.1", w, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.bot_pending(), None);
        assert_eq!(c.tabs.len(), 2);
        assert_eq!(c.tabs[c.selected].profile, "birch");
    });

    // 2. Once birch finishes connecting, profile.default switches back via open_agent.
    let (slot, mut brx) = take_fork(&mut rx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        connect_slot(c, slot);
        if let Some((pid, _)) = drain_rpcs(&mut brx, "profiles.list").into_iter().next() {
            deliver(
                c,
                Some(slot),
                Event::Result {
                    id: pid,
                    result: Ok(json!({
                        "profiles": [
                            {"name": "default", "display_name": "Hermes", "is_default": true},
                            {"name": "birch", "display_name": "Birch"},
                        ]
                    })),
                },
            );
        }
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        let clear = crate::keymap_run::chat_clear(ws);
        let active = ws.workspace.active_profile.clone();
        let names: Vec<String> = ws
            .workspace
            .sidebar
            .agents
            .iter()
            .map(|a| a.profile.clone())
            .collect();
        assert!(clear, "chat_clear=false active={active} agents={names:?}");
        crate::keymap_run::run_menu(ws, "profile.default", w, cx);
        let after = cx.global::<Pcg>().0.tabs[cx.global::<Pcg>().0.selected]
            .profile
            .clone();
        assert_eq!(
            after,
            "default",
            "active={active} agents={names:?} held={} avail={}",
            cx.global::<Pcg>().0.list_unconfirmed(),
            cx.global::<Pcg>().0.agent_available("default"),
        );
    })
    .unwrap();

    // 3. First-start untouched tab: clicking an agent sets bot_pending and blocks resume_last,
    //    and once opened replaces the empty first-start tab in place.
    let _ = win.update(&mut vcx, |_, w, cx| {
        crate::window_tabs::window_closing(w, cx);
        w.remove_window();
    });
    cx.run_until_parked();
    let (win_fresh, mut vcx_fresh, mut rx_fresh) = setup_online(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.id.clear();
        c.tabs[0].chat.stored.clear();
        c.list_settled = true;
        c.resume_last_session = Some(true);
    });
    while rx_fresh.try_recv().is_ok() {}
    win_fresh
        .update(&mut vcx_fresh, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
            assert_eq!(
                ws.workspace.sidebar.opening_agent_chat.as_deref(),
                Some("default")
            );
            // Trigger resume_last check while pending; must not emit a separate session.resume
            // before the Bot Chat lookup completes.
            crate::resume_last::on_sync(ws, w, cx);
        })
        .unwrap();
    complete_bot_open(
        cx,
        win_fresh,
        &mut vcx_fresh,
        &mut rx_fresh,
        None,
        ("fresh-r", "fresh-t", "fresh-s"),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 1);
        assert_eq!(c.tabs[0].bot_root.as_deref(), Some("fresh-r"));
    });
}

#[gpui::test]
fn clicking_agent_card_keeps_tab_held_inactive_in_other_window(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_online(cx);
    let (shared_v, other_v) = cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let s = c.tabs[0].view_id;
        c.new_tab();
        let o = c.tabs[1].view_id;
        c.select(0);
        (s, o)
    });
    let win2 = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.multi_window_pinned = true;
        ws.live_draft = Some((ws.live.connection_generation, other_v, String::new()));
        ws
    });
    cx.update(|cx| {
        use crate::window_tabs as wt;
        let (w1, w2) = (
            win.entity(cx).unwrap().entity_id(),
            win2.entity(cx).unwrap().entity_id(),
        );
        wt::set_pending_share(w1, Some(shared_v), true, cx);
        wt::insert_secondary_view(w2, shared_v, cx);
        wt::insert_secondary_view(w2, other_v, cx);
        assert!(wt::view_held(w1, shared_v, true, cx));
    });
    win.update(&mut vcx, |ws, _, _| {
        ws.live.multi_window_pinned = true;
        ws.live_draft = Some((ws.live.connection_generation, shared_v, String::new()));
    })
    .unwrap();
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    let bot = ("def-r", "def-t", "def-s");
    complete_bot_open(cx, win, &mut vcx, &mut rx, None, bot);
    cx.update(|cx| {
        let tabs = &cx.global::<Pcg>().0.tabs;
        assert!(tabs.iter().any(|t| t.view_id == shared_v));
        assert!(tabs.iter().any(|t| t.bot_root.as_deref() == Some("def-r")));
    });
}
#[path = "agent_card_pointer_tests.rs"]
mod agent_card_pointer_tests;
