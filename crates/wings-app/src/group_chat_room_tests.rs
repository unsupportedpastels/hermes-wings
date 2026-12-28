//! Deterministic GPUI and protocol-client tests for canonical group chat rooms (`QA-8` Part 3).

use gpui::{BorrowAppContext, Context, TestAppContext, VisualTestContext, Window, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::groups::METHOD_GROUPS_DISBAND;
use wings_protocol::groups_room::{
    ApprovalChoice, CanonicalApprovalDetail, CanonicalPendingAction, METHOD_GROUPS_APPROVE,
    METHOD_GROUPS_CONTINUE, METHOD_GROUPS_DISCARD, METHOD_GROUPS_LOG, METHOD_GROUPS_RETRY,
    METHOD_GROUPS_SEND, METHOD_GROUPS_STATE, METHOD_GROUPS_STOP,
};
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::model::{AgentCardModel, SidebarAction};

use super::room::{
    act_room_approval_unguarded, continue_room, continue_room_unguarded, fetch_room_log,
    fetch_room_log_unguarded, fetch_room_state, fetch_room_state_unguarded, send_room_message,
    send_room_message_unguarded, stop_room, stop_room_unguarded,
};
use super::{
    close_active_room, dispatch_sidebar_or_hover, fence_for, finish_create, handle_group_action,
    has_active_room, open_create_dialog, open_disband_dialog, poll_active_room_if_due,
    render_active_room, submit_disband_unguarded, sync_for_render,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);
type Ws = WingsWorkspace;
type Rx = UnboundedReceiver<Command>;

fn online_client(profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "room"].join("-"),
        oauth: false,
        profile: profile.into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn open_ws(
    cx: &mut TestAppContext,
    mode: ConnectionMode,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, Rx) {
    install_test_guards();
    let (client, rx) = online_client("default");
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let mut base = LoadedWorkspace::empty(Some("local".into()));
    base.connection_id = "local".into();
    base.active_profile = "default".into();
    base.is_online = mode == ConnectionMode::Connected;
    base.sidebar.agents = vec![AgentCardModel {
        profile: "default".into(),
        display_name: "Hermes".into(),
        selected: true,
        ..AgentCardModel::default()
    }];
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn drain_group_rpcs(rx: &mut Rx) -> Vec<Rpc> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method.starts_with("groups.")
        {
            out.push((id, method, params));
        }
    }
    out
}

fn reply(vcx: &mut VisualTestContext, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

fn sample_row(id: &str, name: &str) -> GroupChatRow {
    GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.into(),
        name: name.into(),
        member_count: 2,
        is_canonical: true,
        ..Default::default()
    }
}

#[gpui::test]
fn open_room_navigates_to_chats_clears_sidebar_and_closes(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        let theme = ws.theme;
        assert!(!has_active_room(ws));
        assert!(render_active_room(ws, &theme, w, cx).is_none());

        ws.shell.select_nav(NavDestination::Settings);
        ws.shell.show_tab_bar = false;
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        ws.workspace
            .sidebar
            .visit_all_rows_mut(|r| r.selected = true);

        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(has_active_room(ws));
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert_eq!(
            ws.group_chats.sidebar.selected_key.as_deref(),
            Some("canonical:local:default:r1")
        );
        let mut any_selected = false;
        ws.workspace.sidebar.visit_all_rows_mut(|r| {
            any_selected |= r.selected;
        });
        assert!(!any_selected);
        assert!(render_active_room(ws, &theme, w, cx).is_some());

        close_active_room(ws, cx);
        assert!(!has_active_room(ws));
        assert!(ws.group_chats.sidebar.selected_key.is_none());
        assert!(render_active_room(ws, &theme, w, cx).is_none());

        // Re-open, then verify NewChat sidebar action closes the room.
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(has_active_room(ws));
        dispatch_sidebar_or_hover(ws, SidebarAction::NewChat, w, cx);
        assert!(!has_active_room(ws));
    })
    .unwrap();
}

#[gpui::test]
fn disband_active_room_closes_it_and_create_auto_opens(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        open_create_dialog(ws, Some(w), cx);
        let tok = ws
            .group_chats
            .create
            .as_mut()
            .unwrap()
            .flight
            .try_begin()
            .unwrap();
        let fence = fence_for(ws, tok, cx);
        finish_create(
            ws,
            fence,
            "default",
            "Research",
            Some(Ok(json!({
                "room": {
                    "room_id": "r-new",
                    "name": "Research",
                    "members": [
                        { "member_id": "a", "profile": "a", "handle": "a" },
                        { "member_id": "b", "profile": "b", "handle": "b" }
                    ],
                    "updated_at": 100.0
                }
            }))),
            cx,
        );
        assert!(has_active_room(ws));
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().room_id,
            "r-new"
        );

        ws.group_chats
            .sidebar
            .rooms
            .push(sample_row("r-other", "Other"));
        open_disband_dialog(ws, "r-other", Some(w), cx);
        assert!(submit_disband_unguarded(ws, cx));
    })
    .unwrap();
    let d_other = drain_group_rpcs(&mut rx);
    assert_eq!(d_other[0].1, METHOD_GROUPS_DISBAND);
    reply(
        &mut vcx,
        d_other[0].0,
        Ok(json!({ "tombstone": { "room_id": "r-other", "disbanded_at": 1.0 } })),
    );
    win.update(&mut vcx, |ws, w, cx| {
        assert!(has_active_room(ws));
        open_disband_dialog(ws, "r-new", Some(w), cx);
        assert!(submit_disband_unguarded(ws, cx));
    })
    .unwrap();
    let d_active = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        d_active[0].0,
        Ok(json!({ "tombstone": { "room_id": "r-new", "disbanded_at": 2.0 } })),
    );
    win.read_with(&vcx, |ws, _| assert!(!has_active_room(ws)))
        .unwrap();
}

#[gpui::test]
fn guarded_offline_and_legacy_room_send_zero_rpcs(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        ws.group_chats.active_room.as_mut().unwrap().draft = "hello".into();
        poll_active_room_if_due(ws, cx);
        assert!(!fetch_room_state(ws, cx));
        assert!(!fetch_room_log(ws, true, cx));
        assert!(!send_room_message(ws, cx));
        assert!(!stop_room(ws, cx));
        assert!(!continue_room(ws, "d1".into(), cx));

        // Disconnected blocks even unguarded helpers.
        ws.connection_mode = ConnectionMode::Disconnected;
        assert!(!fetch_room_state_unguarded(ws, cx));
        assert!(!fetch_room_log_unguarded(ws, true, cx));
        assert!(!send_room_message_unguarded(ws, cx));
        assert!(!stop_room_unguarded(ws, cx));
        assert!(!continue_room_unguarded(ws, "d1".into(), cx));

        // Legacy non-canonical key opens with honest notice and zero RPCs.
        ws.connection_mode = ConnectionMode::Connected;
        ws.workspace.is_online = true;
        handle_group_action(ws, GroupChatAction::OpenRoom("legacy-room".into()), w, cx);
        let active = ws.group_chats.active_room.as_ref().unwrap();
        assert!(!active.is_canonical && active.unsupported_notice.is_some());
        assert!(!fetch_room_state_unguarded(ws, cx));
        let theme = ws.theme;
        assert!(render_active_room(ws, &theme, w, cx).is_some());
    })
    .unwrap();
    assert!(drain_group_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn state_log_send_stop_continue_and_pending_actions_round_trip(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(fetch_room_state_unguarded(ws, cx));
        assert!(fetch_room_log_unguarded(ws, true, cx));
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 2);
    assert_eq!(rpcs[0].1, METHOD_GROUPS_STATE);
    assert_eq!(rpcs[1].1, METHOD_GROUPS_LOG);

    let approval = CanonicalPendingAction {
        kind: "approval".into(),
        member_id: "alpha".into(),
        task_id: "t1".into(),
        execution_generation: 1,
        request_id: Some("req-1".into()),
        approval: Some(CanonicalApprovalDetail {
            request_id: Some("req-1".into()),
            command: Some("echo hi".into()),
            description: Some("Say hi".into()),
            choices: vec!["once".into(), "deny".into()],
            ..Default::default()
        }),
    };
    reply(
        &mut vcx,
        rpcs[0].0,
        Ok(json!({
            "room": {
                "room_id": "r1",
                "name": "Ops",
                "members": [{ "member_id": "alpha", "profile": "alpha", "handle": "alpha", "display_name": "Alpha" }],
                "authority_epoch": 1,
                "latest_seq": 2
            },
            "driver_status": {
                "running": true,
                "working": false,
                "blocked": false,
                "max_continues": 2,
                "pending_actions": [approval]
            }
        })),
    );
    reply(
        &mut vcx,
        rpcs[1].0,
        Ok(json!({
            "events": [
                { "seq": 1, "event_id": "u1", "kind": "message.user", "actor": { "kind": "user", "id": "desktop" }, "payload": { "text": "go", "thread_id": "u1" }, "created_at": 10.0 }
            ],
            "cursor": 1, "latest_seq": 2, "has_more": true
        })),
    );
    let page2 = drain_group_rpcs(&mut rx);
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].2["since_seq"], json!(1));
    reply(
        &mut vcx,
        page2[0].0,
        Ok(json!({
            "events": [
                { "seq": 2, "event_id": "p1", "kind": "room.activity", "payload": { "status": "bounded", "discussion_event_id": "u1" }, "created_at": 20.0 }
            ],
            "cursor": 2, "latest_seq": 2, "has_more": false
        })),
    );

    win.update(&mut vcx, |ws, w, cx| {
        let theme = ws.theme;
        assert!(render_active_room(ws, &theme, w, cx).is_some());
        let active = ws.group_chats.active_room.as_mut().unwrap();
        assert_eq!(active.events.len(), 2);
        assert_eq!(active.last_seq, 2);
        active.draft = "  hello world  ".into();
        if let Some(c) = active.composer.clone() {
            c.update(cx, |i, cx| i.set_text("  hello world  ", cx));
        }
        assert!(send_room_message_unguarded(ws, cx));
    })
    .unwrap();
    let send_rpc = drain_group_rpcs(&mut rx);
    assert_eq!(send_rpc.len(), 1);
    assert_eq!(send_rpc[0].1, METHOD_GROUPS_SEND);
    let ev_id = send_rpc[0].2["event_id"].as_str().unwrap().to_owned();
    assert_eq!(
        send_rpc[0].2["payload"],
        json!({ "text": "hello world", "thread_id": ev_id })
    );
    reply(
        &mut vcx,
        send_rpc[0].0,
        Ok(json!({
            "accepted": true,
            "client_event_id": ev_id,
            "driver_started": true,
            "event": { "seq": 3, "event_id": "user:h", "kind": "message.user", "actor": { "kind": "user", "id": "desktop" }, "payload": { "text": "hello world" } }
        })),
    );
    let follow = drain_group_rpcs(&mut rx);
    assert_eq!(follow[0].1, METHOD_GROUPS_STATE);
    let grown = json!({ "room": { "room_id": "r1", "name": "Ops", "members": [], "authority_epoch": 1, "latest_seq": 3 }, "driver_status": { "running": true } });
    reply(&mut vcx, follow[0].0, Ok(grown));
    let log = drain_group_rpcs(&mut rx);
    let none = json!({ "events": [], "cursor": 3, "latest_seq": 3, "has_more": false });
    reply(&mut vcx, log[0].0, Ok(none));

    win.update(&mut vcx, |ws, _, cx| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        assert!(active.draft.is_empty() && !active.sending && active.last_seq == 3);
        assert!(stop_room_unguarded(ws, cx));
    })
    .unwrap();
    let stop_rpc = drain_group_rpcs(&mut rx);
    assert_eq!(stop_rpc[0].1, METHOD_GROUPS_STOP);
    assert!(!stop_rpc[0].2["cancel_id"].as_str().unwrap().is_empty());
    reply(&mut vcx, stop_rpc[0].0, Ok(json!({ "cancelled": 1 })));
    for (id, _, _) in drain_group_rpcs(&mut rx) {
        reply(
            &mut vcx,
            id,
            Ok(
                json!({ "events": [], "cursor": 3, "latest_seq": 3, "has_more": false, "room": { "room_id": "r1", "name": "Ops", "members": [], "authority_epoch": 1, "latest_seq": 3 }, "driver_status": { "running": true } }),
            ),
        );
    }

    win.update(&mut vcx, |ws, _, cx| {
        assert!(continue_room_unguarded(ws, "u1".into(), cx));
    })
    .unwrap();
    let cont_rpc = drain_group_rpcs(&mut rx);
    assert_eq!(cont_rpc[0].1, METHOD_GROUPS_CONTINUE);
    assert_eq!(cont_rpc[0].2["discussion_event_id"], json!("u1"));
    reply(&mut vcx, cont_rpc[0].0, Ok(json!({ "continued": true })));
    let _ = drain_group_rpcs(&mut rx);

    for (kind, choice, expected, flag) in [
        (
            "approval",
            Some(ApprovalChoice::Once),
            METHOD_GROUPS_APPROVE,
            "approved",
        ),
        ("retry", None, METHOD_GROUPS_RETRY, "retried"),
        ("discard", None, METHOD_GROUPS_DISCARD, "discarded"),
    ] {
        let act = CanonicalPendingAction {
            kind: kind.into(),
            member_id: "alpha".into(),
            task_id: "t1".into(),
            execution_generation: 1,
            request_id: (kind == "approval").then(|| "req-1".into()),
            approval: (kind == "approval").then(|| CanonicalApprovalDetail {
                command: Some("ls".into()),
                choices: vec!["once".into(), "deny".into()],
                ..Default::default()
            }),
        };
        win.update(&mut vcx, |ws, _, cx| {
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .state_flight
                .reset();
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .log_flight
                .reset();
            assert!(act_room_approval_unguarded(ws, act, choice, cx));
        })
        .unwrap();
        let rpc = drain_group_rpcs(&mut rx);
        assert_eq!(rpc[0].1, expected);
        reply(&mut vcx, rpc[0].0, Ok(json!({ flag: true })));
        let _ = drain_group_rpcs(&mut rx);
    }
}

#[gpui::test]
fn stale_room_gen_and_connection_gen_ignored_and_scope_resets_clear_room(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "One"));
        ws.group_chats.sidebar.rooms.push(sample_row("r2", "Two"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(fetch_room_log_unguarded(ws, true, cx));
        // Switch room before r1 log completes -> r1 reply must be ignored.
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r2".into()),
            w,
            cx,
        );
    })
    .unwrap();
    let stale_r1 = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        stale_r1[0].0,
        Ok(
            json!({ "events": [{ "seq": 9, "event_id": "x", "kind": "message.user", "payload": { "text": "stale" } }], "has_more": false }),
        ),
    );
    win.update(&mut vcx, |ws, _, cx| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(active.room_id, "r2");
        assert!(active.events.is_empty());

        // Start a state fetch on r2, then rotate sidebar_epoch via collapsed reconnect.
        assert!(fetch_room_state_unguarded(ws, cx));
    })
    .unwrap();
    let stale_conn = drain_group_rpcs(&mut rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let msg = "Gateway closed the connection (code 1012)";
            g.0.event(Event::Disconnected(msg.into()));
            g.0.reconnect();
            g.0.event(Event::Connecting("redial".into()));
            g.0.event(Event::Connected);
            assert_eq!(g.0.phase, Phase::Online);
        });
    });
    let _ = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        stale_conn[0].0,
        Ok(
            json!({ "room": { "room_id": "r2", "name": "Stale", "members": [] }, "driver_status": { "running": true } }),
        ),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert!(
            !ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .state_meta
                .loaded
        );
        sync_for_render(ws, cx);
        assert!(!has_active_room(ws));
    })
    .unwrap();
}

#[gpui::test]
fn send_preserves_contiguous_last_seq_and_log_cap_resumes_at_cursor(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(fetch_room_log_unguarded(ws, true, cx));
    })
    .unwrap();
    let init = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        init[0].0,
        Ok(json!({
            "events": [
                { "seq": 1, "event_id": "e1", "kind": "message.user", "payload": { "text": "one" } },
                { "seq": 2, "event_id": "e2", "kind": "message.user", "payload": { "text": "two" } }
            ],
            "cursor": 2, "latest_seq": 2, "has_more": false
        })),
    );
    win.update(&mut vcx, |ws, _, cx| {
        ws.group_chats.active_room.as_mut().unwrap().draft = "mine".into();
        assert!(send_room_message_unguarded(ws, cx));
    })
    .unwrap();
    let send_rpc = drain_group_rpcs(&mut rx);
    let ev_id = send_rpc[0].2["event_id"].as_str().unwrap().to_owned();
    assert_eq!(send_rpc[0].1, METHOD_GROUPS_SEND);
    reply(
        &mut vcx,
        send_rpc[0].0,
        Ok(json!({
            "accepted": true,
            "client_event_id": ev_id,
            "event": { "seq": 4, "event_id": "e4", "kind": "message.user", "payload": { "text": "mine" } }
        })),
    );
    win.read_with(&vcx, |ws, _| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        assert!(active.events.iter().any(|e| e.seq == 4));
        assert_eq!(active.last_seq, 2);
    })
    .unwrap();
    // The answer skipped entry 3: the state says the log is longer, so it is read.
    let follow = drain_group_rpcs(&mut rx);
    let longer = |to: u64| {
        Ok(
            json!({ "room": { "room_id": "r1", "name": "Ops", "members": [], "latest_seq": to }, "driver_status": { "running": true } }),
        )
    };
    reply(&mut vcx, follow[0].0, longer(4));
    let follow = drain_group_rpcs(&mut rx);
    let (log_id, _, log_params) = follow
        .iter()
        .find(|(_, m, _)| m == METHOD_GROUPS_LOG)
        .expect("follow-up log fetch");
    assert_eq!(log_params["since_seq"], json!(2));
    reply(
        &mut vcx,
        *log_id,
        Ok(json!({
            "events": [
                { "seq": 3, "event_id": "e3", "kind": "message.member", "payload": { "text": "concurrent" } },
                { "seq": 4, "event_id": "e4", "kind": "message.user", "payload": { "text": "mine" } }
            ],
            "cursor": 4, "latest_seq": 4, "has_more": false
        })),
    );
    win.update(&mut vcx, |ws, _, cx| {
        let active = ws.group_chats.active_room.as_mut().unwrap();
        let seqs: Vec<u64> = active.events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        assert_eq!(active.last_seq, 4);
        active.draft = "ahead".into();
        assert!(send_room_message_unguarded(ws, cx));
    })
    .unwrap();
    let send2 = drain_group_rpcs(&mut rx);
    let ev2 = send2[0].2["event_id"].as_str().unwrap().to_owned();
    reply(
        &mut vcx,
        send2[0].0,
        Ok(json!({
            "accepted": true,
            "client_event_id": ev2,
            "event": { "seq": 50, "event_id": "e50", "kind": "message.user", "payload": { "text": "ahead" } }
        })),
    );
    let read = drain_group_rpcs(&mut rx);
    reply(&mut vcx, read[0].0, longer(100));
    for i in 1..=20u64 {
        let rpcs = drain_group_rpcs(&mut rx);
        let (id, _, params) = rpcs
            .iter()
            .find(|(_, m, _)| m == METHOD_GROUPS_LOG)
            .expect("paginated log rpc");
        assert_eq!(params["since_seq"], json!(4 + i - 1));
        let seq = 4 + i;
        reply(
            &mut vcx,
            *id,
            Ok(json!({
                "events": [{ "seq": seq, "event_id": format!("e{seq}"), "kind": "message.user", "payload": { "text": "p" } }],
                "cursor": seq,
                "latest_seq": 100,
                "has_more": true
            })),
        );
    }
    assert!(drain_group_rpcs(&mut rx).is_empty());
    win.update(&mut vcx, |ws, _, cx| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(active.last_seq, 24);
        assert!(fetch_room_log_unguarded(ws, false, cx));
    })
    .unwrap();
    let next = drain_group_rpcs(&mut rx);
    assert_eq!(next[0].2["since_seq"], json!(24));
}

#[gpui::test]
fn opening_session_or_leaving_chats_closes_active_group_room(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open_ws(cx, ConnectionMode::Connected);
    let key = "canonical:local:default:r1";
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        let reopen = |ws: &mut WingsWorkspace, w: &mut gpui::Window, cx: &mut gpui::Context<_>| {
            handle_group_action(ws, GroupChatAction::OpenRoom(key.into()), w, cx);
            assert!(has_active_room(ws));
            assert_eq!(ws.group_chats.sidebar.selected_key.as_deref(), Some(key));
        };

        reopen(ws, w, cx);
        let theme = ws.theme;
        assert!(super::room_stage(ws, true, &theme, w, cx).is_some());
        assert!(super::room_stage(ws, false, &theme, w, cx).is_none());

        ws.navigate_to(NavDestination::Library, std::time::Instant::now(), w, cx);
        assert!(!has_active_room(ws));
        assert!(ws.group_chats.sidebar.selected_key.is_none());

        // Opening a room from Library navigates back to Chats without closing it.
        reopen(ws, w, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);

        ws.handle_sidebar_action(SidebarAction::SelectSession("s1".into()), w, cx);
        assert!(!has_active_room(ws) && ws.group_chats.sidebar.selected_key.is_none());

        reopen(ws, w, cx);
        ws.handle_transcript_action_in(
            wings_transcript::model::TranscriptAction::OpenSession("s2".into()),
            w,
            cx,
        );
        assert!(!has_active_room(ws) && ws.group_chats.sidebar.selected_key.is_none());

        reopen(ws, w, cx);
        ws.start_new_chat(w, cx);
        assert!(!has_active_room(ws) && ws.group_chats.sidebar.selected_key.is_none());

        reopen(ws, w, cx);
        ws.handle_shell_action(
            wings_shell::model::ShellAction::SelectTab("s1".into()),
            w,
            cx,
        );
        assert!(!has_active_room(ws) && ws.group_chats.sidebar.selected_key.is_none());
    })
    .unwrap();
}

#[test]
fn markdown_blocks_and_notice_classification_match_desktop() {
    use super::room_view::{initials_for, is_danger_notice, parse_message_blocks};
    use wings_protocol::groups_room as gr;
    use wings_transcript::markdown::{Block, Inline};

    let md = "| Name | Note |\n|---|---|\n| **Ada** | `ok` |\n\n**hi**";
    let blocks = parse_message_blocks(md);
    let has_bold = |xs: &[Inline]| xs.iter().any(|n| matches!(n, Inline::Bold(_)));
    let is_ok = |xs: &[Inline]| xs.iter().any(|n| matches!(n, Inline::Code(c) if c == "ok"));
    assert!(matches!(&blocks[0], Block::Table { headers, rows }
        if headers.len() == 2 && has_bold(&rows[0][0]) && is_ok(&rows[0][1])));
    assert!(matches!(blocks.get(1), Some(Block::Paragraph(xs)) if has_bold(xs)));
    assert!(parse_message_blocks("").is_empty());

    let neutral = [
        gr::EVENT_AUTHORITY_LOST,
        gr::EVENT_ROOM_ROUTED,
        gr::EVENT_ROOM_ASSIGNMENT,
        gr::EVENT_ROOM_CONTINUED,
        gr::EVENT_ROOM_STOP_REQUESTED,
        gr::EVENT_TURN_CANCELLED,
        gr::EVENT_TURN_DEFERRED,
        gr::EVENT_ROOM_DISBANDED,
    ];
    assert!(neutral.into_iter().all(|k| !is_danger_notice(k)));
    assert!(is_danger_notice(gr::EVENT_TURN_FAILED));
    assert!(is_danger_notice(gr::EVENT_MEMBER_UNAVAILABLE));
    for (src, want) in [
        ("Alpha", "A"),
        ("Code Review", "CR"),
        ("ops-bot", "OB"),
        (" ", "?"),
    ] {
        assert_eq!(initials_for(src), want);
    }
}

#[gpui::test]
fn messages_and_notices_render_unboxed_without_panic(cx: &mut TestAppContext) {
    use super::room_view::{render_event_for_test, seed_render_room_for_test};
    use gpui::{IntoElement, Styled};
    use wings_ui::Theme;

    let (win, mut vcx, _rx) = open_ws(cx, ConnectionMode::Connected);
    let key = "canonical:local:default:r1";
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(ws, GroupChatAction::OpenRoom(key.into()), w, cx);
        let events = seed_render_room_for_test(ws);
        for theme in [Theme::dark(), Theme::light()] {
            for idx in [0usize, 6, 9, 10, 11, 12, 13, 14, 15] {
                let mut el = render_event_for_test(ws, &events[idx], &theme, cx).unwrap();
                let st = el.style();
                assert!(st.background.is_none() && st.border_widths.top.is_none());
            }
            for ev in &events {
                let _ = render_event_for_test(ws, ev, &theme, cx)
                    .unwrap()
                    .into_any_element();
            }
            assert!(render_active_room(ws, &theme, w, cx).is_some());
        }
    })
    .unwrap();
}

/// Writes `text` in the room `r1` and sends it, for tests outside this module.
pub(crate) fn send_in_room(ws: &mut Ws, text: &str, w: &mut Window, cx: &mut Context<Ws>) -> bool {
    if !has_active_room(ws) {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        let room = GroupChatAction::OpenRoom("canonical:local:default:r1".into());
        handle_group_action(ws, room, w, cx);
    }
    let room = ws.group_chats.active_room.as_mut().unwrap();
    (room.sending, room.draft) = (false, text.to_owned());
    send_room_message_unguarded(ws, cx)
}
