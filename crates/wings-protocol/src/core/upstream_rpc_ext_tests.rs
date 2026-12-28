use super::*;
use crate::api::{Command, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn online_client() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "synth-root-tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    drain_rpcs(&mut rx);
    c.pending.clear();
    (c, rx)
}

fn attach_session(c: &mut Client, rx: &mut Rx, sid: &str) {
    c.install_snapshot(
        &json!({
            "session_id": sid,
            "stored_session_id": sid,
            "subscription_id": format!("sub-{sid}"),
            "execution_generation": 2,
            "messages": [],
        }),
        false,
    );
    drain_rpcs(rx);
}

fn drain_rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn next_rpc(rx: &mut Rx) -> (u64, String, Value) {
    let mut sent = drain_rpcs(rx);
    assert_eq!(sent.len(), 1, "expected 1 rpc, got {sent:?}");
    sent.remove(0)
}

fn fork_secondary(c: &mut Client, root_rx: &mut Rx, name: &str, bring_online: bool) -> (u64, Rx) {
    c.set_agents_for_test(vec!["default".into(), name.into()]);
    let slot = c.ensure_agent(name).expect("fork secondary");
    let sec_rx = match root_rx.try_recv() {
        Ok(Command::Fork { commands, .. }) => commands,
        _ => panic!("expected Fork"),
    };
    let to_sec = |ev| Event::Agent {
        slot,
        event: Box::new(ev),
    };
    c.event(to_sec(Event::Connecting(String::new())));
    if bring_online {
        c.event(to_sec(Event::Connected));
    }
    (slot, sec_rx)
}

#[test]
fn all_sixteen_misc_rpcs_emit_exact_closed_schemas() {
    let (mut c, mut rx) = online_client();

    let _ = c.preview_restart(
        Some("default"),
        "s1",
        "http://127.0.0.1:3000",
        Some("/srv/app"),
        Some("vite"),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "preview.restart");
    assert_eq!(
        p,
        json!({"profile":"default","session_id":"s1","url":"http://127.0.0.1:3000","cwd":"/srv/app","context":"vite"})
    );

    let _ = c.browser_manage(None, " ", None, None);
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        ("browser.manage", json!({"action":"status"}))
    );

    let _ = c.browser_manage(
        Some("default"),
        "connect",
        Some("http://127.0.0.1:9222"),
        Some("s1"),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "browser.manage");
    assert_eq!(
        p,
        json!({"profile":"default","action":"connect","url":"http://127.0.0.1:9222","session_id":"s1"})
    );

    let _ = c.cli_exec(None, &["profile".into(), "list".into()], Some(15));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        ("cli.exec", json!({"argv":["profile","list"],"timeout":15}))
    );

    let _ = c.cron_manage(
        Some("default"),
        "add",
        json!({"schedule":"0 9 * * *","prompt":"ping","name":null}),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "cron.manage",
            json!({"profile":"default","action":"add","schedule":"0 9 * * *","prompt":"ping"})
        )
    );

    let _ = c.pdf_attach(
        None,
        "s1",
        json!({"content_base64":"JVBERi0=","filename":"doc.pdf","first_page":1,"last_page":2}),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "pdf.attach",
            json!({"session_id":"s1","content_base64":"JVBERi0=","filename":"doc.pdf","first_page":1,"last_page":2})
        )
    );

    let _ = c.llm_oneshot(
        None,
        json!({"template":"commit_message","variables":{"diff":"+a"},"temperature":0.2,"max_tokens":64,"input":null}),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "llm.oneshot",
            json!({"template":"commit_message","variables":{"diff":"+a"},"temperature":0.2,"max_tokens":64})
        )
    );

    let _ = c.reload_env(Some("default"), Some("s1"));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        ("reload.env", json!({"profile":"default","session_id":"s1"}))
    );

    let _ = c.reload_mcp(Some("default"), Some("s1"), true, false, None, Some("r2"));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "reload.mcp");
    assert_eq!(p, json!({"session_id":"s1","confirm":true,"rev":"r2"}));
    assert!(p.get("profile").is_none(), "reload.mcp must omit profile");

    let _ = c.profiles_configure(
        None,
        Some("ops"),
        json!({"description":"Operations","soul":"","enabled_mcp_servers":[]}),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "profiles.configure",
            json!({"name":"ops","description":"Operations","soul":"","enabled_mcp_servers":[]})
        )
    );

    let _ = c.profiles_create(
        Some("default"),
        "analyst",
        json!({"clone_from":"default","description":"Research"}),
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "profiles.create",
            json!({"profile":"default","name":"analyst","clone_from":"default","description":"Research"})
        )
    );

    let _ = c.profiles_describe(None, Some("analyst"));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        ("profiles.describe", json!({"name":"analyst"}))
    );

    let _ = c.profiles_set_asset(
        Some("default"),
        Some("analyst"),
        "avatar",
        Some("data:image/png;base64,AA=="),
        false,
    );
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "profiles.set_asset",
            json!({"profile":"default","name":"analyst","asset":"avatar","data":"data:image/png;base64,AA=="})
        )
    );

    let _ = c.profiles_set_asset(None, Some("analyst"), "avatar", None, true);
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "profiles.set_asset",
            json!({"name":"analyst","asset":"avatar","clear":true})
        )
    );

    let _ = c.mcp_servers_list(Some("default"));
    assert_eq!(next_rpc(&mut rx).1, "mcp.servers.list");

    let _ = c.mcp_servers_set_api_key(Some("default"), "docs", "demo-val-123", Some("DOCS_KEY"));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "mcp.servers.set_api_key",
            json!({"profile":"default","name":"docs","value":"demo-val-123","env_var":"DOCS_KEY"})
        )
    );

    let _ = c.mcp_servers_status(None);
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!((m.as_str(), p), ("mcp.servers.status", json!({})));

    let _ = c.mcp_servers_test(Some("default"), "docs", true);
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "mcp.servers.test",
            json!({"profile":"default","name":"docs","refresh":true})
        )
    );
}

#[test]
fn rejects_invalid_params_and_unknown_keys_before_wire() {
    let (mut c, mut rx) = online_client();
    let bad = vec![
        c.preview_restart(None, " ", "http://127.0.0.1:1", None, None),
        c.preview_restart(None, "s1", "http://127.0.0.1:1\n", None, None),
        c.browser_manage(None, "launch", None, None),
        c.browser_manage(None, "connect", Some("http://x\x00"), None),
        c.cli_exec(None, &[], None),
        c.cli_exec(None, &["".into()], None),
        c.cli_exec(None, &["status".into(), "a\0b".into()], None),
        c.cli_exec(None, &["status".into()], Some(0)),
        c.cron_manage(None, "bogus", json!({})),
        c.cron_manage(None, "list", json!({"extra": 1})),
        c.cron_manage(None, "add", json!({"schedule": "0 * * * *"})),
        c.cron_manage(None, "remove", json!({})),
        c.pdf_attach(None, "", json!({"path": "/tmp/a.pdf"})),
        c.pdf_attach(None, "s1", json!({"filename": "a.pdf"})),
        c.pdf_attach(None, "s1", json!({"path": "/a.pdf", "extra": true})),
        c.pdf_attach(None, "s1", json!({"path": "/a.pdf", "first_page": 0})),
        c.pdf_attach(
            None,
            "s1",
            json!({"path": "/a.pdf", "first_page": 3, "last_page": 1}),
        ),
        c.llm_oneshot(None, json!({})),
        c.llm_oneshot(None, json!({"input": "hi", "extra": 1})),
        c.llm_oneshot(None, json!({"input": "hi", "max_tokens": 0})),
        c.llm_oneshot(None, json!({"input": "hi", "variables": "nope"})),
        c.llm_oneshot(None, json!({"input": "hi", "session_id": "  "})),
        c.llm_oneshot(None, json!({"input": "hi", "session_id": 42})),
        c.profiles_configure(None, None, json!("not-an-object")),
        c.profiles_configure(None, None, json!({"unknown_key": 1})),
        c.profiles_configure(None, Some("../bad"), json!({})),
        c.profiles_create(None, "bad/name", json!({})),
        c.profiles_create(None, "ok", json!({"clone_from": ".."})),
        c.profiles_describe(None, Some(" bad")),
        c.profiles_set_asset(None, None, "../avatar", Some("x"), false),
        c.profiles_set_asset(None, None, "avatar", None, false),
        c.profiles_set_asset(None, None, "avatar", Some("x"), true),
        c.mcp_servers_set_api_key(None, " ", "v", None),
        c.mcp_servers_set_api_key(None, "srv", "", None),
        c.mcp_servers_set_api_key(None, "srv", "v", Some("9BAD")),
        c.mcp_servers_test(None, "bad\n", false),
        c.mcp_servers_list(Some("bad/prof")),
    ];
    for (idx, r) in bad.into_iter().enumerate() {
        assert!(
            matches!(r.try_recv(), Ok(Err(_))),
            "case {idx} should fail immediately"
        );
    }
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[test]
fn slot_routing_directs_by_profile_or_session_and_fails_closed() {
    let (mut c, mut root_rx) = online_client();
    attach_session(&mut c, &mut root_rx, "s-def");
    let (ops_slot, mut ops_rx) = fork_secondary(&mut c, &mut root_rx, "ops", true);
    assert!(c.new_agent_tab("ops"));
    attach_session(&mut c, &mut ops_rx, "s-ops");
    drain_rpcs(&mut ops_rx);
    // Return focus to root slot.
    c.select(0);
    assert_eq!(c.agent_slot(), 0);

    // Explicit profile routes to parked ops slot without switching active slot.
    let _ = c.mcp_servers_status(Some("ops"));
    assert_eq!(c.agent_slot(), 0);
    assert!(drain_rpcs(&mut root_rx).is_empty());
    let (_, m, p) = next_rpc(&mut ops_rx);
    assert_eq!(
        (m.as_str(), p),
        ("mcp.servers.status", json!({"profile": "ops"}))
    );

    // Session-scoped reload.mcp routes to ops slot and never injects `profile`.
    let _ = c.reload_mcp(None, Some("s-ops"), true, true, None, None);
    assert_eq!(c.agent_slot(), 0);
    assert!(drain_rpcs(&mut root_rx).is_empty());
    let (_, m, p) = next_rpc(&mut ops_rx);
    assert_eq!(m, "reload.mcp");
    assert_eq!(
        p,
        json!({"session_id": "s-ops", "confirm": true, "always": true})
    );
    assert!(p.get("profile").is_none());

    // llm.oneshot routes via options.session_id when profile is None.
    assert_eq!(
        c.upstream_rpc_session_epoch("s-ops")
            .map(|(s, _, p)| (s, p)),
        Some((ops_slot, "ops".into()))
    );
    let _ = c.llm_oneshot(None, json!({"session_id": "s-ops", "input": "summarize"}));
    assert!(drain_rpcs(&mut root_rx).is_empty());
    assert_eq!(next_rpc(&mut ops_rx).1, "llm.oneshot");

    // llm.oneshot trims session_id on the wire so routing and payload agree.
    let _ = c.llm_oneshot(None, json!({"session_id": " s-ops ", "input": "trim me"}));
    assert!(drain_rpcs(&mut root_rx).is_empty());
    let (_, m, p) = next_rpc(&mut ops_rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "llm.oneshot",
            json!({"session_id": "s-ops", "input": "trim me"})
        )
    );

    // Unknown profile fails closed without emitting on either socket.
    assert!(
        c.mcp_servers_list(Some("ghost"))
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(drain_rpcs(&mut root_rx).is_empty() && drain_rpcs(&mut ops_rx).is_empty());

    // Offline secondary slot fails closed instead of leaking to online root.
    c.event(Event::Agent {
        slot: ops_slot,
        event: Box::new(Event::Disconnected("drop".into())),
    });
    let err = c
        .mcp_servers_list(Some("ops"))
        .try_recv()
        .unwrap()
        .unwrap_err();
    assert!(err.starts_with("Offline."));
    assert_eq!(c.upstream_rpc_session_epoch("s-ops"), None);
    assert!(drain_rpcs(&mut root_rx).is_empty() && drain_rpcs(&mut ops_rx).is_empty());
}

#[test]
fn missing_method_tolerance_redaction_and_epoch_fencing() {
    let (mut c, mut rx) = online_client();
    let (slot, epoch, profile) = c.upstream_rpc_epoch(Some("default")).expect("epoch");
    assert_eq!((slot, profile.as_str()), (0, "default"));
    assert!(c.upstream_rpc_reply_in_scope(slot, epoch, "default", &json!({"ok": true})));
    assert!(c.upstream_rpc_reply_in_scope(slot, epoch, "default", &json!({"profile": "default"})));
    assert!(!c.upstream_rpc_reply_in_scope(slot, epoch, "default", &json!({"profile": "other"})));

    let reply_rx = c.mcp_servers_list(Some("default"));
    let (id, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Err("-32601 Method not found: mcp.servers.list".into()),
    });
    let raw = reply_rx.try_recv().unwrap();
    assert!(Client::upstream_rpc_is_missing_method(
        raw.as_ref().unwrap_err()
    ));
    assert_eq!(Client::upstream_rpc_tolerate_missing(raw), Ok(None));

    for missing in [
        "-32601: Not implemented",
        "-32601 Not implemented",
        "Not implemented (-32601)",
        "Method not found",
        "method not found",
    ] {
        assert!(
            Client::upstream_rpc_is_missing_method(missing),
            "expected missing for {missing}"
        );
        assert_eq!(
            Client::upstream_rpc_tolerate_missing(Err(missing.into())),
            Ok(None)
        );
    }
    assert!(!Client::upstream_rpc_is_missing_method(
        "Method not found: outcome unknown"
    ));
    assert!(!Client::upstream_rpc_is_missing_method(
        "-32601: outcome unknown"
    ));
    assert!(!Client::upstream_rpc_is_missing_method("Not implemented"));
    assert_eq!(
        Client::upstream_rpc_tolerate_missing(Err("boom".into())),
        Err("boom".into())
    );
    assert_eq!(
        Client::upstream_rpc_tolerate_missing(Ok(json!({"servers": []}))),
        Ok(Some(json!({"servers": []})))
    );

    // Gateway error echoing root token is redacted.
    let key_rx = c.mcp_servers_set_api_key(None, "docs", "demo-val-123", None);
    let (id, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Err("denied synth-root-tok".into()),
    });
    let err = key_rx.try_recv().unwrap().unwrap_err();
    assert!(err.contains("[redacted]") && !err.contains("synth-root-tok"));

    // Disconnect invalidates the captured epoch and drops pending receivers; reconnect mints a new epoch.
    let pending_rx = c.mcp_servers_status(None);
    let _ = next_rpc(&mut rx);
    c.event(Event::Disconnected("closed".into()));
    assert!(pending_rx.try_recv().is_err());
    assert!(!c.upstream_rpc_reply_in_scope(slot, epoch, "default", &json!({})));
    c.dial();
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let (_, new_epoch, _) = c.upstream_rpc_epoch(None).expect("new epoch");
    assert_ne!(new_epoch, epoch);
    assert!(!c.upstream_rpc_reply_in_scope(slot, epoch, "default", &json!({})));
    assert!(c.upstream_rpc_reply_in_scope(slot, new_epoch, "default", &json!({})));
}
