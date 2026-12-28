use super::*;
use crate::api::{Command, Event};
use crate::core::mail::{Tray, TrayItemId};
use crate::core::mentions::RosterAgent;
use crate::fleet_roster::{
    FleetAgentEntry, RosterProfileInput, RosterSourceInput, build_fleet_roster,
};
use crate::http_proxy::{
    MAX_PROXY_BODY_BYTES, MAX_TRANSFER_PROXY_BODY_BYTES, max_request_body_bytes,
};
use crate::sidebar_model::{PROJECTS_SET_AGENTS_METHOD, PortalProject, ProjectsSetAgentsParams};
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn online_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.pending.clear();
    (c, rx)
}

fn drain_rpcs(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(Command::Rpc { id, method, params }) = rx.try_recv() {
        out.push((id, method, params));
    }
    out
}

#[test]
fn portal_project_agents_serde_defaults_and_round_trip() {
    let missing: PortalProject =
        serde_json::from_value(json!({"id": "p1", "name": "Alpha"})).unwrap();
    assert_eq!(missing.agents, None);
    let encoded_missing = serde_json::to_value(&missing).unwrap();
    assert!(encoded_missing.get("agents").is_none());

    let null_agents: PortalProject =
        serde_json::from_value(json!({"id": "p2", "agents": null})).unwrap();
    assert_eq!(null_agents.agents, None);

    let shared: PortalProject =
        serde_json::from_value(json!({"id": "p3", "agents": ["default", "ops"]})).unwrap();
    assert_eq!(shared.agents, Some(vec!["default".into(), "ops".into()]));
    let round_trip: PortalProject =
        serde_json::from_value(serde_json::to_value(&shared).unwrap()).unwrap();
    assert_eq!(
        round_trip.agents,
        Some(vec!["default".into(), "ops".into()])
    );
}

#[test]
fn projects_set_agents_rpc_shape_and_validation() {
    assert_eq!(PROJECTS_SET_AGENTS_METHOD, "projects.set_agents");
    let params = ProjectsSetAgentsParams {
        profile: None,
        id: "p_shared".into(),
        agents: vec!["default".into(), "ops".into()],
    };
    let encoded = serde_json::to_value(&params).unwrap();
    assert_eq!(
        encoded,
        json!({"id": "p_shared", "agents": ["default", "ops"]})
    );
    let decoded: ProjectsSetAgentsParams = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, params);

    let (mut c, mut rx) = online_client();
    let _rx_ok = c.projects_set_agents(
        Some("default"),
        "p_shared",
        &["default".into(), "ops".into()],
    );
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "projects.set_agents");
    assert_eq!(
        rpcs[0].2,
        json!({"profile": "default", "id": "p_shared", "agents": ["default", "ops"]})
    );

    let _rx_noprof = c.projects_set_agents(None, "p_shared", &["ops".into()]);
    let rpcs2 = drain_rpcs(&mut rx);
    assert_eq!(rpcs2[0].2, json!({"id": "p_shared", "agents": ["ops"]}));

    assert!(
        c.projects_set_agents(None, "   ", &["default".into()])
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(
        c.projects_set_agents(None, "p1", &[])
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(
        c.projects_set_agents(None, "p1", &["default".into(), " ".into()])
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(drain_rpcs(&mut rx).is_empty());

    let (tx_off, _rx_off) = mpsc::unbounded_channel();
    let mut off = Client::new(tx_off);
    assert!(
        off.projects_set_agents(None, "p1", &["default".into()])
            .try_recv()
            .unwrap()
            .is_err()
    );
}

#[test]
fn portal_accent_custom_hex_validation_and_preset_compat() {
    assert_eq!(PortalAccent::ALL.len(), 8);
    for accent in PortalAccent::ALL {
        assert!(!accent.is_custom());
        assert_eq!(accent.custom_rgb(), None);
        let s = serde_json::to_string(&accent).unwrap();
        assert_eq!(serde_json::from_str::<PortalAccent>(&s).unwrap(), accent);
    }

    let lower: PortalAccent = serde_json::from_str("\"#5e6ad2\"").unwrap();
    assert_eq!(lower, PortalAccent::Custom([0x5e, 0x6a, 0xd2]));
    assert!(lower.is_custom());
    assert_eq!(lower.slug(), "custom");
    assert_eq!(lower.label(), "Custom");
    assert_eq!(lower.custom_rgb(), Some([0x5e, 0x6a, 0xd2]));
    assert_eq!(serde_json::to_string(&lower).unwrap(), "\"#5e6ad2\"");

    let upper: PortalAccent = serde_json::from_str("\"#FF00aA\"").unwrap();
    assert_eq!(upper, PortalAccent::Custom([0xff, 0x00, 0xaa]));
    assert_eq!(serde_json::to_string(&upper).unwrap(), "\"#ff00aa\"");
    assert!(is_custom_accent_hex("#000000"));
    assert!(is_custom_accent_hex("#aBcDeF"));

    for bad in [
        "",
        "#abc",
        "#12345",
        "#1234567",
        "#12345678",
        "5e6ad2",
        "#gggggg",
        "#12345g",
        "#１２３４５６",
        " #5e6ad2",
        "#5e6ad2 ",
        "#5e6ad2\n",
        "Blue",
        "BLUE",
        "custom",
        "custom:#5e6ad2",
        "chartreuse",
        "rgb(0,0,0)",
    ] {
        assert!(!is_custom_accent_hex(bad), "expected hex reject: {bad:?}");
        assert_eq!(
            PortalAccent::parse(bad),
            None,
            "expected parse reject: {bad:?}"
        );
        let res = serde_json::from_value::<PortalAccent>(json!(bad));
        assert!(res.is_err(), "expected serde reject: {bad:?}");
    }
    assert!(serde_json::from_value::<PortalAccent>(json!(123456)).is_err());
    assert!(serde_json::from_value::<PortalAccent>(Value::Null).is_err());
}

#[test]
fn reply_to_serde_parse_and_snapshot_hydration() {
    let minimal: ReplyTo =
        serde_json::from_value(json!({"author": "assistant", "excerpt": "hello"})).unwrap();
    assert_eq!(minimal.message_id, None);
    assert_eq!(minimal.row_id, None);
    let enc = serde_json::to_value(&minimal).unwrap();
    assert_eq!(enc, json!({"author": "assistant", "excerpt": "hello"}));

    let full = ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "quote".into(),
        message_id: Some("m-1".into()),
        row_id: Some(42),
    };
    let rt: ReplyTo = serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
    assert_eq!(rt, full);

    assert_eq!(
        ReplyTo::parse(&json!({"author": "assistant", "excerpt": " hi ", "row_id": 7})),
        Some(ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "hi".into(),
            message_id: None,
            row_id: Some(7),
        })
    );
    for bad in [
        json!({}),
        json!({"author": "tool", "excerpt": "x", "row_id": 1}),
        json!({"author": "user", "excerpt": "   ", "row_id": 1}),
        json!({"author": "user", "excerpt": "x"}),
        json!({"author": "user", "excerpt": "x", "message_id": ""}),
        json!({"author": "user", "excerpt": "x", "row_id": -1}),
    ] {
        assert_eq!(ReplyTo::parse(&bad), None, "{bad}");
    }

    let snap = Chat::snapshot(&json!({
        "session_id": "s1",
        "messages": [
            {
                "role": "user",
                "content": "replying",
                "display_metadata": "{\"reply_to\":{\"author\":\"assistant\",\"excerpt\":\"prev\",\"message_id\":\"m1\",\"row_id\":3}}"
            },
            {
                "role": "assistant",
                "content": "ignored quote",
                "display_metadata": {"reply_to": {"author": "user", "excerpt": "x", "row_id": 1}}
            }
        ]
    }));
    assert_eq!(
        snap.rows[0].reply_to,
        Some(ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "prev".into(),
            message_id: Some("m1".into()),
            row_id: Some(3),
        })
    );
    assert_eq!(snap.rows[1].reply_to, None);
}

#[test]
fn display_name_from_machine_defaults_and_remote_suppression() {
    let row = RosterAgent::from_profile_row(&json!({
        "name": "default",
        "display_name": "Spark",
        "display_name_from_machine": true
    }))
    .unwrap();
    assert!(row.display_name_from_machine);
    assert_eq!(row.explicit_display_name(true), "");
    assert_eq!(row.explicit_display_name(false), "Spark");

    let missing_flag = RosterAgent::from_profile_row(&json!({"name": "ops"})).unwrap();
    assert!(!missing_flag.display_name_from_machine);

    let input: RosterProfileInput = serde_json::from_value(json!({
        "profile": "default",
        "target_profile": null,
        "display_name": "Spark",
        "title": null,
        "has_avatar": false,
        "color": null,
        "shape": null,
        "image_kind": null
    }))
    .unwrap();
    assert!(!input.display_name_from_machine);
    assert!(
        serde_json::to_value(&input)
            .unwrap()
            .get("display_name_from_machine")
            .is_none()
    );

    let mut remote_prof = RosterProfileInput::from_profile("default");
    remote_prof.display_name = Some("Spark".into());
    remote_prof.display_name_from_machine = true;
    let mut local_prof = RosterProfileInput::from_profile("default");
    local_prof.display_name = Some("Mac".into());
    local_prof.display_name_from_machine = true;

    let roster = build_fleet_roster(
        &[
            RosterSourceInput {
                connection_id: "local".into(),
                connection_kind: "local".into(),
                connection_label: "This device".into(),
                reachable: true,
                profiles: vec![local_prof],
                ..Default::default()
            },
            RosterSourceInput {
                connection_id: "c-1".into(),
                connection_kind: "remote".into(),
                connection_label: "Prod".into(),
                reachable: true,
                profiles: vec![remote_prof],
                ..Default::default()
            },
        ],
        "local",
    );
    let local_entry = &roster.agents[0];
    let remote_entry = &roster.agents[1];
    assert_eq!(local_entry.explicit_display_name(), Some("Mac"));
    assert_eq!(remote_entry.explicit_display_name(), None);
    let remote_json = remote_entry.to_desktop_json();
    assert!(remote_json.get("profileMetadata").is_none());
    let local_json = local_entry.to_desktop_json();
    assert!(local_json.get("profileMetadata").is_none());

    let mut with_title = remote_entry.clone();
    with_title.title = Some("Ops".into());
    assert_eq!(
        with_title.to_desktop_json()["profileMetadata"],
        json!({"title": "Ops"})
    );

    let mut explicit_entry = remote_entry.clone();
    explicit_entry.display_name = Some("Atlas".into());
    explicit_entry.display_name_from_machine = false;
    assert_eq!(
        explicit_entry.to_desktop_json()["profileMetadata"],
        json!({"display_name": "Atlas"})
    );

    let rt: FleetAgentEntry =
        serde_json::from_value(serde_json::to_value(remote_entry).unwrap()).unwrap();
    assert!(rt.display_name_from_machine);
}

#[test]
fn slash_stop_emits_hold_queue_false_without_parking_queue() {
    let (mut c, mut rx) = online_client();
    c.chat.id = "s1".into();
    c.chat.busy = true;
    c.chat.generation = 2;
    c.chat.hold_supported = true;
    c.queue.entries.push(queue::QueuedPrompt {
        id: "q1".into(),
        text: "next".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });

    assert!(c.execute_slash("/stop".into()));
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs[0].1, "session.interrupt");
    assert_eq!(rpcs[0].2["hold_queue"], json!(false));
    assert!(!c.queue.parked);

    c.pending.clear();
    c.chat.hold_supported = false;
    assert!(c.execute_slash("/stop".into()));
    let rpcs_unsup = drain_rpcs(&mut rx);
    assert_eq!(rpcs_unsup[0].1, "session.interrupt");
    assert!(rpcs_unsup[0].2.get("hold_queue").is_none());
    assert!(!c.queue.parked);
}

#[test]
fn client_activity_params_validation_and_connection_local_rpc() {
    let minimal = ClientActivityParams {
        sessions: vec!["s1".into()],
        idle_seconds: 0.5,
        basis: ClientActivityBasis::Page,
        can_alert: None,
        away: false,
    };
    let enc = serde_json::to_value(&minimal).unwrap();
    assert_eq!(
        enc,
        json!({"sessions": ["s1"], "idle_seconds": 0.5, "basis": "page"})
    );
    assert_eq!(
        serde_json::from_value::<ClientActivityParams>(enc).unwrap(),
        minimal
    );

    let full = ClientActivityParams {
        sessions: vec![],
        idle_seconds: 12.0,
        basis: ClientActivityBasis::System,
        can_alert: Some(false),
        away: true,
    };
    let enc_full = serde_json::to_value(&full).unwrap();
    assert_eq!(
        enc_full,
        json!({"sessions": [], "idle_seconds": 12.0, "basis": "system", "can_alert": false, "away": true})
    );

    let (mut c, mut rx) = online_client();
    let _r = c.report_client_activity(&full);
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, CLIENT_ACTIVITY_METHOD);
    assert!(rpcs[0].2.get("profile").is_none());
    assert_eq!(rpcs[0].2, enc_full);

    let too_many = ClientActivityParams {
        sessions: (0..17).map(|i| format!("s{i}")).collect(),
        ..minimal.clone()
    };
    let empty_id = ClientActivityParams {
        sessions: vec!["".into()],
        ..minimal.clone()
    };
    let long_id = ClientActivityParams {
        sessions: vec!["a".repeat(257)],
        ..minimal.clone()
    };
    let neg_idle = ClientActivityParams {
        idle_seconds: -1.0,
        ..minimal.clone()
    };
    let nan_idle = ClientActivityParams {
        idle_seconds: f64::NAN,
        ..minimal
    };
    for bad in [too_many, empty_id, long_id, neg_idle, nan_idle] {
        assert!(c.report_client_activity(&bad).try_recv().unwrap().is_err());
    }
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[test]
fn tray_includes_free_tier_notice_and_mobile_app_in_upstream_order() {
    let slugs: Vec<&str> = TrayItemId::ALL.iter().map(|id| id.slug()).collect();
    assert_eq!(
        slugs,
        [
            "sign-up",
            "routine-result",
            "app-update",
            "backend-update-wait",
            "usage-stats",
            "free-tier-notice",
            "new-version",
            "rename-splash",
            "first-time-splash",
            "check-in",
            "mobile-app",
        ]
    );
    assert!(TrayItemId::MobileApp.keep_while_absent());
    assert!(!TrayItemId::FreeTierNotice.keep_while_absent());

    let mut tray = Tray::default();
    tray.sources.free_tier_notice_id = Some("".into());
    assert!(tray.items().is_empty());

    tray.sources.free_tier_notice_id = Some("trial-1".into());
    tray.sources.mobile_app_notice = true;
    tray.open();
    assert_eq!(
        tray.items()
            .iter()
            .map(|e| (e.id, e.news.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (TrayItemId::FreeTierNotice, "trial-1"),
            (TrayItemId::MobileApp, "v1")
        ]
    );
    tray.clear_item(TrayItemId::FreeTierNotice);
    assert!(
        tray.items()
            .iter()
            .all(|e| e.id != TrayItemId::FreeTierNotice)
    );
    tray.sources.free_tier_notice_id = Some("trial-2".into());
    assert!(
        tray.items()
            .iter()
            .any(|e| e.id == TrayItemId::FreeTierNotice && e.news == "trial-2")
    );

    tray.clear_item(TrayItemId::MobileApp);
    tray.sources.mobile_app_notice = false;
    tray.open();
    tray.sources.mobile_app_notice = true;
    assert!(tray.items().iter().all(|e| e.id != TrayItemId::MobileApp));
}

#[test]
fn http_proxy_request_body_cap_allows_8_mib_only_for_transfer_routes() {
    assert_eq!(MAX_PROXY_BODY_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_TRANSFER_PROXY_BODY_BYTES, 8 * 1024 * 1024);
    for ok in [
        "/api/ops/transfer/chunk",
        "/api/ops/transfer/pack",
        "/api/ops/transfer/profiles/undo",
    ] {
        assert_eq!(max_request_body_bytes(ok), 8 * 1024 * 1024, "{ok}");
    }
    for def in [
        "/api/other",
        "/api/ops/transfer",
        "/api/ops/transfer/",
        "/api/ops/transfer-evil",
        "/api/ops/transfer/../other",
        "/api/ops/transfer/%2e%2e/other",
        "/api/ops/transfer/%2fchunk",
        "/api/ops/transfer/./chunk",
    ] {
        assert_eq!(max_request_body_bytes(def), 4 * 1024 * 1024, "{def}");
    }
}
