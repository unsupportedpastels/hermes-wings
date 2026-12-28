//! Deterministic GPUI and protocol-client tests for `group_chat_glue`.

use gpui::{
    BorrowAppContext, Focusable, KeyDownEvent, Keystroke, Modifiers, PlatformInput, TestAppContext,
    VisualTestContext, WindowHandle,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_i18n::generated::strings;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::groups::{
    GroupCreateRequest, GroupMemberCandidate as Gmc, METHOD_GROUPS_CAPABILITIES,
    METHOD_GROUPS_CREATE, METHOD_GROUPS_DISBAND, METHOD_GROUPS_LIST_ALL,
};
use wings_sidebar::group_chat_section::GroupChatAction;
use wings_sidebar::model::{AgentCardModel, SidebarAction};

use super::{
    close_create_dialog, close_disband_dialog, dismiss_or_transient, dispatch_sidebar_or_hover,
    fence_for, finish_create, finish_list_page, handle_group_action, handle_key_down,
    maybe_auto_refresh_rooms, open_create_dialog, open_disband_dialog, refresh_rooms,
    refresh_rooms_unguarded, request_capabilities, request_capabilities_unguarded, sidebar_epoch,
    submit_create, submit_create_unguarded, submit_disband, submit_disband_unguarded,
    sync_for_render,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_dialog::{
    CreateIntent, GroupCapabilityStatus, format_created_toast, format_disbanded_toast,
    format_name_taken, intent_key,
};
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);
type Rx = UnboundedReceiver<Command>;

fn online_client(profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "gc"].join("-"),
        oauth: false,
        profile: profile.into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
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

fn key_ev(key: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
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
    base.sidebar.agents = vec![
        AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            selected: true,
            ..AgentCardModel::default()
        },
        AgentCardModel {
            profile: "alpha".into(),
            display_name: "Alpha".into(),
            ..AgentCardModel::default()
        },
        AgentCardModel {
            profile: "beta".into(),
            display_name: "Beta".into(),
            ..AgentCardModel::default()
        },
    ];
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn set_online(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, on: bool) {
    let mode = if on {
        ConnectionMode::Connected
    } else {
        ConnectionMode::Disconnected
    };
    win.update(vcx, |ws, _, _| {
        (ws.connection_mode, ws.workspace.is_online) = (mode, on)
    })
    .unwrap();
}
fn set_phase(vcx: &mut VisualTestContext, p: Phase) {
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = p));
}
fn upd<R>(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    f: impl FnOnce(&mut WingsWorkspace, &mut gpui::Window, &mut gpui::Context<WingsWorkspace>) -> R,
) -> R {
    win.update(vcx, f).unwrap()
}
fn rd<R>(
    win: WindowHandle<WingsWorkspace>,
    vcx: &VisualTestContext,
    f: impl FnOnce(&WingsWorkspace, &gpui::App) -> R,
) -> R {
    win.read_with(vcx, f).unwrap()
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn offline_and_isolation_guards_send_zero_rpcs(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        assert!(ws.workspace.sidebar.show_new_group_chat);
        assert!(!request_capabilities(ws, cx));
        assert!(!refresh_rooms(ws, cx));
        prepare_create(ws, w, cx, "Ops");
        assert!(!submit_create(ws, cx));
        close_create_dialog(ws, Some(w), cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        open_disband_dialog(ws, "r1", Some(w), cx);
        assert!(!submit_disband(ws, cx));
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(drain_group_rpcs(&mut rx).is_empty());

    // Offline workspace cannot send even via unguarded helpers.
    win.update(&mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        assert!(!request_capabilities_unguarded(ws, cx));
        assert!(!refresh_rooms_unguarded(ws, cx));
        assert!(!submit_disband_unguarded(ws, cx));
    })
    .unwrap();
    assert!(drain_group_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn list_all_paginates_hides_chat_plus_and_ignores_stale_after_disconnect(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        assert!(ws.workspace.sidebar.show_new_group_chat && refresh_rooms_unguarded(ws, cx));
    });
    let rpcs = drain_group_rpcs(&mut rx);
    assert!(
        rpcs.len() == 1 && rpcs[0].1 == METHOD_GROUPS_LIST_ALL && rpcs[0].2["offset"] == json!(0)
    );
    let p1 = json!({"rooms": [{"room_id": "r1", "name": "Older", "members": [], "updated_at": 100.0}, {"room_id": "dead", "name": "Gone", "members": [], "disbanded_at": 50.0}], "next_offset": 1});
    reply_ok(&mut vcx, rpcs[0].0, p1);
    let rpcs2 = drain_group_rpcs(&mut rx);
    assert!(rpcs2.len() == 1 && rpcs2[0].2["offset"] == json!(1));
    reply_ok(
        &mut vcx,
        rpcs2[0].0,
        json!({"rooms": [room_json("r2", "Newer", 200.0)], "next_offset": null}),
    );
    rd(win, &vcx, |ws, _| {
        assert!(room_ids(ws) == ["r2", "r1"] && !ws.workspace.sidebar.show_new_group_chat)
    });
    let stale = start_list(win, &mut vcx, &mut rx);
    set_online(win, &mut vcx, false);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        // portal-sidebar.tsx:653,715 + contrib/plugins.ts:83: hermes-bots stays loaded offline.
        assert!(ws.group_chats.sidebar.rooms.is_empty() && ws.group_chats.sidebar.bot_mode_loaded);
    });
    reply_ok(
        &mut vcx,
        stale,
        json!({"rooms": [room_json("late", "Late", 1.0)]}),
    );
    rd(win, &vcx, |ws, _| {
        assert!(ws.group_chats.sidebar.rooms.is_empty())
    });
}

#[gpui::test]
fn create_single_flight_retries_same_room_id_on_drop_and_fences_close(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    upd(win, &mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        dispatch_sidebar_or_hover(ws, SidebarAction::NewGroupChat, w, cx);
        assert!(ws.group_chats.create.is_some() && request_capabilities_unguarded(ws, cx));
    });
    let cap_rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(cap_rpcs[0].1, METHOD_GROUPS_CAPABILITIES);
    reply_ok(
        &mut vcx,
        cap_rpcs[0].0,
        json!({"driver": true, "seatable_profiles": ["default", "alpha", "beta"]}),
    );
    draw(&mut vcx);
    upd(win, &mut vcx, |ws, _, cx| {
        let st = ws.group_chats.create.as_mut().unwrap();
        (st.selected, st.name) = (vec!["alpha".into(), "beta".into()], "Research".into());
        assert!(submit_create_unguarded(ws, cx) && !submit_create_unguarded(ws, cx));
    });
    let c1 = drain_group_rpcs(&mut rx);
    assert!(c1.len() == 1 && c1[0].1 == METHOD_GROUPS_CREATE);
    let room_id_1 = c1[0].2["room_id"].as_str().unwrap().to_owned();
    reply(&mut vcx, c1[0].0, Err("already exists".into()));
    upd(win, &mut vcx, |ws, _, cx| {
        let st = ws.group_chats.create.as_ref().unwrap();
        assert!(
            !st.flight.is_in_flight()
                && st.error.as_deref() == Some(format_name_taken("Research").as_str())
        );
        assert!(submit_create_unguarded(ws, cx));
    });
    let c2 = drain_group_rpcs(&mut rx);
    assert_eq!(c2[0].2["room_id"].as_str().unwrap(), room_id_1);
    let mems = json!([{"member_id": "alpha", "profile": "alpha", "handle": "alpha"}, {"member_id": "beta", "profile": "beta", "handle": "beta"}]);
    reply_ok(
        &mut vcx,
        c2[0].0,
        json!({"room": {"room_id": room_id_1, "name": "Research", "members": mems, "updated_at": 300.0}}),
    );
    rd(win, &vcx, |ws, _| {
        assert!(ws.group_chats.create.is_none() && ws.group_chats.sidebar.rooms.len() == 1);
        assert!(!ws.workspace.sidebar.show_new_group_chat);
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some(format_created_toast("Research", 2).as_str())
        );
    });
    upd(win, &mut vcx, |ws, w, cx| {
        handle_group_action(ws, GroupChatAction::NewGroupChat, w, cx);
        let st = ws.group_chats.create.as_mut().unwrap();
        (st.selected, st.name) = (vec!["alpha".into(), "beta".into()], "Ops".into());
        assert!(submit_create_unguarded(ws, cx));
        handle_key_down(ws, &key_ev("escape"), w, cx);
        assert!(ws.group_chats.create.is_none());
    });
    let c3 = drain_group_rpcs(&mut rx);
    reply_ok(
        &mut vcx,
        c3[0].0,
        json!({"room": room_json("late-r", "Ops", 1.0)}),
    );
    rd(win, &vcx, |ws, _| {
        assert_eq!(ws.group_chats.sidebar.rooms.len(), 1)
    });
}

#[gpui::test]
fn disband_single_flight_and_profile_switch_reset(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    upd(win, &mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        let k = "canonical:local:default:r1";
        handle_group_action(ws, GroupChatAction::OpenRoom(k.into()), w, cx);
        assert_eq!(ws.group_chats.sidebar.selected_key.as_deref(), Some(k));
        handle_group_action(ws, GroupChatAction::DisbandRoom("r1".into()), w, cx);
        assert!(ws.group_chats.disband.is_some());
    });
    draw(&mut vcx);
    upd(win, &mut vcx, |ws, w, cx| {
        assert!(submit_disband_unguarded(ws, cx) && !submit_disband_unguarded(ws, cx));
        handle_key_down(ws, &key_ev("escape"), w, cx);
        assert!(ws.group_chats.disband.is_some());
    });
    let d1 = drain_group_rpcs(&mut rx);
    assert!(d1.len() == 1 && d1[0].1 == METHOD_GROUPS_DISBAND);
    reply_ok(&mut vcx, d1[0].0, json!({}));
    upd(win, &mut vcx, |ws, _, cx| {
        let st = ws.group_chats.disband.as_ref().unwrap();
        assert!(
            !st.flight.is_in_flight()
                && st.error.as_deref() == Some(strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED)
        );
        assert!(ws.group_chats.sidebar.rooms.len() == 1 && submit_disband_unguarded(ws, cx));
    });
    let d2 = drain_group_rpcs(&mut rx);
    reply_ok(
        &mut vcx,
        d2[0].0,
        json!({"tombstone": {"room_id": "r1", "disbanded_at": 500.0}}),
    );
    rd(win, &vcx, |ws, _| {
        assert!(ws.group_chats.disband.is_none() && ws.group_chats.sidebar.rooms.is_empty());
        assert!(
            ws.group_chats.sidebar.selected_key.is_none()
                && ws.workspace.sidebar.show_new_group_chat
        );
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some(format_disbanded_toast("Ops").as_str())
        );
    });
    upd(win, &mut vcx, |ws, w, cx| {
        open_create_dialog(ws, Some(w), cx);
        assert!(dismiss_or_transient(ws, cx) && ws.group_chats.create.is_none());
        open_create_dialog(ws, Some(w), cx);
        ws.workspace.active_profile = "alpha".into();
        sync_for_render(ws, cx);
        assert!(ws.group_chats.create.is_none());
        close_disband_dialog(ws, true, Some(w), cx);
    });
}

#[gpui::test]
fn uncertain_create_preserves_room_id_and_stale_disband_is_ignored(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    let mut first_room_id = String::new();
    win.update(&mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        // Searching hides ChatPlus stand-in even when bot_mode_loaded && rooms.is_empty().
        ws.workspace.sidebar.search_query = "alpha".into();
        sync_for_render(ws, cx);
        assert!(!ws.workspace.sidebar.show_new_group_chat);
        ws.workspace.sidebar.search_query.clear();
        sync_for_render(ws, cx);
        assert!(ws.workspace.sidebar.show_new_group_chat);

        prepare_create(ws, w, cx, "Uncertain");
        let st = ws.group_chats.create.as_mut().unwrap();
        let tok = st.flight.try_begin().unwrap();
        let cand = |p: &str| Gmc {
            connection_id: Some("local".into()),
            profile: p.into(),
            ..Default::default()
        };
        let req_mems = [Gmc::local("alpha"), Gmc::local("beta")];
        first_room_id = "00000000-0000-4000-8000-000000000001".into();
        let key = intent_key(
            Some("local"),
            "default",
            "Uncertain",
            &[cand("alpha"), cand("beta")],
        );
        let request =
            GroupCreateRequest::new(&first_room_id, Some("Uncertain"), &req_mems, Some("local"))
                .unwrap();
        st.intent = Some(CreateIntent {
            key,
            request,
            uncertain: false,
        });
        let fence = fence_for(ws, tok, cx);
        finish_create(ws, fence, "default", "Uncertain", None, cx);
        let st = ws.group_chats.create.as_ref().unwrap();
        assert!(!st.flight.is_in_flight());
        assert!(st.intent.as_ref().unwrap().uncertain);
        assert_eq!(
            st.notice.as_deref(),
            Some(strings::BOTS_CANONICAL_CREATE_UNCERTAIN)
        );
        assert!(submit_create_unguarded(ws, cx));
    })
    .unwrap();
    let rpcs = drain_group_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].2["room_id"].as_str().unwrap(), first_room_id);

    // Disband stale response after disconnect pushes zero toasts.
    win.update(&mut vcx, |ws, w, cx| {
        close_create_dialog(ws, Some(w), cx);
        ws.shell.toasts.clear();
        ws.group_chats.sidebar.rooms.push(sample_row("r9", "Stale"));
        open_disband_dialog(ws, "r9", Some(w), cx);
        assert!(submit_disband_unguarded(ws, cx));
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.workspace.is_online = false;
        sync_for_render(ws, cx);
        assert!(ws.group_chats.disband.is_none());
    })
    .unwrap();
    let dr = drain_group_rpcs(&mut rx);
    reply(
        &mut vcx,
        dr[0].0,
        Ok(json!({ "tombstone": { "room_id": "r9", "disbanded_at": 1.0 } })),
    );
    win.read_with(&vcx, |ws, _| assert!(ws.shell.toasts.is_empty()))
        .unwrap();
}

fn room_ids(ws: &WingsWorkspace) -> Vec<String> {
    ws.group_chats
        .sidebar
        .rooms
        .iter()
        .map(|r| r.room_id.clone())
        .collect()
}

fn sample_row(id: &str, name: &str) -> wings_sidebar::group_chat_section::GroupChatRow {
    wings_sidebar::group_chat_section::GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.into(),
        name: name.into(),
        member_count: 2,
        ..Default::default()
    }
}

fn room_json(id: &str, name: &str, ts: f64) -> Value {
    json!({ "room_id": id, "name": name, "members": [], "updated_at": ts })
}

fn send_keys(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, ks: &[&'static str]) {
    for spec in ks {
        vcx.dispatch_keystroke(win.into(), Keystroke::parse(spec).unwrap());
    }
    vcx.run_until_parked();
}

fn prepare_create(
    ws: &mut WingsWorkspace,
    w: &mut gpui::Window,
    cx: &mut gpui::Context<WingsWorkspace>,
    name: &str,
) {
    open_create_dialog(ws, Some(w), cx);
    let st = ws.group_chats.create.as_mut().unwrap();
    st.capability = GroupCapabilityStatus::Ready(wings_protocol::groups::GroupCapabilities {
        driver: true,
        ..Default::default()
    });
    st.selected = vec!["alpha".into(), "beta".into()];
    st.name = name.into();
}

fn start_list(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, rx: &mut Rx) -> u64 {
    win.update(vcx, |ws, _, cx| assert!(refresh_rooms_unguarded(ws, cx)))
        .unwrap();
    drain_group_rpcs(rx)[0].0
}

fn reply_ok(vcx: &mut VisualTestContext, id: u64, val: Value) {
    reply(vcx, id, Ok(val));
}

fn assert_keep_failed(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) {
    win.read_with(vcx, |ws, _| {
        let gc = &ws.group_chats;
        assert!(room_ids(ws) == ["keep"] && gc.list_failed && !gc.list_flight.is_in_flight());
    })
    .unwrap();
}

#[gpui::test]
fn create_dialog_typing_propagates_and_escape_dismisses(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open_ws(cx, ConnectionMode::Connected);
    let mut sidebar_before = true;
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        sidebar_before = ws.shell.sidebar_open;
        sync_for_render(ws, cx);
        open_create_dialog(ws, Some(w), cx);
    })
    .unwrap();
    draw(&mut vcx);
    let input = rd(win, &vcx, |w, _| w.group_chats.search_input.clone());
    let query = |v: &VisualTestContext| v.read(|cx| input.read(cx).text().to_owned());
    crate::chat_search::input::tests::search_chords(&mut vcx, query);
    send_keys(win, &mut vcx, &["a", "l", "p"]);
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.group_chats.create.as_ref().unwrap().search_query, "alp");
        w.focus(&ws.group_chats.name_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    draw(&mut vcx);
    send_keys(win, &mut vcx, &["shift-o", "p", "s", "space", "1"]);
    let spec = if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-b"
    };
    let mut chord = key_ev(spec);
    chord.keystroke = Keystroke::parse(spec).unwrap();
    let (prop_x, prop_chord) = vcx.update(|w, cx| {
        let a = w.dispatch_event(PlatformInput::KeyDown(key_ev("x")), cx);
        let b = w.dispatch_event(PlatformInput::KeyDown(chord), cx);
        (a.propagate, b.propagate)
    });
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.group_chats.create.as_ref().unwrap().name, "Ops 1");
        assert!(prop_x && !prop_chord && ws.shell.sidebar_open == sidebar_before);
    })
    .unwrap();
    send_keys(win, &mut vcx, &["escape"]);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.group_chats.create.is_none());
        open_create_dialog(ws, Some(w), cx);
        let card = ws.group_chats.focus_handle.clone();
        w.focus(&card, cx);
    })
    .unwrap();
    draw(&mut vcx);
    send_keys(win, &mut vcx, &["escape"]);
    assert!(
        win.read_with(&vcx, |ws, _| ws.group_chats.create.is_none())
            .unwrap()
    );
}

#[gpui::test]
fn collapsed_reconnect_rotates_sidebar_epoch_and_rejects_stale_flight(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    let (conn_gen, epoch1, list_fence, create_fence) = win
        .update(&mut vcx, |ws, w, cx| {
            sync_for_render(ws, cx);
            ws.group_chats.sidebar.rooms.push(sample_row("r1", "Keep"));
            ws.group_chats.list_loaded = true;
            prepare_create(ws, w, cx, "Pending");
            let lt = ws.group_chats.list_flight.try_begin().unwrap();
            let ct = ws
                .group_chats
                .create
                .as_mut()
                .unwrap()
                .flight
                .try_begin()
                .unwrap();
            let (lf, cf) = (fence_for(ws, lt, cx), fence_for(ws, ct, cx));
            ws.group_chats.list_failed = true;
            (ws.live.connection_generation, sidebar_epoch(cx), lf, cf)
        })
        .unwrap();
    // Collapsed Online -> Disconnected -> Connecting -> Connected with no intervening render.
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
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.live.connection_generation, conn_gen);
        assert_ne!(sidebar_epoch(cx), epoch1);
        let sl = Some(json!({ "rooms": [room_json("late", "Late", 1.0)] }));
        finish_list_page(ws, list_fence, 0, 0, Vec::new(), sl, cx);
        let sc = Some(Ok(json!({ "room": room_json("lc", "Pending", 1.0) })));
        finish_create(ws, create_fence, "default", "Pending", sc, cx);
        assert!(room_ids(ws) == ["r1"] && ws.group_chats.create.is_some());
        sync_for_render(ws, cx);
        let gc = &ws.group_chats;
        assert!(
            room_ids(ws) == ["r1"] && gc.create.is_none() && !gc.list_loaded && !gc.list_failed
        );
        assert!(maybe_auto_refresh_rooms(ws, cx));
    })
    .unwrap();
    let l_id = drain_group_rpcs(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        l_id,
        json!({ "rooms": [room_json("r2", "New", 2.0)] }),
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| room_ids(ws)).unwrap(),
        vec!["r2"]
    );
}

#[gpui::test]
fn stale_list_all_cannot_overwrite_created_or_resurrect_disbanded_room(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    upd(win, &mut vcx, |ws, _, cx| sync_for_render(ws, cx));
    let list1 = start_list(win, &mut vcx, &mut rx);
    upd(win, &mut vcx, |ws, w, cx| {
        prepare_create(ws, w, cx, "Fresh");
        assert!(submit_create_unguarded(ws, cx));
    });
    let c1 = drain_group_rpcs(&mut rx);
    let id = c1[0].2["room_id"].as_str().unwrap().to_owned();
    reply_ok(
        &mut vcx,
        c1[0].0,
        json!({"room": room_json(&id, "Fresh", 10.0)}),
    );
    reply_ok(&mut vcx, list1, json!({"rooms": []}));
    rd(win, &vcx, |ws, _| {
        assert_eq!(room_ids(ws), vec![id.clone()])
    });
    let list2 = start_list(win, &mut vcx, &mut rx);
    upd(win, &mut vcx, |ws, w, cx| {
        open_disband_dialog(ws, &id, Some(w), cx);
        assert!(submit_disband_unguarded(ws, cx));
    });
    let d1 = drain_group_rpcs(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        d1,
        json!({"tombstone": {"room_id": id, "disbanded_at": 20.0}}),
    );
    reply_ok(
        &mut vcx,
        list2,
        json!({"rooms": [room_json(&id, "Fresh", 10.0)]}),
    );
    rd(win, &vcx, |ws, _| assert!(room_ids(ws).is_empty()));
    let list3 = start_list(win, &mut vcx, &mut rx);
    upd(win, &mut vcx, |ws, w, cx| {
        prepare_create(ws, w, cx, "Second");
        assert!(submit_create_unguarded(ws, cx));
    });
    let _ = drain_group_rpcs(&mut rx);
    reply(&mut vcx, list3, Err("stale".into()));
    rd(win, &vcx, |ws, _| assert!(!ws.group_chats.list_failed));
}

#[gpui::test]
fn list_failure_stops_render_retry_and_preserves_prior_rooms_on_partial_page(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        assert!(maybe_auto_refresh_rooms(ws, cx));
    });
    let l1 = drain_group_rpcs(&mut rx)[0].0;
    reply(&mut vcx, l1, Err("unsupported".into()));
    upd(win, &mut vcx, |ws, _, cx| {
        assert!(ws.group_chats.list_failed && !ws.group_chats.list_loaded);
        sync_for_render(ws, cx);
        assert!(!maybe_auto_refresh_rooms(ws, cx));
    });
    assert!(drain_group_rpcs(&mut rx).is_empty());
    upd(win, &mut vcx, |ws, w, cx| {
        open_create_dialog(ws, Some(w), cx);
        assert!(!ws.group_chats.list_failed && maybe_auto_refresh_rooms(ws, cx));
    });
    let l2 = drain_group_rpcs(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        l2,
        json!({"rooms": [room_json("keep", "Keep", 5.0)]}),
    );
    rd(win, &vcx, |ws, _| assert_eq!(room_ids(ws), vec!["keep"]));
    let p1 = start_list(win, &mut vcx, &mut rx);
    reply_ok(
        &mut vcx,
        p1,
        json!({"rooms": [room_json("p", "P", 1.0)], "next_offset": 1}),
    );
    let p2 = drain_group_rpcs(&mut rx)[0].0;
    rd(win, &vcx, |ws, _| assert_eq!(room_ids(ws), vec!["keep"]));
    reply(&mut vcx, p2, Err("boom".into()));
    assert_keep_failed(win, &vcx);
    let p3 = start_list(win, &mut vcx, &mut rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Connecting;
            let page = json!({ "rooms": [room_json("p2", "P2", 1.0)], "next_offset": 1 });
            g.0.event(Event::Result {
                id: p3,
                result: Ok(page),
            });
        });
    });
    vcx.run_until_parked();
    assert!(drain_group_rpcs(&mut rx).is_empty());
    assert_keep_failed(win, &vcx);
}

#[gpui::test]
fn same_gateway_switches_keep_rooms_defer_clear_inputs_and_hard_clear_on_retarget_or_setup(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open_ws(cx, ConnectionMode::Connected);
    let txt = |w: &WingsWorkspace, cx: &gpui::App| {
        (
            w.group_chats.search_input.read(cx).text().to_owned(),
            w.group_chats.name_input.read(cx).text().to_owned(),
        )
    };
    upd(win, &mut vcx, |ws, w, cx| {
        sync_for_render(ws, cx);
        ws.group_chats.sidebar.rooms.push(sample_row("r1", "Ops"));
        ws.group_chats.list_loaded = true;
        open_create_dialog(ws, Some(w), cx);
        ws.group_chats
            .search_input
            .update(cx, |i, cx| i.set_text("alp", cx));
        ws.group_chats
            .name_input
            .update(cx, |i, cx| i.set_text("Draft", cx));
        ws.workspace.active_profile = "alpha".into();
        sync_for_render(ws, cx);
        assert!(
            room_ids(ws) == ["r1"]
                && !ws.group_chats.list_loaded
                && ws.group_chats.create.is_none()
        );
        assert_eq!(txt(ws, cx), ("alp".into(), "Draft".into()));
    });
    vcx.run_until_parked();
    rd(win, &vcx, |ws, cx| {
        assert_eq!(txt(ws, cx), (String::new(), String::new()))
    });
    set_phase(&mut vcx, Phase::Lost);
    set_online(win, &mut vcx, false);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        assert!(room_ids(ws) == ["r1"] && !ws.group_chats.list_loaded);
    });
    set_phase(&mut vcx, Phase::Online);
    set_online(win, &mut vcx, true);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        assert!(
            room_ids(ws) == ["r1"]
                && !ws.group_chats.list_loaded
                && maybe_auto_refresh_rooms(ws, cx)
        );
    });
    let r_id = drain_group_rpcs(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        r_id,
        json!({"rooms": [room_json("r2", "Next", 9.0)]}),
    );
    rd(win, &vcx, |ws, _| assert_eq!(room_ids(ws), vec!["r2"]));
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.disconnect();
            g.0.connect(Connection {
                url: "https://other.example.invalid".into(),
                token: ["test", "tok", "gc2"].join("-"),
                oauth: false,
                profile: "default".into(),
            });
            g.0.event(Event::Connecting("dial".into()));
            g.0.event(Event::Connected);
        })
    });
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        assert!(ws.group_chats.sidebar.rooms.is_empty());
        ws.group_chats.sidebar.rooms.push(sample_row("r3", "Tmp"));
    });
    set_phase(&mut vcx, Phase::Setup);
    set_online(win, &mut vcx, false);
    upd(win, &mut vcx, |ws, _, cx| {
        sync_for_render(ws, cx);
        // portal-sidebar.tsx:653,715 + contrib/plugins.ts:83: hermes-bots stays loaded offline.
        assert!(ws.group_chats.sidebar.rooms.is_empty() && ws.group_chats.sidebar.bot_mode_loaded);
    });
}
