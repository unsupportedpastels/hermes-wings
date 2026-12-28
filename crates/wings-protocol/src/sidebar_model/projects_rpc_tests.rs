use super::*;
use crate::api::{Command, Connection, Event};
use serde_json::json;
use tokio::sync::mpsc;

fn online_client(profile: &str) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: profile.into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain_rpcs(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn take_one(rx: &mut mpsc::UnboundedReceiver<Command>) -> (u64, String, Value) {
    let rpcs = drain_rpcs(rx);
    assert_eq!(rpcs.len(), 1, "expected 1 rpc, got {rpcs:?}");
    rpcs.into_iter().next().unwrap()
}

fn fork_agent(
    c: &mut Client,
    root_rx: &mut mpsc::UnboundedReceiver<Command>,
    name: &str,
    online: bool,
) -> (u64, mpsc::UnboundedReceiver<Command>) {
    assert!(c.new_agent_tab(name));
    let Ok(Command::Fork { slot, mut commands }) = root_rx.try_recv() else {
        panic!("expected Command::Fork for {name}");
    };
    while commands.try_recv().is_ok() {}
    if online {
        c.phase = Phase::Online;
    }
    (slot, commands)
}

#[test]
fn all_ten_projects_rpcs_emit_exact_openrpc_payloads() {
    assert_eq!(PortalProject::ALL_EXT_METHODS.len(), 10);
    let (mut c, mut rx) = online_client("default");

    let _ = c.projects_list(Some("default"));
    assert_eq!(take_one(&mut rx).1, "projects.list");
    let _ = c.projects_list(None);
    assert_eq!(take_one(&mut rx).2, json!({}));

    let _ = c.projects_get(Some("default"), "p_1");
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        ("projects.get", json!({"profile": "default", "id": "p_1"}))
    );

    let _ = c.projects_add_folder(Some("default"), "p_1", " /srv/app ", Some(" App "), true);
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.add_folder",
            json!({"profile": "default", "id": "p_1", "path": "/srv/app", "label": "App", "is_primary": true})
        )
    );

    let _ = c.projects_add_folder(None, "p_1", "~/repo", Some("   "), false);
    assert_eq!(
        take_one(&mut rx).2,
        json!({"id": "p_1", "path": "~/repo", "is_primary": false})
    );

    let _ = c.projects_remove_folder(Some("default"), "p_1", "/srv/app");
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.remove_folder",
            json!({"profile": "default", "id": "p_1", "path": "/srv/app"})
        )
    );

    let _ = c.projects_set_primary(Some("default"), "p_1", "C:\\work\\app");
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.set_primary",
            json!({"profile": "default", "id": "p_1", "path": "C:\\work\\app"})
        )
    );

    let _ = c.projects_archive(Some("default"), "p_1", false);
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.archive",
            json!({"profile": "default", "id": "p_1", "restore": false})
        )
    );

    let _ = c.projects_archive(None, "p_1", true);
    assert_eq!(take_one(&mut rx).2, json!({"id": "p_1", "restore": true}));

    let _ = c.projects_set_active(Some("default"), Some("p_1"));
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.set_active",
            json!({"profile": "default", "id": "p_1"})
        )
    );

    let _ = c.projects_set_active(Some("default"), None);
    assert_eq!(take_one(&mut rx).2, json!({"profile": "default"}));

    let _ = c.projects_for_cwd(Some("default"), Some("/srv/app"));
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.for_cwd",
            json!({"profile": "default", "cwd": "/srv/app"})
        )
    );

    let _ = c.projects_for_cwd(None, Some("  "));
    assert_eq!(take_one(&mut rx).2, json!({}));

    let _ = c.projects_discover_repos(Some("default"), true);
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.discover_repos",
            json!({"profile": "default", "scan": true})
        )
    );

    let repos = vec![
        json!(" /srv/a "),
        json!("   "),
        json!({"root": "/srv/b", "label": " B "}),
        json!({"root": "  ", "label": "skip"}),
        json!({"root": "/srv/c", "label": null}),
    ];
    let policy = json!({
        "enabled": true,
        "roots": ["/srv", " "],
        "exclude_paths": ["/srv/vendor"],
        "repo_scan_enabled": true
    });
    let _ = c.projects_record_repos(Some("default"), Some(&repos), Some(&policy));
    let (_, m, p) = take_one(&mut rx);
    assert_eq!(
        (m.as_str(), p),
        (
            "projects.record_repos",
            json!({
                "profile": "default",
                "repos": ["/srv/a", {"root": "/srv/b", "label": "B"}, {"root": "/srv/c"}],
                "discovery_policy": {
                    "enabled": true,
                    "roots": ["/srv"],
                    "exclude_paths": ["/srv/vendor"],
                    "repo_scan_enabled": true
                }
            })
        )
    );

    let _ = c.projects_record_repos(None, None, Some(&Value::Null));
    assert_eq!(take_one(&mut rx).2, json!({}));
}

#[test]
fn invalid_inputs_and_unknown_policy_keys_fail_closed_without_sending() {
    let (mut c, mut rx) = online_client("default");
    let long_id = "p".repeat(129);
    let long_label = "l".repeat(121);

    let errs = [
        c.project_rpc(None, "session.list", json!({})),
        c.project_rpc(None, "projects.list", json!(["not-obj"])),
        c.projects_list(Some("bad\nprof")),
        c.projects_get(None, ""),
        c.projects_get(None, " p_1 "),
        c.projects_get(None, ".."),
        c.projects_get(None, "../x"),
        c.projects_get(None, "a/b"),
        c.projects_get(None, NO_PROJECT_ID),
        c.projects_get(None, &long_id),
        c.projects_add_folder(None, "p_1", "relative/path", None, false),
        c.projects_add_folder(None, "p_1", "/srv/a\x00b", None, false),
        c.projects_add_folder(None, "p_1", "/srv/a", Some("bad\tlabel"), false),
        c.projects_add_folder(None, "p_1", "/srv/a", Some(&long_label), false),
        c.projects_remove_folder(None, "p_1", "rel"),
        c.projects_set_primary(None, "p_1", ""),
        c.projects_archive(None, NO_PROJECT_ID, false),
        c.projects_set_active(None, Some("")),
        c.projects_set_active(None, Some(NO_PROJECT_ID)),
        c.projects_for_cwd(None, Some("relative/cwd")),
        c.projects_record_repos(None, Some(&[json!(42)]), None),
        c.projects_record_repos(None, Some(&[json!({"root": "/srv/a", "extra": 1})]), None),
        c.projects_record_repos(None, Some(&[json!("relative/repo")]), None),
        c.projects_record_repos(None, None, Some(&json!({"unknown_key": true}))),
        c.projects_record_repos(None, None, Some(&json!({"roots": ["/bad\npath"]}))),
    ];
    for (idx, rx_err) in errs.into_iter().enumerate() {
        assert!(rx_err.try_recv().unwrap().is_err(), "case {idx} passed");
    }
    assert!(drain_rpcs(&mut rx).is_empty());

    let (tx_off, _rx_off) = mpsc::unbounded_channel();
    let mut off = Client::new(tx_off);
    assert!(
        off.projects_list(Some("default"))
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(off.projects_list(None).try_recv().unwrap().is_err());
    assert!(!off.project_target_online(Some("default")));
    assert!(!off.project_target_online(None));
}

#[test]
fn slot_pinned_routing_preserves_slot_selection_and_never_cross_routes() {
    let (mut c, mut atlas_rx) = online_client("atlas");
    c.set_agents_for_test(vec!["atlas".into(), "birch".into(), "ops".into()]);
    let (birch_slot, mut birch_rx) = fork_agent(&mut c, &mut atlas_rx, "birch", true);
    let selected = c.selected;
    assert_eq!(c.agent_slot(), birch_slot);

    // Parked online slot `atlas` receives its RPC on slot 0 without switching away from `birch`.
    let reply = c.projects_list(Some("atlas"));
    let (id, method, params) = take_one(&mut atlas_rx);
    assert_eq!(
        (method.as_str(), params),
        ("projects.list", json!({"profile": "atlas"}))
    );
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    assert_eq!((c.agent_slot(), c.selected), (birch_slot, selected));

    c.event(Event::Agent {
        slot: 0,
        event: Box::new(Event::Result {
            id,
            result: Ok(json!({"projects": [], "active_id": "p_atlas"})),
        }),
    });
    assert_eq!(
        reply.try_recv().unwrap().unwrap(),
        json!({"projects": [], "active_id": "p_atlas"})
    );

    // Unslotted sibling `ops` is rejected while a non-primary slot (`birch`) is active.
    assert!(!c.project_target_online(Some("ops")));
    assert_eq!(c.project_target_slot(Some("ops")), None);
    assert!(c.projects_list(Some("ops")).try_recv().unwrap().is_err());
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert!(drain_rpcs(&mut birch_rx).is_empty());

    // Active slot `birch` going offline does not block or redirect parked online `atlas`.
    c.phase = Phase::Lost;
    assert!(!c.project_target_online(Some("birch")));
    assert!(c.project_target_online(Some("atlas")));
    assert!(
        c.projects_get(Some("birch"), "p_1")
            .try_recv()
            .unwrap()
            .is_err()
    );
    let _ = c.projects_get(Some("atlas"), "p_1");
    assert_eq!(take_one(&mut atlas_rx).1, "projects.get");
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    assert_eq!((c.agent_slot(), c.selected), (birch_slot, selected));

    // Switch active tab back to `atlas` (slot 0); offline parked `birch` must not ride slot 0.
    assert!(c.select_silent(0));
    assert_eq!(c.agent_slot(), 0);
    assert!(c.project_target_online(Some("atlas")));
    assert!(!c.project_target_online(Some("birch")));
    assert!(c.projects_list(Some("birch")).try_recv().unwrap().is_err());
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert!(drain_rpcs(&mut birch_rx).is_empty());

    // Unslotted sibling `ops` is rejected even while primary slot 0 (`atlas`) is active.
    assert!(!c.project_target_online(Some("ops")));
    assert_eq!(c.project_target_slot(Some("ops")), None);
    assert_eq!(
        c.projects_list(Some("ops")).try_recv().unwrap(),
        Err(UNCONNECTED_PROFILE_ERR.into())
    );
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    // Trimmed alias of slot 0's own profile still resolves to slot 0.
    assert_eq!(c.project_target_slot(Some(" atlas ")), Some(0));

    // Once `ops` has its own open slot, it routes to `ops_rx` without disturbing slot 0.
    let (ops_slot, mut ops_rx) = fork_agent(&mut c, &mut atlas_rx, "ops", true);
    assert!(c.select_silent(0));
    assert_eq!((c.agent_slot(), c.selected), (0, 0));
    assert!(c.project_target_online(Some("ops")));
    assert_eq!(c.project_target_slot(Some("ops")), Some(ops_slot));
    let _ = c.projects_list(Some("ops"));
    assert_eq!(take_one(&mut ops_rx).2, json!({"profile": "ops"}));
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert_eq!((c.agent_slot(), c.selected), (0, 0));

    // `project_slot_epoch` reads a parked slot's epoch and updates after reconnect in place.
    let ops_view = c.tabs.iter().find(|t| t.profile == "ops").unwrap().view_id;
    let ep_before = c.project_slot_epoch(Some("ops"));
    assert_eq!(ep_before.map(|(s, _)| s), Some(ops_slot));
    c.event(Event::Agent {
        slot: ops_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot: ops_slot,
        event: Box::new(Event::Disconnected("drop".into())),
    });
    assert!(c.retry_tab_connection(ops_view));
    c.event(Event::Agent {
        slot: ops_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot: ops_slot,
        event: Box::new(Event::Connected),
    });
    let ep_after = c.project_slot_epoch(Some("ops"));
    assert_ne!(ep_before, ep_after);
    assert_eq!((c.agent_slot(), c.selected), (0, 0));
}

#[test]
fn method_not_found_and_envelope_parsers_handle_edge_cases() {
    for msg in [
        "-32601",
        "Method not found: projects.list",
        "method-not-found",
        "METHOD_NOT_FOUND",
        "Unknown method",
        "no such method",
        "unsupported method",
        "method not supported",
    ] {
        assert!(
            PortalProject::is_rpc_method_not_found(msg),
            "missed {msg:?}"
        );
    }
    for msg in ["", "Project not found", "5062", "duplicate primary_path"] {
        assert!(
            !PortalProject::is_rpc_method_not_found(msg),
            "false positive {msg:?}"
        );
    }

    assert_eq!(PortalProject::parse_active_id(&json!({})), Ok(None));
    assert_eq!(
        PortalProject::parse_active_id(&json!({"active_id": null})),
        Ok(None)
    );
    assert_eq!(
        PortalProject::parse_active_id(&json!({"active_id": "  "})),
        Ok(None)
    );
    assert_eq!(
        PortalProject::parse_active_id(&json!({"active_id": " p_1 "})),
        Ok(Some("p_1".into()))
    );
    assert!(PortalProject::parse_active_id(&json!({"active_id": 123})).is_err());

    let parsed = PortalProject::parse_single_result(
        &json!({
            "project": {
                "id": "p_1",
                "name": "Core",
                "folders": [{"path": "/srv/core", "is_primary": true}]
            }
        }),
        "ops",
    )
    .unwrap();
    assert_eq!(parsed.id, "p_1");
    assert_eq!(parsed.slug, "p_1");
    assert_eq!(parsed.profile.as_deref(), Some("ops"));
    assert_eq!(parsed.folders, Some(vec!["/srv/core".into()]));

    assert!(PortalProject::parse_single_result(&json!({}), "ops").is_err());
    assert!(PortalProject::parse_single_result(&json!({"project": null}), "ops").is_err());
    assert!(PortalProject::parse_single_result(&json!({"project": {"id": " "}}), "ops").is_err());

    assert!(PortalProject::validate_for_cwd_reply(&json!({"cwd": "/srv", "branch": ""})).is_ok());
    assert!(PortalProject::validate_for_cwd_reply(&json!({"branch": "main"})).is_err());
    assert!(PortalProject::validate_discover_repos_reply(&json!({"repos": []})).is_ok());
    assert!(PortalProject::validate_discover_repos_reply(&json!({"repos": "bad"})).is_err());
    assert!(
        PortalProject::validate_record_repos_reply(&json!({"repos": [], "accepted": true})).is_ok()
    );
    assert!(PortalProject::validate_record_repos_reply(&json!({"repos": []})).is_err());
}
