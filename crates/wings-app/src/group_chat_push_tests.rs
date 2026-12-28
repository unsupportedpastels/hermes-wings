//! Tests for group-change WS push draining, `groups.rename`, and `groups.context`.

use std::time::Instant;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::core::group_push::GroupChange;
use wings_protocol::groups::METHOD_GROUPS_LIST_ALL;
use wings_protocol::groups_room::{
    CanonicalRoomContext, METHOD_GROUPS_CONTEXT, METHOD_GROUPS_LOG, METHOD_GROUPS_RENAME,
    METHOD_GROUPS_STATE, build_room_rename_params,
};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::model::AgentCardModel;

use super::super::super::{handle_group_action, sync_for_render};
use super::super::{drain_group_changes_unguarded, poll_active_room_if_due};
use super::{
    GroupChangePlan, MAX_ROOM_CONTEXT_CHARS, MAX_ROOM_TITLE_CHARS, MAX_SEEN_BROADCASTS,
    build_context_room_params, build_rename_room_params, plan_group_change_refresh,
    rename_room_unguarded, update_room_context_unguarded,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);
type Rx = UnboundedReceiver<Command>;

fn open_ws(
    cx: &mut TestAppContext,
    mode: ConnectionMode,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, Rx) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "push"].join("-"),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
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

fn emit_group_event(vcx: &mut VisualTestContext, kind: &str, payload: Value) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({ "type": kind, "payload": payload }),
            });
        });
    });
}

fn reply(vcx: &mut VisualTestContext, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

fn reply_all_refresh(vcx: &mut VisualTestContext, rpcs: Vec<Rpc>) {
    for (id, method, params) in rpcs {
        let body = match method.as_str() {
            METHOD_GROUPS_STATE => json!({
                "room": { "room_id": params["room_id"], "name": "Ops", "members": [], "authority_epoch": 1, "latest_seq": 0 },
                "driver_status": { "running": true }
            }),
            METHOD_GROUPS_LOG => {
                json!({ "events": [], "cursor": 0, "latest_seq": 0, "has_more": false })
            }
            METHOD_GROUPS_LIST_ALL => json!({ "rooms": [] }),
            _ => json!({}),
        };
        reply(vcx, id, Ok(body));
    }
}

#[test]
fn rename_and_context_validation_and_wire_payloads() {
    for bad in ["", "   \t  ", "bad\nname", "bad\x00name"] {
        assert!(build_rename_room_params("default", "r1", "ev-1", bad).is_err());
    }
    let exact = "a".repeat(MAX_ROOM_TITLE_CHARS);
    let over = "a".repeat(MAX_ROOM_TITLE_CHARS + 1);
    let emoji_ok = "🚀".repeat(MAX_ROOM_TITLE_CHARS);
    let emoji_over = "🚀".repeat(MAX_ROOM_TITLE_CHARS + 1);
    assert!(build_rename_room_params("default", "r1", "ev-1", &exact).is_ok());
    assert!(build_rename_room_params("default", "r1", "ev-1", &format!("  {exact}  ")).is_ok());
    assert!(build_rename_room_params("default", "r1", "ev-1", &emoji_ok).is_ok());
    assert!(build_rename_room_params("default", "r1", "ev-1", &over).is_err());
    assert!(build_rename_room_params("default", "r1", "ev-1", &emoji_over).is_err());
    assert!(build_rename_room_params("default", "  ", "ev-1", "Ops").is_err());

    let built = build_rename_room_params("default", "r1", "ev-1", "  Platform Team  ").unwrap();
    let proto = build_room_rename_params("default", "r1", "ev-1", "Platform Team").unwrap();
    assert_eq!(built, proto);
    assert_eq!(
        built,
        json!({ "profile": "default", "room_id": "r1", "event_id": "ev-1", "name": "Platform Team" })
    );

    // Desktop omits `routing` and `lead_member_id` when `routing` is unset so prior routing sticks.
    let base_ctx = CanonicalRoomContext {
        purpose: "  Ship v1  ".into(),
        notes: "  Line 1\n\tLine 2  ".into(),
        routing: None,
        lead_member_id: Some("ignored-without-routing".into()),
    };
    let ctx_params = build_context_room_params("default", "r1", "ev-2", &base_ctx).unwrap();
    assert_eq!(
        ctx_params,
        json!({ "profile": "default", "room_id": "r1", "event_id": "ev-2", "purpose": "Ship v1", "notes": "Line 1\n\tLine 2" })
    );
    assert!(ctx_params.get("routing").is_none());
    assert!(ctx_params.get("lead_member_id").is_none());

    // Empty purpose and notes are allowed (clears context).
    assert!(
        build_context_room_params("default", "r1", "ev-3", &CanonicalRoomContext::default())
            .is_ok()
    );

    let lead_ctx = CanonicalRoomContext {
        purpose: "Triage".into(),
        notes: String::new(),
        routing: Some("lead".into()),
        lead_member_id: Some("  m1  ".into()),
    };
    assert_eq!(
        build_context_room_params("default", "r1", "ev-4", &lead_ctx).unwrap(),
        json!({ "profile": "default", "room_id": "r1", "event_id": "ev-4", "purpose": "Triage", "notes": "", "routing": "lead", "lead_member_id": "m1" })
    );
    let auto_ctx = CanonicalRoomContext {
        routing: Some("auto".into()),
        lead_member_id: Some("m1".into()),
        ..Default::default()
    };
    assert_eq!(
        build_context_room_params("default", "r1", "ev-5", &auto_ctx).unwrap()["lead_member_id"],
        json!("")
    );

    let missing_lead = CanonicalRoomContext {
        routing: Some("lead".into()),
        lead_member_id: Some("  ".into()),
        ..Default::default()
    };
    let bad_route = CanonicalRoomContext {
        routing: Some("bogus".into()),
        ..Default::default()
    };
    let bad_purpose = CanonicalRoomContext {
        purpose: "a\nb".into(),
        ..Default::default()
    };
    let bad_note = CanonicalRoomContext {
        notes: "a\x00b".into(),
        ..Default::default()
    };
    let exact_ctx = CanonicalRoomContext {
        purpose: "p".repeat(100),
        notes: "n".repeat(MAX_ROOM_CONTEXT_CHARS - 100),
        ..Default::default()
    };
    let over_ctx = CanonicalRoomContext {
        purpose: "p".repeat(100),
        notes: "n".repeat(MAX_ROOM_CONTEXT_CHARS - 99),
        ..Default::default()
    };
    for bad in [
        &missing_lead,
        &bad_route,
        &bad_purpose,
        &bad_note,
        &over_ctx,
    ] {
        assert!(build_context_room_params("default", "r1", "ev-6", bad).is_err());
    }
    assert!(build_context_room_params("default", "r1", "ev-7", &exact_ctx).is_ok());
}

#[test]
fn plan_group_change_refresh_caps_lru_seen_broadcasts() {
    let mut seen = Vec::new();
    let changes: Vec<GroupChange> = (0..MAX_SEEN_BROADCASTS + 5)
        .map(|i| GroupChange {
            rooms: Some(vec!["r1".into()]),
            broadcast: Some(format!("b:{i}")),
        })
        .collect();
    let plan = plan_group_change_refresh(&changes, Some("r1"), &mut seen);
    assert_eq!(
        plan,
        GroupChangePlan {
            refresh_active_room: true,
            refresh_room_list: false
        }
    );
    assert_eq!(seen.len(), MAX_SEEN_BROADCASTS);
    assert_eq!(seen[0], "b:5");
    let dup = vec![GroupChange {
        rooms: Some(vec!["r1".into()]),
        broadcast: Some("b:5".into()),
    }];
    assert_eq!(
        plan_group_change_refresh(&dup, Some("r1"), &mut seen),
        GroupChangePlan::default()
    );
    assert_eq!(seen.last().map(String::as_str), Some("b:5"));
}

#[gpui::test]
fn push_drain_matches_open_room_ignores_unrelated_and_refreshes_on_none(cx: &mut TestAppContext) {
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
        ws.group_chats.active_room.as_mut().unwrap().last_poll_at = Some(Instant::now());
    })
    .unwrap();

    // Unrelated room refreshes only the sidebar list, not the open room.
    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r2"], "broadcast_id": "u1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan {
                refresh_active_room: false,
                refresh_room_list: true
            }
        );
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(
        rpcs.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
        vec![METHOD_GROUPS_LIST_ALL]
    );
    reply_all_refresh(&mut vcx, rpcs);

    // The open room is read alone: its answer also brings its sidebar row up to date.
    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r1"], "broadcast_id": "m1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan {
                refresh_active_room: true,
                refresh_room_list: false
            }
        );
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(
        rpcs.iter().filter(|r| r.1 == METHOD_GROUPS_STATE).count(),
        1
    );
    assert_eq!(rpcs.len(), 1, "the log is read only when it grew");
    reply_all_refresh(&mut vcx, rpcs);

    // `rooms: None` (null room_ids) refreshes open room and list.
    emit_group_event(&mut vcx, "groups.changed", json!({ "room_ids": null }));
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan {
                refresh_active_room: true,
                refresh_room_list: true
            }
        );
    })
    .unwrap();
    reply_all_refresh(&mut vcx, drain_group_rpcs(&mut rx));

    // `room.members_changed` naming r1 refreshes open room and list; empty room_ids is a no-op.
    emit_group_event(
        &mut vcx,
        "room.members_changed",
        json!({ "room_id": "r1", "event_id": "rm1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert!(drain_group_changes_unguarded(ws, cx).refresh_active_room);
    })
    .unwrap();
    reply_all_refresh(&mut vcx, drain_group_rpcs(&mut rx));

    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": [], "broadcast_id": "e1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan::default()
        );
    })
    .unwrap();
    assert!(drain_group_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn push_drain_dedupes_broadcast_and_bounds_burst_of_20(cx: &mut TestAppContext) {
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
    })
    .unwrap();

    for i in 0..20 {
        emit_group_event(
            &mut vcx,
            "groups.changed",
            json!({ "room_ids": ["r1"], "broadcast_id": format!("ep:{i}") }),
        );
    }
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan {
                refresh_active_room: true,
                refresh_room_list: false
            }
        );
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(
        rpcs.iter().filter(|r| r.1 == METHOD_GROUPS_STATE).count(),
        1
    );
    assert_eq!(rpcs.len(), 1);
    reply_all_refresh(&mut vcx, rpcs);

    // Duplicate broadcast landing on a later tick is ignored.
    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r1"], "broadcast_id": "ep:0" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan::default()
        );
    })
    .unwrap();
    assert!(drain_group_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn guards_block_isolated_preset_fixture_and_offline_paths(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r1"], "broadcast_id": "g1" }),
    );
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        poll_active_room_if_due(ws, cx);
        assert!(!ws.drain_group_changes(true, cx));
        assert!(!ws.rename_room("r1", "New", cx));
        assert!(!ws.update_room_context("r1", CanonicalRoomContext::default(), cx));

        ws.options.state_preset = Some("idle".into());
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan::default()
        );
        assert!(!rename_room_unguarded(ws, "r1", "New", cx));
        assert!(!update_room_context_unguarded(
            ws,
            "r1",
            &CanonicalRoomContext::default(),
            cx
        ));
        ws.options.state_preset = None;

        ws.connection_mode = ConnectionMode::Disconnected;
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan::default()
        );
        assert!(!rename_room_unguarded(ws, "r1", "New", cx));
        ws.connection_mode = ConnectionMode::Connected;

        // Queue remained intact while gated; now drains cleanly.
        assert!(drain_group_changes_unguarded(ws, cx).refresh_active_room);
    })
    .unwrap();
    assert_eq!(
        drain_group_rpcs(&mut rx)
            .iter()
            .filter(|r| r.1 == METHOD_GROUPS_STATE)
            .count(),
        1
    );
}

#[gpui::test]
fn rename_and_context_round_trip_single_flight_and_fence(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        ws.group_chats.sidebar.rooms.push(sample_row("r2", "Beta"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(!rename_room_unguarded(ws, "r1", "   ", cx));
        assert!(!rename_room_unguarded(
            ws,
            "r1",
            &"x".repeat(MAX_ROOM_TITLE_CHARS + 1),
            cx
        ));
        let over = CanonicalRoomContext {
            notes: "n".repeat(MAX_ROOM_CONTEXT_CHARS + 1),
            ..Default::default()
        };
        assert!(!update_room_context_unguarded(ws, "r1", &over, cx));
        assert!(!ws.group_chats.active_room.as_ref().unwrap().action_busy);
        assert!(!rename_room_unguarded(ws, "unknown", "Nope", cx));
        assert!(rename_room_unguarded(ws, "r1", "  Platform Team  ", cx));
        assert!(!rename_room_unguarded(ws, "r1", "Second", cx));
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, METHOD_GROUPS_RENAME);
    assert_eq!(rpcs[0].2["name"], json!("Platform Team"));
    assert_eq!(rpcs[0].2["room_id"], json!("r1"));
    assert_eq!(rpcs[0].2["profile"], json!("default"));
    reply(
        &mut vcx,
        rpcs[0].0,
        Ok(json!({ "room": { "room_id": "r1", "name": "Platform Team", "members": [] } })),
    );
    win.read_with(&vcx, |ws, _| {
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().title(),
            "Platform Team"
        );
        assert_eq!(
            ws.group_chats
                .sidebar
                .rooms
                .iter()
                .find(|r| r.room_id == "r1")
                .unwrap()
                .name,
            "Platform Team"
        );
        assert!(!ws.group_chats.active_room.as_ref().unwrap().action_busy);
    })
    .unwrap();
    let follow = drain_group_rpcs(&mut rx);
    assert!(follow.iter().any(|r| r.1 == METHOD_GROUPS_STATE));
    reply_all_refresh(&mut vcx, follow);

    // Mismatched room_id in rename reply is rejected without overwriting state.
    win.update(&mut vcx, |ws, _, cx| {
        assert!(rename_room_unguarded(ws, "r1", "Ignore Wrong", cx));
    })
    .unwrap();
    let bad_rpc = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        bad_rpc[0].0,
        Ok(json!({ "room": { "room_id": "r-wrong", "name": "Ignore Wrong", "members": [] } })),
    );
    assert!(drain_group_rpcs(&mut rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        assert_ne!(a.title(), "Ignore Wrong");
        assert!(a.error.is_some() && !a.action_busy);
    })
    .unwrap();

    // Update context round-trip + refresh.
    let ctx = CanonicalRoomContext {
        purpose: "Build".into(),
        notes: "Keep green".into(),
        ..Default::default()
    };
    win.update(&mut vcx, |ws, _, cx| {
        assert!(update_room_context_unguarded(ws, "r1", &ctx, cx));
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, METHOD_GROUPS_CONTEXT);
    assert_eq!(rpcs[0].2["purpose"], json!("Build"));
    assert_eq!(rpcs[0].2["notes"], json!("Keep green"));
    assert!(rpcs[0].2.get("routing").is_none());
    reply(
        &mut vcx,
        rpcs[0].0,
        Ok(json!({ "seq": 1, "kind": "room.context_set" })),
    );
    let follow = drain_group_rpcs(&mut rx);
    assert!(follow.iter().any(|r| r.1 == METHOD_GROUPS_STATE));
    reply_all_refresh(&mut vcx, follow);

    // Switching active room while rename is in flight leaves the new room untouched.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(rename_room_unguarded(ws, "r1", "Renamed Away", cx));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r2".into()),
            w,
            cx,
        );
    })
    .unwrap();
    let away = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        away[0].0,
        Ok(json!({ "room": { "room_id": "r1", "name": "Renamed Away", "members": [] } })),
    );
    assert!(drain_group_rpcs(&mut rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.group_chats.active_room.as_ref().unwrap().room_id, "r2");
        assert_eq!(ws.group_chats.active_room.as_ref().unwrap().title(), "Beta");
        assert_eq!(
            ws.group_chats
                .sidebar
                .rooms
                .iter()
                .find(|r| r.room_id == "r1")
                .unwrap()
                .name,
            "Renamed Away"
        );
    })
    .unwrap();

    // Legacy non-canonical room and stale `connection_generation` fence are rejected/dropped.
    win.update(&mut vcx, |ws, w, cx| {
        handle_group_action(ws, GroupChatAction::OpenRoom("legacy-id".into()), w, cx);
        assert!(!rename_room_unguarded(ws, "legacy-id", "Nope", cx));
        assert!(!update_room_context_unguarded(ws, "legacy-id", &ctx, cx));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
        assert!(rename_room_unguarded(ws, "r1", "Stale Name", cx));
        ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Fresh"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        rpcs[0].0,
        Ok(json!({ "room": { "room_id": "r1", "name": "Stale Name", "members": [] } })),
    );
    assert!(drain_group_rpcs(&mut rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().title(),
            "Fresh"
        );
        assert_eq!(
            ws.group_chats
                .sidebar
                .rooms
                .iter()
                .find(|r| r.room_id == "r1")
                .unwrap()
                .name,
            "Fresh"
        );
        assert!(!ws.group_chats.cached_rooms.contains_key("r1"));
    })
    .unwrap();
}

#[gpui::test]
fn closed_room_push_dedupes_and_header_inline_rename_toggles(cx: &mut TestAppContext) {
    use gpui::{Focusable, Modifiers};
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        assert!(ws.group_chats.active_room.is_none());
    })
    .unwrap();

    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r2"], "broadcast_id": "closed-1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan {
                refresh_active_room: false,
                refresh_room_list: true
            }
        );
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(
        rpcs.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
        vec![METHOD_GROUPS_LIST_ALL]
    );
    reply_all_refresh(&mut vcx, rpcs);

    emit_group_event(
        &mut vcx,
        "groups.changed",
        json!({ "room_ids": ["r2"], "broadcast_id": "closed-1" }),
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            drain_group_changes_unguarded(ws, cx),
            GroupChangePlan::default()
        );
    })
    .unwrap();
    assert!(drain_group_rpcs(&mut rx).is_empty());

    // Open canonical room, click compact header rename pencil, verify inline input + Esc cancel.
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        handle_group_action(
            ws,
            GroupChatAction::OpenRoom("canonical:local:default:r1".into()),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    let more = vcx.debug_bounds("group-room-more").expect("more actions");
    vcx.simulate_click(more.center(), Modifiers::none());
    vcx.run_until_parked();
    let btn = vcx
        .debug_bounds("group-room-rename")
        .expect("header rename button");
    vcx.simulate_click(btn.center(), Modifiers::none());
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        let ren = ws.group_chats.room_rename.as_ref().expect("inline rename");
        assert_eq!(ren.input.read(cx).text(), "Ops");
        assert!(ren.input.read(cx).focus_handle(cx).is_focused(w));
        super::super::super::room_view::submit_room_rename(ws, None, Some(w), cx);
        assert!(ws.group_chats.room_rename.is_none());
        super::super::super::room_view::begin_room_rename(ws, Some(w), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("group-room-rename-field").is_some());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, _| {
        assert!(ws.group_chats.room_rename.is_none());
        assert!(ws.focus.is_focused(w));
    })
    .unwrap();
}

#[gpui::test]
fn room_open_reads_methods_before_offering_file_and_member_controls(cx: &mut TestAppContext) {
    use super::super::super::room_view as view;
    let _live = view::parity_tests::Live::on();
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        let row = sample_row("r1", "Ops");
        let open = GroupChatAction::OpenRoom(row.key.clone());
        ws.group_chats.sidebar.rooms.push(row);
        handle_group_action(ws, open, w, cx);
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.room.as_mut().unwrap().revision = Some(1);
        let vc = view::view_ctx(ws, &ws.theme, cx).unwrap();
        assert!(!vc.can_manage_members);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("group-room-attach").is_none());
    let calls = drain_group_rpcs(&mut rx);
    let methods: Vec<_> = calls.iter().map(|r| r.1.as_str()).collect();
    let expected = [
        METHOD_GROUPS_STATE,
        METHOD_GROUPS_LOG,
        "groups.capabilities",
    ];
    assert_eq!(methods, expected);
    assert_eq!(calls[2].2, json!({"profile":"default"}));
    reply(
        &mut vcx,
        calls[2].0,
        Ok(json!({"driver":true,"methods":["groups.send"]})),
    );
    win.read_with(&vcx, |ws, cx| {
        let vc = view::view_ctx(ws, &ws.theme, cx).unwrap();
        assert!(!vc.can_manage_members);
    })
    .unwrap();
    assert!(vcx.debug_bounds("group-room-send").is_some());
    assert!(vcx.debug_bounds("group-room-attach").is_none());
}
