use gpui::{Modifiers, TestAppContext, VisualTestContext as Vcx};
use wings_sidebar::fleet_state::FleetAction;
use wings_sidebar::model::SidebarAction as Sa;

use super::*;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::tests::act;
use crate::workspace_actions::session_actions::archive_undo::tests::{
    self as ht, MockServer, Reply,
};
use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests as projects;

fn ok(body: &'static str) -> Reply {
    Reply::new("200 OK", body)
}

fn client(server: &MockServer) -> HttpProxyClient {
    HttpProxyClient::new(wings_protocol::api::Connection {
        url: server.url.clone(),
        token: "synthetic".into(),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn readiness_reads_as_main_does() {
    let ok = |v: Value| Ok::<_, String>(v);
    let set = || ok(json!({ "provider_configured": true }));
    let read = |a, b| readiness(&a, &b).map(|i| (i.ready, i.reason));
    assert_eq!(read(set(), ok(json!({ "ok": true }))), Some((true, None)));
    let bad = json!({ "ok": false, "error": " Key expired " });
    let why = Some("Key expired".to_owned());
    assert_eq!(read(set(), ok(bad.clone())), Some((false, why)));
    let unset = ok(json!({ "provider_configured": false }));
    assert_eq!(read(unset, ok(bad)), Some((false, None)));
    assert_eq!(
        read(set(), Err("no such method".into())),
        Some((true, None))
    );
    assert_eq!(read(Err(String::new()), Err(String::new())), None);
}

#[test]
fn a_shared_gateway_names_every_agent_default_first() {
    let names = |v: Value| shared(&v);
    let many = json!({ "gateway_shared_with": ["ops", "default", " ops ", ""] });
    assert_eq!(names(many), ["default", "ops"]);
    assert!(names(json!({ "gateway_shared_with": ["default"] })).is_empty());
    assert!(names(json!({})).is_empty());
}

#[test]
fn a_restart_survives_its_own_outage_but_reports_a_failed_exit() {
    const STARTED: &str = r#"{"ok":true,"name":"gateway-restart"}"#;
    let tick = Duration::from_millis(1);
    let server = MockServer::start(vec![
        ok(STARTED),
        Reply::new("503 Service Unavailable", "{}"),
        ok(r#"{"running":false,"exit_code":null}"#),
        ok(r#"{"running":true,"exit_code":null}"#),
        ok(r#"{"running":false,"exit_code":0}"#),
    ]);
    assert_eq!(run_restart(client(&server), tick), Ok(()));
    let sent = server.next_req();
    assert_eq!(
        (sent.method.as_str(), sent.target.as_str()),
        ("POST", "/api/gateway/restart")
    );
    let asked = server.next_req().target;
    assert!(
        asked.starts_with("/api/actions/gateway-restart/status"),
        "{asked}"
    );

    let server = MockServer::start(vec![ok(STARTED), ok(r#"{"running":false,"exit_code":3}"#)]);
    assert!(run_restart(client(&server), tick).is_err());
}

#[gpui::test]
fn restart_asks_first_and_sends_nothing_when_refused(cx: &mut TestAppContext) {
    let server = MockServer::start(vec![ok(r#"{"gateway_shared_with":["default","ops"]}"#)]);
    let (win, mut vcx, _rx) = projects::window(cx);
    vcx.background_executor.allow_parking();
    let http = client(&server);
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.connection_id = "home".into();
        ws.workspace.sidebar.host_label = Some("Home".into());
        let connection = http.connection().clone();
        ws.secondary.upstream().set_connection(Some(connection));
    })
    .unwrap();
    act(win, &mut vcx, FleetAction::Restart);
    assert_eq!(server.next_req().target, "/api/status");
    ht::wait_until(&mut vcx, |vcx| vcx.debug_bounds("tool-confirm").is_some());
    let click = |vcx: &mut Vcx, name: &'static str| {
        let at = vcx.debug_bounds(name).expect(name).center();
        vcx.simulate_click(at, Modifiers::none());
        vcx.run_until_parked();
    };
    click(&mut vcx, "tool-confirm-cancel");
    assert!(vcx.debug_bounds("tool-confirm").is_none());
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.sidebar.fleet.own.restarting);
    })
    .unwrap();
    // The server has no reply left: a restart request would fail here.
    server.finish();
}

#[gpui::test]
fn the_menu_asks_once_whether_a_model_answers(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = projects::window(cx);
    let _ = projects::sent(&mut rx);
    win.update(&mut vcx, |ws, _, _| {
        ws.gateway_url = Some("https://gw.example.invalid/path".into());
    })
    .unwrap();
    let open = |vcx: &mut Vcx| {
        win.update(vcx, |ws, w, cx| {
            let menu = Sa::OpenGatewayMenu {
                connection_id: None,
                anchor: gpui::point(gpui::px(200.0), gpui::px(20.0)),
            };
            ws.handle_sidebar_action(menu, w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
    };
    open(&mut vcx);
    assert!(vcx.debug_bounds("sidebar-gateway-menu").is_some());
    let asked = projects::sent(&mut rx);
    let methods: Vec<_> = asked.iter().map(|(_, m, _)| m.as_str()).collect();
    assert_eq!(methods, ["setup.status", "setup.runtime_check"]);
    win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for (id, method, _) in asked {
                let body = if method == "setup.status" {
                    json!({ "provider_configured": true })
                } else {
                    json!({ "ok": true })
                };
                g.0.event(wings_protocol::api::Event::Result {
                    id,
                    result: Ok(body),
                });
            }
        });
    })
    .unwrap();
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        let own = &ws.workspace.sidebar.fleet.own;
        assert!(own.inference.as_ref().is_some_and(|i| i.ready));
        assert_eq!(own.address, "gw.example.invalid");
    })
    .unwrap();
    for _ in 0..3 {
        open(&mut vcx);
    }
    assert!(
        projects::sent(&mut rx).is_empty(),
        "opening it again asks nothing"
    );
}

/// The palette asks the same question, also over a web page, which then makes room.
#[gpui::test]
fn the_palette_asks_over_a_page(cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    let server = MockServer::start(vec![ok(r#"{}"#)]);
    let (win, mut vcx, _rx) = projects::window(cx);
    vcx.background_executor.allow_parking();
    let connection = client(&server).connection().clone();
    let makes_room = |ws: &WingsWorkspace, _: &gpui::App| {
        crate::secondary_fallback::workspace_blocks_secondary(ws)
    };
    win.update(&mut vcx, |ws, window, cx| {
        ws.secondary.upstream().set_connection(Some(connection));
        ws.shell.active_nav = NavDestination::Settings;
        assert!(!makes_room(ws, cx));
        assert!(crate::palette::run(ws, "palette:restart", window, cx));
    })
    .unwrap();
    assert_eq!(server.next_req().target, "/api/status");
    ht::wait_until(&mut vcx, |vcx| win.read_with(vcx, makes_room).unwrap());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tool-confirm").is_some());
    server.finish();
}
