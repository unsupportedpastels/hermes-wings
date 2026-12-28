use super::*;

fn answer() -> Value {
    json!({ "authority_gateway_id": "gw-b", "methods": ["groups.peer.invite"],
        "features": ["peer_renewal_horizon"],
        "room_link": { "enabled": true, "catalog": {
            "protocol_versions": [2], "link_modes": ["direct"], "persistent_process": true,
            "text": true, "attachments": false, "installation_id": "gw-b",
            "catalog_digest": "d1", "execution_policy": { "target_profile": "ada" },
            "endpoint": { "available": true, "url": "https://b.example.test" } } } })
}

fn pin() -> PeerPin {
    let target = json!({ "kind": "peer", "installation_id": "gw-b",
        "capability_digest": "d1", "profile": "ada" });
    let member = json!({ "member_id": "ada", "profile": "ada", "handle": "ada", "target": target });
    PeerPin::of(&serde_json::from_value(member).unwrap()).unwrap()
}

fn refused(change: impl FnOnce(&mut Value)) -> String {
    let mut value = answer();
    change(&mut value);
    match peer_target(&value, "ada") {
        PeerTarget::Refused { reason, .. } => reason,
        ready => panic!("{ready:?}"),
    }
}

#[test]
fn a_gateway_lends_only_what_the_home_will_accept() {
    let ready = peer_target(&answer(), "ada");
    assert_eq!(pin().rank(&ready), 4);
    assert_eq!(
        refused(|v| v["methods"] = json!([])),
        "peer_invite_unsupported"
    );
    assert_eq!(
        refused(|v| v["room_link"] = json!({ "enabled": false, "reason": "api_server_required" })),
        "api_server_required"
    );
    let catalog =
        |key: &'static str, to: Value| refused(move |v| v["room_link"]["catalog"][key] = to);
    assert_eq!(
        catalog("persistent_process", json!(false)),
        "persistent_process_required"
    );
    assert_eq!(catalog("attachments", json!(true)), "text_only_required");
    assert_eq!(
        catalog("endpoint", json!({ "available": false })),
        "endpoint_required"
    );
    assert_eq!(
        catalog("installation_id", json!("gw-c")),
        "room_link_unavailable"
    );
    assert!(matches!(
        peer_target(&answer(), "linus"),
        PeerTarget::Refused { .. }
    ));
}

#[test]
fn the_best_way_to_the_pinned_computer_wins() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut value = answer();
        change(&mut value);
        pin().rank(&peer_target(&value, "ada"))
    };
    assert_eq!(with(&|v| v["features"] = json!([])), 3);
    assert_eq!(
        with(&|v| v["room_link"]["catalog"]["catalog_digest"] = json!("d2")),
        2
    );
    assert_eq!(with(&|v| v["methods"] = json!([])), 1);
    assert_eq!(
        with(&|v| {
            v["authority_gateway_id"] = json!("gw-c");
            v["room_link"]["catalog"]["installation_id"] = json!("gw-c");
        }),
        0
    );
}

#[test]
fn a_grant_is_passed_on_only_from_the_pinned_gateway() {
    let room = RoomAuthority {
        room_id: "r1".into(),
        gateway: "gw-a".into(),
        epoch: 3,
    };
    let ask = invite_params(&room, "ada", &pin(), true);
    assert_eq!(
        (&ask["home_install_id"], &ask["profile"]),
        (&json!("gw-a"), &json!("ada"))
    );
    assert_eq!(ask["status_ttl_seconds"], 2_592_000);
    assert!(invite_params(&room, "ada", &pin(), false)["status_ttl_seconds"].is_null());

    let given = json!({ "grant": "g", "target_profile": "ada",
        "endpoint": { "url": "https://b.example.test" },
        "catalog": answer()["room_link"]["catalog"] });
    let pass = |given: &Value| register_params("default", &room, "ada", &pin(), given);
    let sent = pass(&given).unwrap();
    assert_eq!(
        (&sent["grant"], &sent["profile"]),
        (&json!("g"), &json!("default"))
    );
    assert_eq!(sent["target_url"], "https://b.example.test");
    for (path, to) in [
        ("/endpoint/url", "https://evil.example.test"),
        ("/catalog/installation_id", "gw-c"),
        ("/catalog/catalog_digest", "d2"),
        ("/grant", ""),
    ] {
        let mut other = given.clone();
        *other.pointer_mut(path).unwrap() = json!(to);
        assert_eq!(pass(&other), None, "{path}");
    }
    assert!(registered(
        &json!({ "registered": true, "target_install_id": "gw-b" }),
        &pin()
    ));
    assert!(!registered(
        &json!({ "registered": true, "target_install_id": "gw-c" }),
        &pin()
    ));
}

#[test]
fn a_moved_group_is_not_the_same_group() {
    let room = |epoch: u64, ended: Value| -> CanonicalRoom {
        serde_json::from_value(
            json!({ "room_id": "r1", "name": "Ops", "disbanded_at": ended,
            "authority_gateway_id": "gw-a", "authority_epoch": epoch }),
        )
        .unwrap()
    };
    let here = RoomAuthority::of(&room(3, Value::Null)).unwrap();
    assert_eq!(here.ended(&room(3, Value::Null)), Some(false));
    assert_eq!(here.ended(&room(3, json!(1.0))), Some(true));
    assert_eq!(here.ended(&room(4, Value::Null)), None);
}
