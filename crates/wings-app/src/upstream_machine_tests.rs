use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_webview::embed::{PortalUpstream as _, UpstreamError};

use super::GatewayPortalUpstream;

const LAUNCH: &str = "default";

type Memory = Arc<Mutex<HashMap<String, bool>>>;

/// A gateway with the agents `default` and `ops`. Like Hermes it looks for the agent in the body
/// and the address, and takes its own when it finds none.
fn gateway() -> (String, Memory) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // wings:loopback-only
    let base = format!("http://{}", listener.local_addr().unwrap());
    let on = |agent: &str| (agent.to_owned(), true);
    let memory: Memory = Arc::new(Mutex::new(HashMap::from([on(LAUNCH), on("ops")])));
    let kept = Arc::clone(&memory);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, mut got, mut piece) = (stream.unwrap(), Vec::new(), [0; 4096]);
            let (head, body) = loop {
                let n = stream.read(&mut piece).unwrap();
                got.extend_from_slice(&piece[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let head = head.to_ascii_lowercase();
                let len = head.split("content-length: ").nth(1);
                let len = len.map_or(0, |l| l.lines().next().unwrap().parse().unwrap());
                if body.len() >= len {
                    break (head, body.to_owned());
                }
            };
            let target = head.split(' ').nth(1).unwrap();
            let query = target.split_once('?').map_or("", |(_, q)| q);
            let named = query.split('&').find_map(|p| p.strip_prefix("profile="));
            let body: Value = serde_json::from_str(&body).unwrap_or_default();
            let agent = body["profile"].as_str().or(named).unwrap_or(LAUNCH);
            let mut kept = kept.lock().unwrap();
            let (status, reply) = match kept.get_mut(agent) {
                Some(on) => {
                    if let Some(next) = body["config"]["memory"]["memory_enabled"].as_bool() {
                        *on = next;
                    }
                    ("200 OK", json!({ "memory": { "memory_enabled": *on } }))
                }
                None => ("404 Not Found", json!({ "detail": "no such agent" })),
            };
            let reply = reply.to_string();
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply.len()
            );
            stream.write_all((head + &reply).as_bytes()).unwrap();
        }
    });
    (base, memory)
}

fn connected(base: &str) -> GatewayPortalUpstream {
    crate::install_test_guards();
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(Connection {
        url: base.to_owned(),
        token: "synthetic".into(),
        ..Default::default()
    }));
    up
}

/// What the page bridge hands over for a request with these fields.
fn scope(agent: &str, machine: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("X-Hermes-Profile".to_owned(), agent.to_owned())];
    headers.extend(machine.map(|id| ("X-Hermes-Connection-Id".to_owned(), id.to_owned())));
    headers
}

fn switch_off(
    up: &GatewayPortalUpstream,
    scope: &[(String, String)],
) -> Result<u16, UpstreamError> {
    let body = json!({ "config": { "memory": { "memory_enabled": false } } }).to_string();
    up.api_request("PUT", "/api/config", None, scope, body.as_bytes())
        .map(|reply| reply.status)
}

fn shown(up: &GatewayPortalUpstream, path: &str, agent: &str) -> (u16, Value) {
    let reply = up.api_request("GET", path, None, &scope(agent, None), &[]);
    let reply = reply.unwrap();
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

fn agents(memory: &Memory) -> [bool; 2] {
    let memory = memory.lock().unwrap();
    [memory[LAUNCH], memory["ops"]]
}

#[test]
fn a_switch_on_one_agents_page_changes_that_agent_only() {
    let (base, memory) = gateway();
    let up = connected(&base);
    let value = |on: bool| (200, json!({ "memory": { "memory_enabled": on } }));
    assert_eq!(switch_off(&up, &scope("ops", None)).unwrap(), 200);
    assert_eq!(agents(&memory), [true, false]);
    // Each page shows its own agent, also from what is kept (`/api/config/defaults`).
    for path in [
        "/api/config",
        "/api/config/defaults",
        "/api/config/defaults",
    ] {
        assert_eq!(shown(&up, path, "ops"), value(false), "{path}");
        assert_eq!(shown(&up, path, LAUNCH), value(true), "{path}");
    }
    assert_eq!(switch_off(&up, &scope(LAUNCH, None)).unwrap(), 200);
    assert_eq!(agents(&memory), [false, false]);
    assert_eq!(switch_off(&up, &scope("gone", None)).unwrap(), 404);
}

#[test]
fn an_agent_that_cannot_be_named_changes_nobody() {
    let (base, memory) = gateway();
    let up = connected(&base);
    let long = "a".repeat(257);
    for bad in [
        scope("ops\u{7}", None),
        scope(&long, None),
        scope("ops", Some(&long)),
        // A machine this app does not know.
        scope("ops", Some("somewhere-else")),
    ] {
        let sent = switch_off(&up, &bad);
        assert!(
            matches!(sent, Err(UpstreamError::InvalidRequest(_))),
            "{sent:?}"
        );
    }
    assert_eq!(agents(&memory), [true, true]);
}

#[test]
fn an_agent_of_another_machine_is_changed_there() {
    let ((here, own), (there, other)) = (gateway(), gateway());
    let up = connected(&here);
    let dir = std::env::temp_dir().join(format!("wings-machine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    up.set_connection_store_dir(dir.clone());
    for row in [
        json!({ "id": "own-1", "kind": "remote", "url": here }),
        json!({ "id": "other-1", "kind": "remote", "url": there }),
        json!({ "id": "ssh-1", "kind": "ssh", "host": "box.example.test" }),
    ] {
        let saved = up.handle_bridge_call("connections.save", &[row]).unwrap();
        assert_eq!(saved["ok"], true);
    }
    let to = |machine| switch_off(&up, &scope("ops", Some(machine)));
    assert_eq!(to("other-1").unwrap(), 200);
    assert_eq!(
        (agents(&own), agents(&other)),
        ([true, true], [true, false])
    );
    // Not opened, so not reached; the agent of the same name here is left alone.
    assert!(matches!(to("ssh-1"), Err(UpstreamError::InvalidRequest(_))));
    assert_eq!(agents(&own), [true, true]);
    up.set_own_connection_id("own-1");
    assert_eq!(to("own-1").unwrap(), 200);
    assert_eq!(
        (agents(&own), agents(&other)),
        ([true, false], [true, false])
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// A chat of another machine is in front: a page of this one still saves for its own agent here.
#[gpui::test]
fn a_page_beside_a_chat_of_another_machine_saves_for_its_own_agent(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let (base, memory) = gateway();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        crate::globals::register_globals(cx, Default::default(), None);
        let client = wings_protocol::core::Client::new(tx);
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|w, cx| {
        crate::workspace::WingsWorkspace::new_for_options(Default::default(), w, cx)
    });
    win.update(cx, |ws, _, _| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url: base,
            token: "synthetic".into(),
            ..Default::default()
        }));
        ws.workspace.active_profile = "ops".into();
        let far = wings_protocol::remote_owner::encode("far-machine", LAUNCH);
        crate::remote_tabs::enter(&mut ws.workspace, &mut ws.live, &far, "Far".into());
        ws.sync_secondary_context();
        let page = ws.secondary.bridge_context(None);
        let sent = scope(&page.profile, Some(&page.connection_id));
        assert_eq!(switch_off(&ws.secondary.upstream(), &sent).unwrap(), 200);
    })
    .unwrap();
    let kept = memory.lock().unwrap();
    assert_eq!([kept[LAUNCH], kept["ops"]], [true, false]);
}
