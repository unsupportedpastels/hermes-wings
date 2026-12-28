//! Deleting a chat drops only the pin edit that belonged to it.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext};
use std::io::{Read, Write as _};
use std::net::TcpListener;
use std::time::Duration;
use wings_protocol::api::Connection;

/// Answers the revision read, then the delete with `status`. Returns the delete's request line.
fn serve_delete(status: &'static str) -> (String, std::thread::JoinHandle<String>) {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut line = String::new();
        let snapshot = r#"{"runtime_revision":2,"runtime_generation":5}"#;
        for (status, body) in [("200 OK", snapshot), (status, "{}")] {
            let (mut stream, _) = ln.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            line = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let len = body.len();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
        line
    });
    (url, handle)
}

fn delete_shared(status: &'static str, cx: &mut TestAppContext) -> (String, Vec<String>) {
    install_test_guards();
    let (url, server) = serve_delete(status);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut base = LoadedWorkspace::empty(None);
    base.active_profile = "default".into();
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.background_executor.allow_parking();
    win.update(&mut v, |ws, window, cx| {
        let conn = Connection {
            url,
            token: "tok".into(),
            ..Default::default()
        };
        ws.secondary.upstream().set_connection(Some(conn));
        let owners = ["default", "work"].map(|p| owner_of(ws, p));
        cx.update_default_global::<PinSync, _>(|sync, _| {
            for owner in &owners {
                sync.journal.record(&["shared".to_owned()], true, owner, 1);
            }
        });
        ws.begin_delete_session("shared", window, cx);
        ws.confirm_delete_session(Some(window), cx);
    })
    .unwrap();
    for _ in 0..6_000 {
        v.run_until_parked();
        let done = win.read_with(&v, |ws, _| ws.delete.as_ref().is_none_or(|d| !d.busy));
        if done.unwrap() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let left = v.update(|_, cx| {
        let journal = &cx.default_global::<PinSync>().journal;
        journal
            .intents()
            .iter()
            .filter_map(|i| i.profile.clone())
            .collect()
    });
    (server.join().unwrap(), left)
}

#[gpui::test]
fn a_confirmed_delete_settles_its_own_pin_edit_only(cx: &mut TestAppContext) {
    let (request, left) = delete_shared("200 OK", cx);
    assert!(request.starts_with("DELETE "), "{request}");
    assert_eq!(left, ["work"]);
}

#[gpui::test]
fn a_refused_delete_keeps_the_pin_edit(cx: &mut TestAppContext) {
    let (request, left) = delete_shared("409 Conflict", cx);
    assert!(request.starts_with("DELETE "), "{request}");
    assert_eq!(left, ["default", "work"]);
}
