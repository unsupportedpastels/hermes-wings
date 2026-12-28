//! What a dropped connection costs, and that nothing changed meanwhile is missed.

use super::*;
use crate::live_client::sync::rest::{check_list, refresh_session_meta_with_http};
use crate::upstream::GatewayPortalUpstream;
use wings_protocol::http_proxy::ProxyRequest;

const LIST: &str = "/api/sessions";

/// Loads the list and its rows, then drops the connection and brings it back.
fn dropped(cx: &mut TestAppContext, etag: Option<&str>) -> (Rig, VisualTestContext) {
    let (mut r, mut vcx) = rig(cx);
    let rows = json!({"sessions": [list_row("s1", "One", false)]});
    r.stub.route(LIST, 200, &rows, etag, false);
    r.load_meta(&mut vcx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.list(false);
        });
    });
    for (id, method, params) in drain_rpcs(&mut r.rx) {
        if method == "session.list" {
            let result = if params["scope"] == "stored" {
                Ok(rows.clone())
            } else {
                Ok(json!({"sessions": []}))
            };
            event(&mut vcx, Event::Result { id, result });
        }
    }
    event(&mut vcx, Event::Disconnected("Connection reset".into()));
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.force_reconnect()));
    event(&mut vcx, Event::Connecting(String::new()));
    event(&mut vcx, Event::Connected);
    let sent = drain_rpcs(&mut r.rx);
    assert!(sent.iter().all(|(_, m, _)| m != "session.list"), "{sent:?}");
    (r, vcx)
}

fn event(vcx: &mut VisualTestContext, event: Event) {
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(event)));
}

fn check(r: &Rig, vcx: &mut VisualTestContext) {
    r.win
        .update(vcx, |ws, w, cx| check_list(ws, Some(&r.http), w, cx))
        .unwrap();
}

/// Lists asked for, by scope, until the check is over.
fn lists(r: &mut Rig, vcx: &mut VisualTestContext, reads: usize) -> Vec<String> {
    wait_until(vcx, |_| r.stub.hits(LIST).len() == reads);
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();
    let sent = drain_rpcs(&mut r.rx).into_iter();
    sent.filter(|(_, m, _)| m == "session.list")
        .map(|(_, _, p)| p["scope"].as_str().unwrap().to_owned())
        .collect()
}

#[gpui::test]
fn an_unchanged_list_is_not_downloaded_again(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = dropped(cx, Some("\"a\""));
    check(&r, &mut vcx);
    check(&r, &mut vcx);
    assert_eq!(lists(&mut r, &mut vcx, 2), ["live"], "who is working");
    assert_eq!(r.stub.hits(LIST), [200, 304]);
}

#[gpui::test]
fn a_check_behind_another_read_of_the_list_waits_for_it(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = dropped(cx, Some("\"a\""));
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_session_meta_with_http(ws, &r.http, "default", true, w, cx);
            check_list(ws, Some(&r.http), w, cx);
        })
        .unwrap();
    assert_eq!(lists(&mut r, &mut vcx, 3), ["live"]);
    assert_eq!(r.stub.hits(LIST), [200, 304, 304]);
}

#[gpui::test]
fn a_gateway_without_etags_is_compared_by_content(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = dropped(cx, None);
    check(&r, &mut vcx);
    assert_eq!(lists(&mut r, &mut vcx, 2), ["live"]);
    assert_eq!(r.stub.hits(LIST), [200, 200]);
}

#[gpui::test]
fn what_changed_while_the_network_was_gone_is_loaded(cx: &mut TestAppContext) {
    for rows in [
        json!([list_row("s1", "Renamed", false)]),
        json!([list_row("s2", "New", false), list_row("s1", "One", false)]),
        json!([list_row("s1", "One", true)]),
        json!([]),
    ] {
        let (mut r, mut vcx) = dropped(cx, Some("\"a\""));
        r.stub.route(
            LIST,
            200,
            &json!({ "sessions": rows }),
            Some("\"b\""),
            false,
        );
        check(&r, &mut vcx);
        let asked = lists(&mut r, &mut vcx, 2);
        assert!(asked.contains(&"stored".to_owned()), "{rows}");
    }
}

#[gpui::test]
fn a_failed_check_loads_the_list(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = dropped(cx, Some("\"a\""));
    r.stub.route(LIST, 500, &json!({}), None, false);
    check(&r, &mut vcx);
    assert!(lists(&mut r, &mut vcx, 2).contains(&"stored".to_owned()));
}

#[gpui::test]
fn stored_replies_outlive_the_network_but_not_the_account(cx: &mut TestAppContext) {
    let (mut r, _vcx) = rig(cx);
    r.stub
        .route("/api/profiles", 200, &json!({}), Some("\"p\""), false);
    let up = GatewayPortalUpstream::offline();
    let read = |up: &GatewayPortalUpstream| {
        let request = ProxyRequest {
            method: "GET".into(),
            path: "/api/profiles".into(),
            ..Default::default()
        };
        let http = up.http_client().expect("connected");
        http.forward_conditional(&request).unwrap();
    };
    up.set_connection(Some(r.conn.clone()));
    read(&up);
    up.suspend();
    assert!(up.http_client().is_none(), "nothing is sent meanwhile");
    up.set_connection(Some(r.conn.clone()));
    read(&up);
    up.suspend();
    up.set_connection(None);
    up.set_connection(Some(r.conn.clone()));
    read(&up);
    assert_eq!(r.stub.hits("/api/profiles"), [200, 304, 200]);
}
