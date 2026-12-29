//! Members of other computers: whom each request goes to, and what the user sees.

use std::sync::{Arc, Mutex};

use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};
use wings_protocol::fleet_roster::{RosterProfileInput, RosterSourceInput, build_fleet_roster};
use wings_protocol::groups as g;
use wings_protocol::groups_peers as gp;
use wings_protocol::groups_room as gr;

use super::super::peer_link::{PeerCall, PeerDoor};
use super::super::room_view::attachments::tests::{Env, caps, drain, reply, upd};
use super::super::room_view::parity_tests::{Live, click, draw, member, room};
use super::{JoinError, free_name};

type Seen = Arc<Mutex<Vec<PeerCall>>>;

const GRANT: &str = "grant-for-r1-ada";

fn catalog(profile: &str) -> Value {
    json!({ "protocol_versions": [2], "link_modes": ["direct"], "persistent_process": true,
        "text": true, "attachments": false, "installation_id": "gw-b", "catalog_digest": "d1",
        "execution_policy": { "target_profile": profile },
        "endpoint": { "available": true, "url": "https://b.example.test" } })
}

/// Computer `b` lends its agents; `c` is another computer with an agent of the same name.
fn answer((route, method, params): &PeerCall) -> Result<Value, String> {
    if route.connection_id != "b" {
        return Ok(json!({ "authority_gateway_id": "gw-c", "methods": [] }));
    }
    match *method {
        g::METHOD_GROUPS_CAPABILITIES => Ok(json!({ "authority_gateway_id": "gw-b",
            "methods": [gp::METHOD_PEER_INVITE], "features": ["peer_renewal_horizon"],
            "room_link": { "enabled": true, "catalog": catalog(&route.profile) } })),
        gp::METHOD_PEER_INVITE => Ok(json!({ "grant": GRANT, "target_profile": params["profile"],
            "endpoint": { "url": "https://b.example.test" }, "catalog": catalog(&route.profile) })),
        _ => Ok(json!({})),
    }
}

fn door(vcx: &mut VisualTestContext) -> Seen {
    let seen = Seen::default();
    let calls = Arc::clone(&seen);
    vcx.update(|_, cx| {
        cx.set_global(PeerDoor(Arc::new(move |_, asked| {
            let (tx, rx) = async_channel::unbounded();
            for (n, call) in asked.into_iter().enumerate() {
                tx.try_send((n, answer(&call))).unwrap();
                calls.lock().unwrap().push(call);
            }
            rx
        })));
    });
    seen
}

fn methods(seen: &Seen) -> Vec<(String, &'static str)> {
    let mut calls = seen.lock().unwrap();
    calls
        .drain(..)
        .map(|(r, m, _)| (r.connection_id, m))
        .collect()
}

fn there(id: &str, name: &str) -> Value {
    let mut m = member(id, name);
    m["target"] = json!({ "kind": "peer", "installation_id": "gw-b",
        "capability_digest": "d1", "profile": id });
    m
}

fn r1(ended: bool) -> Value {
    json!({ "room_id": "r1", "name": "Ops", "authority_gateway_id": "gw-a", "authority_epoch": 3,
        "disbanded_at": ended.then_some(5.0), "latest_seq": 0,
        "members": [there("ada", "Ada"), member("linus", "Linus"), member("grace", "Grace")] })
}

fn state(routes: Value, ended: bool) -> Value {
    json!({ "room": r1(ended), "change_events": true,
        "driver_status": { "running": true, "peer_routes": routes } })
}

/// The group on this computer with Ada from computer `b`, whose route is `routes`.
fn shared(cx: &mut TestAppContext, routes: Value) -> (Env, Seen) {
    let (win, mut vcx, mut rx) = room(
        cx,
        json!({ "running": true, "peer_routes": routes }),
        json!([]),
    );
    let seen = door(&mut vcx);
    upd(win, &mut vcx, |ws, _| {
        let all = [
            gp::METHOD_PEER_REGISTER,
            g::METHOD_GROUPS_CREATE,
            g::METHOD_GROUPS_DISBAND,
        ];
        ws.group_chats.last_capabilities = Some(caps(&all, None));
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.room = Some(serde_json::from_value(r1(false)).unwrap());
        let source = |id: &str, install: &str| RosterSourceInput {
            connection_id: id.into(),
            connection_label: id.to_uppercase(),
            install_id: Some(install.into()),
            reachable: true,
            profiles: vec![RosterProfileInput::from_profile("ada")],
            ..RosterSourceInput::default()
        };
        let all = [
            source("local", "gw-a"),
            source("b", "gw-b"),
            source("c", "gw-c"),
        ];
        ws.live.cached_fleet_roster = Some(build_fleet_roster(&all, "local"));
    });
    draw(win, &mut vcx);
    let _ = drain(&mut rx);
    ((win, vcx, rx), seen)
}

fn retry_until_register(
    vcx: &mut VisualTestContext,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) -> (u64, Value) {
    click(vcx, "group-peer-retry-0");
    let sent = drain(rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_STATE);
    reply(vcx, sent[0].0, Ok(state(json!([]), false)));
    let sent = drain(rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gp::METHOD_PEER_REGISTER);
    (sent[0].0, sent[0].2.clone())
}

#[gpui::test]
fn retry_invites_on_the_members_computer_and_registers_at_home(cx: &mut TestAppContext) {
    let _live = Live::on();
    let ((win, mut vcx, mut rx), seen) = shared(cx, json!([]));
    assert!(vcx.debug_bounds("group-peer-away-ada").is_some());
    assert!(vcx.debug_bounds("group-peer-away-linus").is_none());
    let (id, pass) = retry_until_register(&mut vcx, &mut rx);
    assert_eq!(
        (&pass["grant"], &pass["target_url"]),
        (&json!(GRANT), &json!("https://b.example.test"))
    );
    let asked = methods(&seen);
    let invites: Vec<_> = asked
        .iter()
        .filter(|(_, m)| *m == gp::METHOD_PEER_INVITE)
        .collect();
    assert_eq!(invites.len(), 1);
    assert_eq!(
        invites[0].0, "b",
        "only the pinned computer is asked for a grant"
    );
    assert_eq!(
        asked.len(),
        3,
        "each computer is asked once whether it is the one"
    );

    reply(
        &mut vcx,
        id,
        Ok(json!({ "registered": true, "target_install_id": "gw-b" })),
    );
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1, "one read of the group afterwards");
    let ready = json!([{ "member_id": "ada", "status": "ready" }]);
    reply(&mut vcx, sent[0].0, Ok(state(ready, false)));
    assert!(vcx.debug_bounds("group-peer-away-ada").is_none());
    draw(win, &mut vcx);
    assert!(
        methods(&seen).is_empty(),
        "a member just seated is not renewed"
    );
}

#[gpui::test]
fn a_grant_never_follows_the_user_to_another_gateway(cx: &mut TestAppContext) {
    let _live = Live::on();
    let ((win, mut vcx, mut rx), seen) = shared(cx, json!([]));
    click(&mut vcx, "group-peer-retry-0");
    let sent = drain(&mut rx);
    let _ = methods(&seen);
    upd(win, &mut vcx, |ws, _| ws.group_chats.bump_generations(true));
    reply(&mut vcx, sent[0].0, Ok(state(json!([]), false)));
    let after: Vec<_> = drain(&mut rx).into_iter().map(|s| s.1).collect();
    assert_eq!(after, [""; 0]);
    assert!(methods(&seen).is_empty(), "no grant is even asked for");
}

#[gpui::test]
fn a_grant_for_a_group_that_ended_is_taken_back(cx: &mut TestAppContext) {
    let _live = Live::on();
    let ((_win, mut vcx, mut rx), seen) = shared(cx, json!([]));
    let (id, _) = retry_until_register(&mut vcx, &mut rx);
    reply(&mut vcx, id, Err("room is gone".into()));
    let sent = drain(&mut rx);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_STATE);
    reply(&mut vcx, sent[0].0, Ok(state(json!([]), true)));
    let calls = seen.lock().unwrap();
    let (route, method, params) = calls.last().unwrap();
    assert_eq!(
        (route.connection_id.as_str(), *method),
        ("b", gp::METHOD_PEER_REVOKE)
    );
    assert_eq!(params["grant"], GRANT);
}

#[gpui::test]
fn a_joined_member_is_renewed_once_and_not_with_every_read(cx: &mut TestAppContext) {
    let _live = Live::on();
    let ready = json!([{ "member_id": "ada", "status": "ready" }]);
    let ((win, mut vcx, mut rx), seen) = shared(cx, ready.clone());
    upd(win, &mut vcx, super::renew);
    vcx.run_until_parked();
    let sent = drain(&mut rx);
    reply(&mut vcx, sent[0].0, Ok(state(ready.clone(), false)));
    let sent = drain(&mut rx);
    assert_eq!(sent[0].1, gp::METHOD_PEER_REGISTER);
    reply(
        &mut vcx,
        sent[0].0,
        Ok(json!({ "registered": true, "target_install_id": "gw-b" })),
    );
    assert!(!methods(&seen).is_empty());
    for _ in 0..5 {
        for (id, method, _) in drain(&mut rx) {
            assert_eq!(method, gr::METHOD_GROUPS_STATE);
            reply(&mut vcx, id, Ok(state(ready.clone(), false)));
        }
        upd(win, &mut vcx, super::renew);
        vcx.run_until_parked();
    }
    assert!(methods(&seen).is_empty());
}

#[gpui::test]
fn start_without_asks_and_keeps_the_old_group_until_the_new_one_is_whole(cx: &mut TestAppContext) {
    let _live = Live::on();
    let ((win, mut vcx, mut rx), _seen) = shared(cx, json!([]));
    click(&mut vcx, "group-peer-without-0");
    assert!(vcx.debug_bounds("group-peer-without-question").is_some());
    assert!(drain(&mut rx).is_empty());
    click(&mut vcx, "group-peer-without-start");
    let first = drain(&mut rx);
    assert_eq!(first[0].1, g::METHOD_GROUPS_CREATE);
    assert_eq!(first[0].2["name"], "Ops 2");
    let who = first[0].2["members"].as_array().unwrap();
    assert_eq!(
        who.iter().map(|m| &m["member_id"]).collect::<Vec<_>>(),
        ["linus", "grace"]
    );

    // Nobody answered: the same request goes out again, so no second group is made.
    reply(
        &mut vcx,
        first[0].0,
        Err("Gateway request timed out; outcome unknown".into()),
    );
    let why = vcx.debug_bounds("group-peer-without-trouble");
    let start = vcx.debug_bounds("group-peer-without-start");
    let window = vcx.update(|w, _| w.viewport_size());
    assert!(why.is_some(), "{start:?} {window:?}");
    assert!(
        start.is_some_and(|b| b.bottom() < window.height),
        "{start:?} {window:?}"
    );
    click(&mut vcx, "group-peer-without-start");
    let again = drain(&mut rx);
    assert_eq!(again[0].2["room_id"], first[0].2["room_id"]);
    let made = json!({ "room": { "room_id": first[0].2["room_id"], "name": "Ops 2",
        "authority_gateway_id": "gw-a", "authority_epoch": 1, "members": who } });
    reply(&mut vcx, again[0].0, Ok(made));
    let sent = drain(&mut rx);
    let end = sent
        .iter()
        .find(|s| s.1 == g::METHOD_GROUPS_DISBAND)
        .expect("all are in");
    assert_eq!(end.2["room_id"], "r1");
    upd(win, &mut vcx, |ws, _| {
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().title(),
            "Ops 2"
        );
        assert!(
            ws.group_chats
                .sidebar
                .rooms
                .iter()
                .any(|r| r.room_id == "r1")
        );
    });
    let gone = json!({ "tombstone": { "room_id": "r1", "disbanded_at": 9.0 } });
    reply(&mut vcx, end.0, Ok(gone));
    upd(win, &mut vcx, |ws, _| {
        assert!(
            !ws.group_chats
                .sidebar
                .rooms
                .iter()
                .any(|r| r.room_id == "r1")
        );
    });
}

#[test]
fn a_failed_join_says_what_to_do_and_never_shows_a_code() {
    let say = |code: &str| super::join_text(&JoinError::Refused(code.into()), "Ada");
    assert!(say("api_server_required").contains("Its API server is off"));
    assert!(say("peer_unreachable").contains("couldn\u{2019}t reach"));
    for code in [
        "endpoint_required",
        "peer_target_mismatch",
        "text_only_required",
    ] {
        assert!(!say(code).contains(code), "{code}");
    }
    let taken = ["Ops".to_owned(), "Ops 2".to_owned()];
    assert_eq!(free_name("Ops", &taken), "Ops 3");
    assert_eq!(free_name("New", &taken), "New");
}

/// The room belongs to a sibling of the front agent. Only the saved-address lookup and
/// credentials are replaced; both ends speak over real gateway sockets.
#[gpui::test]
fn register_at_the_rooms_agent_and_revoke_at_the_peer_over_the_wire(cx: &mut TestAppContext) {
    use super::super::peer_link::{PeerRoute, call_peer};
    use crate::globals::ProtocolClientGlobal as Pcg;
    use crate::workspace_actions::session_actions::archive_undo::tests::wait_until;
    use wings_protocol::api::Connection;
    use wings_protocol::core::Client;
    use wings_protocol::remote_rpc::stub;
    let _live = Live::on();
    let ((win, mut v, _), _) = shared(cx, json!([]));
    let seen = Seen::default();
    let remote = seen.clone();
    let url = stub::serve(Box::new(move |method, params| {
        let method = match method {
            gp::METHOD_PEER_INVITE => gp::METHOD_PEER_INVITE,
            gp::METHOD_PEER_REVOKE => gp::METHOD_PEER_REVOKE,
            g::METHOD_GROUPS_CAPABILITIES => g::METHOD_GROUPS_CAPABILITIES,
            _ => return Value::Null,
        };
        let route = PeerRoute {
            connection_id: "b".into(),
            profile: params["profile"].as_str().unwrap().to_owned(),
        };
        let call = (route, method, params.clone());
        let reply = answer(&call).unwrap();
        remote.lock().unwrap().push(call);
        reply
    }));
    let home = seen.clone();
    let mut ended = false;
    let local = stub::serve(Box::new(move |method, params| match method {
        "profiles.list" => {
            json!({"profiles":(["default","ops"].map(|name| json!({"name":name,"canonical_session":null,"worker_session":null,"last_session":null})))})
        }
        gr::METHOD_GROUPS_STATE => state(json!([]), ended),
        gp::METHOD_PEER_REGISTER => {
            let route = PeerRoute {
                connection_id: "local".into(),
                profile: params["profile"].as_str().unwrap().to_owned(),
            };
            home.lock()
                .unwrap()
                .push((route, gp::METHOD_PEER_REGISTER, params.clone()));
            ended = true;
            json!({"registered":false})
        }
        _ => json!({}),
    }));
    let (tx, events) = wings_protocol::transport::start(|| {});
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: local,
        profile: "default".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    while !c.agent_available("ops") {
        c.event(
            events
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
        );
    }
    v.update(|_, cx| {
        cx.set_global(Pcg(c));
        cx.set_global(PeerDoor(Arc::new(move |_, calls| {
            let (tx, rx) = async_channel::unbounded();
            for (n, (route, method, params)) in calls.into_iter().enumerate() {
                if route.connection_id == "b" {
                    tx.try_send((n, call_peer(url.clone(), &route.profile, method, params)))
                        .unwrap();
                } else {
                    assert_eq!(method, g::METHOD_GROUPS_CAPABILITIES);
                }
            }
            rx
        })));
    });
    upd(win, &mut v, |ws, cx| {
        let room = serde_json::from_value(r1(false)).unwrap();
        super::invite_all(ws, &room, "ops", cx);
    });
    wait_until(&mut v, |v| {
        for event in events.try_iter() {
            v.update_global::<Pcg, _>(|g, _| g.0.event(event));
        }
        win.read_with(v, |ws, _| ws.group_chats.peers.busy.is_empty())
            .unwrap()
    });
    let calls = seen.lock().unwrap();
    let roles: Vec<_> = calls
        .iter()
        .map(|(route, method, _)| {
            (
                route.connection_id.as_str(),
                route.profile.as_str(),
                *method,
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            ("b", "ada", g::METHOD_GROUPS_CAPABILITIES),
            ("b", "ada", gp::METHOD_PEER_INVITE),
            ("local", "ops", gp::METHOD_PEER_REGISTER),
            ("b", "ada", gp::METHOD_PEER_REVOKE)
        ]
    );
    assert_eq!(calls[2].2["grant"], GRANT);
    assert_eq!(calls[3].2["grant"], GRANT);
}
