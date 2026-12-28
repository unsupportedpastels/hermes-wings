use super::*;
#[test]
fn upstream_validate_ws_ticket_target_pins_relay_plugin_prefix_without_path() {
    crate::install_test_guards();
    let relay = |cid: &str, pid: Option<&str>, path: Option<&str>| WsTicketTarget {
        socket: WsSocketKind::Relay,
        connection_id: cid.into(),
        profile: "atlas".into(),
        plugin_id: pid.map(str::to_owned),
        path: path.map(str::to_owned),
    };
    let pfx = "/api/relay/remote-1/api/plugins/kanban";
    let (ok, dbl) = (format!("{pfx}/ws"), format!("/api/plugins/kanban{pfx}/ws"));
    let chk = |t: &WsTicketTarget, p: Option<&str>| validate_ws_ticket_target(t, None, p);
    let forb =
        |t: &WsTicketTarget, p: Option<&str>| matches!(chk(t, p), Err(UpstreamError::Forbidden(_)));
    let suf = "|/|-evil/ws|/../other/ws|/%2e%2e/other/ws|/%252e%252e/other/ws|/a//b|/ws?x=1";
    let abs = "/api/relay/remote-2/api/plugins/kanban/ws|/api/relay/remote-1/api/plugins/other/ws|/api/plugins/kanban/ws";
    for path in [None, Some("   ")] {
        let t = relay("remote-1", Some("kanban"), path);
        assert!(chk(&t, Some(&ok)).is_ok() && chk(&t, Some(&format!("{ok}/sub"))).is_ok());
        assert!(forb(&t, None) && forb(&t, Some(&dbl)));
        assert!(suf.split('|').all(|s| forb(&t, Some(&format!("{pfx}{s}")))));
        assert!(abs.split('|').all(|p| forb(&t, Some(p))));
    }
    assert!(forb(
        &relay("LOCAL", Some("kanban"), None),
        Some("/api/relay/LOCAL/api/plugins/kanban/ws")
    ));
    let pin = relay("remote-1", Some("kanban"), Some(&ok));
    assert!(
        chk(&pin, Some(&ok)).is_ok()
            && forb(&pin, Some(&dbl))
            && forb(&pin, Some(&format!("{ok}/x")))
    );
    assert!(chk(&relay("remote-1", None, None), None).is_ok());
}

#[test]
fn gateway_upstream_signout_switch_and_suspend_cancel_only_own_ws_tunnels() {
    crate::install_test_guards();
    let up_a = GatewayPortalUpstream::offline();
    let up_b = GatewayPortalUpstream::offline();
    let ta = up_a.ws_tunnels().expect("upstream exposes ws_tunnels");
    let tb = up_b.ws_tunnels().expect("upstream exposes ws_tunnels");
    assert!(!Arc::ptr_eq(&ta, &tb));
    assert_eq!((ta.epoch(), tb.epoch()), (0, 0));

    let conn = |url: &str| Connection {
        url: url.into(),
        ..Connection::default()
    };
    up_a.set_connection(Some(conn("http://127.0.0.1:9991")));
    assert_eq!((ta.epoch(), tb.epoch()), (1, 0));
    up_a.set_connection(Some(conn("http://127.0.0.1:9992")));
    assert_eq!((ta.epoch(), tb.epoch()), (2, 0));
    up_a.suspend();
    assert_eq!((ta.epoch(), tb.epoch()), (3, 0));
    up_a.set_connection(None);
    assert_eq!((ta.epoch(), tb.epoch()), (4, 0));
}
