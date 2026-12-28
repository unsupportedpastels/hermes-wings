use serde_json::json;

use super::*;

fn cand(profile: &str) -> GroupMemberCandidate {
    GroupMemberCandidate::local(profile)
}

fn cand_with_handle(profile: &str, handle: &str) -> GroupMemberCandidate {
    GroupMemberCandidate {
        profile: profile.to_owned(),
        handle: Some(handle.to_owned()),
        ..GroupMemberCandidate::default()
    }
}

#[test]
fn roster_enforces_member_count_bounds() {
    for count in [0usize, 1, 7] {
        let items: Vec<_> = (0..count).map(|i| cand(&format!("agent-{i}"))).collect();
        assert_eq!(
            validate_and_build_roster(&items, Some("local")),
            Err(GroupCreateError::GroupSize {
                min: 2,
                max: 6,
                actual: count,
            })
        );
    }
    for count in [2usize, 6] {
        let items: Vec<_> = (0..count).map(|i| cand(&format!("agent-{i}"))).collect();
        let roster = validate_and_build_roster(&items, Some("local")).expect("valid size");
        assert_eq!(roster.len(), count);
        assert_eq!(
            roster[0].target,
            Some(json!({ "kind": "local", "profile": "agent-0" }))
        );
    }
}

#[test]
fn roster_rejects_duplicates_reserved_handles_and_foreign_connections() {
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), cand("ALPHA")], None),
        Err(GroupCreateError::DuplicateProfile("alpha".to_owned()))
    );
    assert_eq!(
        validate_and_build_roster(
            &[
                cand_with_handle("alpha", "@Planner"),
                cand_with_handle("beta", "planner"),
            ],
            None
        ),
        Err(GroupCreateError::DuplicateHandle("planner".to_owned()))
    );
    for reserved in ["@all", "ALL", "@@all", "@everyone", "Everyone"] {
        let want = if reserved.to_ascii_lowercase().contains("all") {
            "all"
        } else {
            "everyone"
        };
        assert_eq!(
            validate_and_build_roster(&[cand("alpha"), cand_with_handle("beta", reserved)], None),
            Err(GroupCreateError::ReservedHandle(want.to_owned()))
        );
    }
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), cand("all")], None),
        Err(GroupCreateError::ReservedHandle("all".to_owned()))
    );
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), cand("   ")], None),
        Err(GroupCreateError::EmptyProfile)
    );
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), cand_with_handle("beta", "@@")], None),
        Err(GroupCreateError::InvalidHandle)
    );
    let foreign = GroupMemberCandidate {
        connection_id: Some("remote-2".to_owned()),
        profile: "beta".to_owned(),
        ..GroupMemberCandidate::default()
    };
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), foreign], Some("local")),
        Err(GroupCreateError::OtherConnection {
            profile: "beta".to_owned(),
        })
    );
}

#[test]
fn roster_normalizes_case_and_default_profile_handle() {
    let items = vec![
        GroupMemberCandidate {
            connection_id: Some("local".to_owned()),
            profile: "default".to_owned(),
            handle: None,
            display_name: Some("  Hermes  ".to_owned()),
            target: None,
        },
        GroupMemberCandidate {
            connection_id: None,
            profile: "  OpsBot ".to_owned(),
            handle: Some("  @Ops-Lead ".to_owned()),
            display_name: Some("   ".to_owned()),
            target: None,
        },
    ];
    let roster = validate_and_build_roster(&items, Some("local")).expect("valid");
    assert_eq!(roster[0].member_id, "default");
    assert_eq!(roster[0].handle, "hermes");
    assert_eq!(roster[0].display_name.as_deref(), Some("Hermes"));
    assert_eq!(roster[1].member_id, "OpsBot");
    assert_eq!(roster[1].profile, "OpsBot");
    assert_eq!(roster[1].handle, "ops-lead");
    assert_eq!(roster[1].display_name, None);
    assert_eq!(default_group_name(&roster), "Hermes, ops-lead");

    // When another member already claims `hermes`, `default` keeps `default`.
    let collision = vec![cand("default"), cand("hermes")];
    let resolved = validate_and_build_roster(&collision, None).expect("resolved");
    assert_eq!(resolved[0].handle, "default");
    assert_eq!(resolved[1].handle, "hermes");
}

#[test]
fn create_request_enforces_name_and_handle_limits_and_fallback() {
    let members = [cand("default"), cand("ops")];
    let ok = GroupCreateRequest::new("room-1", Some("  Research  "), &members, None)
        .expect("valid request");
    assert_eq!(ok.name, "Research");

    let blank =
        GroupCreateRequest::new("room-2", Some("   "), &members, None).expect("fallback name");
    assert_eq!(blank.name, "hermes, ops");

    let too_long = "a".repeat(GROUP_CHAT_NAME_MAX_CHARS + 1);
    assert_eq!(
        GroupCreateRequest::new("room-3", Some(&too_long), &members, None),
        Err(GroupCreateError::NameTooLong {
            max: GROUP_CHAT_NAME_MAX_CHARS,
            actual: GROUP_CHAT_NAME_MAX_CHARS + 1,
        })
    );
    assert_eq!(
        GroupCreateRequest::new(" ", None, &members, None),
        Err(GroupCreateError::EmptyRoomId)
    );
    let long_handle = "h".repeat(GROUP_CHAT_HANDLE_MAX_CHARS + 1);
    assert_eq!(
        validate_and_build_roster(&[cand("a"), cand_with_handle("b", &long_handle)], None),
        Err(GroupCreateError::HandleTooLong {
            max: GROUP_CHAT_HANDLE_MAX_CHARS,
            actual: GROUP_CHAT_HANDLE_MAX_CHARS + 1,
        })
    );
}

#[test]
fn json_rpc_builders_and_parsers_round_trip() {
    let cap_req = build_capabilities_request(1, "default").expect("cap req");
    assert_eq!(cap_req["method"], METHOD_GROUPS_CAPABILITIES);
    assert_eq!(cap_req["params"], json!({ "profile": "default" }));
    let cap_res = parse_capabilities_response(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "driver": true, "methods": ["groups.create", "groups.list_all"] }
    }))
    .expect("cap res");
    assert!(cap_res.driver);
    assert_eq!(cap_res.execution_mode(), GroupExecutionMode::Canonical);
    let legacy = GroupCapabilities {
        driver: false,
        persistent_process: Some(false),
        ..GroupCapabilities::default()
    };
    assert_eq!(legacy.execution_mode(), GroupExecutionMode::Legacy);
    let unavail = GroupCapabilities {
        driver: false,
        persistent_process: Some(false),
        methods: Some(vec![METHOD_GROUPS_CREATE.to_owned()]),
        ..GroupCapabilities::default()
    };
    assert_eq!(unavail.execution_mode(), GroupExecutionMode::Unavailable);

    let list_all_req =
        build_list_all_request(2, "default", GROUP_CHAT_LIST_PAGE_LIMIT, 0).expect("list_all");
    assert_eq!(list_all_req["method"], METHOD_GROUPS_LIST_ALL);
    assert_eq!(
        list_all_req["params"],
        json!({ "profile": "default", "limit": 100, "offset": 0 })
    );
    let list_req = build_list_request(3, "default", 50, 10).expect("list");
    assert_eq!(list_req["method"], METHOD_GROUPS_LIST);
    assert!(build_list_params("default", 0, 0).is_err());

    let page = parse_list_response(
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "rooms": [{
                    "room_id": "r-1",
                    "name": "Triage",
                    "profile": "default",
                    "updated_at": 1700000000.5,
                    "members": [
                        { "member_id": "default", "profile": "default", "handle": "hermes" },
                        { "member_id": "ops", "profile": "ops", "handle": "ops" }
                    ]
                }],
                "next_offset": 100,
                "unread_profiles": ["away"]
            }
        }),
        Some(0),
    )
    .expect("page");
    assert_eq!(page.rooms.len(), 1);
    assert_eq!(page.next_offset, Some(100));
    assert_eq!(page.unread_profiles, Some(vec!["away".to_owned()]));
    assert!(
        parse_list_result(&json!({ "rooms": [], "next_offset": 10 }), Some(10)).is_err(),
        "non-advancing offset must fail"
    );

    let uuid = new_group_uuid();
    let create_req_data =
        GroupCreateRequest::new(&uuid, Some("Triage"), &[cand("default"), cand("ops")], None)
            .expect("create");
    let create_frame = build_create_request(4, "default", &create_req_data).expect("frame");
    assert_eq!(create_frame["method"], METHOD_GROUPS_CREATE);
    assert_eq!(create_frame["params"]["room_id"], uuid);
    let created = parse_create_response(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "result": {
            "room": {
                "room_id": create_req_data.room_id,
                "name": "Triage",
                "members": create_req_data.members,
                "revision": 1
            }
        }
    }))
    .expect("created");
    assert_eq!(created.room_id, uuid);
    assert_eq!(created.members.len(), 2);
    assert!(parse_create_result(&json!({})).is_err());

    let disband_frame = build_disband_request(5, "default", &uuid, "cancel-1").expect("frame");
    assert_eq!(disband_frame["method"], METHOD_GROUPS_DISBAND);
    let disbanded = parse_disband_response(&json!({
        "jsonrpc": "2.0",
        "id": 5,
        "result": { "tombstone": { "room_id": uuid, "disbanded_at": 1700000099.0 } }
    }))
    .expect("disband");
    assert!(disbanded.confirms_room(&uuid));
    assert!(!disbanded.confirms_room("other-room"));

    let err_env = json!({
        "jsonrpc": "2.0",
        "id": 6,
        "error": { "code": 4001, "message": "refused", "data": { "detail": "bad" } }
    });
    assert_eq!(
        unwrap_rpc_result(&err_env),
        Err(GroupRpcError::RpcError {
            code: Some(4001),
            message: "refused".to_owned(),
            data: Some(json!({ "detail": "bad" })),
        })
    );
    assert!(
        unwrap_rpc_result(&json!({ "jsonrpc": "1.0", "id": 6, "result": {} })).is_err(),
        "wrong jsonrpc version must fail"
    );
}

#[test]
fn canonical_key_encoding_and_room_ordering_match_desktop() {
    assert_eq!(
        canonical_group_key("remote/a:b", "ops team", "r:1"),
        "canonical:remote%2Fa%3Ab:ops%20team:r:1"
    );
    assert_eq!(
        compare_room_order(Some(20.0), "b", Some(10.0), "a"),
        Ordering::Less
    );
    assert_eq!(
        compare_room_order(Some(20.0), "a", Some(20.0), "b"),
        Ordering::Less
    );
    assert_eq!(
        compare_room_order(None, "a", Some(0.0), "b"),
        Ordering::Less
    );
}

#[test]
fn roster_strips_repeated_at_and_whitespace_including_fallback_profiles() {
    for reserved in [
        "@ @all",
        "  @  @all  ",
        "@@everyone",
        "@ @everyone",
        "@\u{00a0}@all",
    ] {
        let want = if reserved.to_ascii_lowercase().contains("all") {
            "all"
        } else {
            "everyone"
        };
        assert_eq!(
            validate_and_build_roster(&[cand("alpha"), cand_with_handle("beta", reserved)], None),
            Err(GroupCreateError::ReservedHandle(want.to_owned())),
            "explicit handle {reserved:?}"
        );
        assert_eq!(
            validate_and_build_roster(&[cand("alpha"), cand(reserved)], None),
            Err(GroupCreateError::ReservedHandle(want.to_owned())),
            "fallback profile {reserved:?}"
        );
    }
    assert_eq!(
        validate_and_build_roster(&[cand("alpha"), cand("@all")], None),
        Err(GroupCreateError::ReservedHandle("all".to_owned()))
    );
    assert_eq!(
        validate_and_build_roster(&[cand("@Alice"), cand("alice")], None),
        Err(GroupCreateError::DuplicateHandle("alice".to_owned()))
    );
    assert_eq!(
        validate_and_build_roster(
            &[
                cand_with_handle("alpha", "@ @foo"),
                cand_with_handle("beta", "@foo"),
            ],
            None
        ),
        Err(GroupCreateError::DuplicateHandle("foo".to_owned()))
    );
    for empty_handle in ["@ @", "  @ @  ", "@@@"] {
        assert_eq!(
            validate_and_build_roster(
                &[cand("alpha"), cand_with_handle("beta", empty_handle)],
                None
            ),
            Err(GroupCreateError::InvalidHandle)
        );
        assert_eq!(
            validate_and_build_roster(&[cand("alpha"), cand(empty_handle)], None),
            Err(GroupCreateError::InvalidHandle)
        );
    }
    let resolved =
        validate_and_build_roster(&[cand("default"), cand("@ @Hermes")], None).expect("resolved");
    assert_eq!(resolved[0].handle, "default");
    assert_eq!(resolved[1].handle, "hermes");
    assert_eq!(resolved[1].profile, "@ @Hermes");

    // Blank space-only explicit handle still falls back to normalized profile.
    let fb = validate_and_build_roster(&[cand("alpha"), cand_with_handle("@Beta", "   ")], None)
        .expect("fallback");
    assert_eq!(fb[1].handle, "beta");
}

#[test]
fn group_validation_and_rpc_builders_reject_control_characters() {
    let valid_members = [cand("alpha"), cand("beta")];
    for ctrl in ['\0', '\n', '\r', '\x1b'] {
        let bad = format!("x{ctrl}y");
        let trailing = format!("x{ctrl}");
        for sample in [&bad, &trailing] {
            assert_eq!(
                GroupCreateRequest::new(sample, Some("Ok"), &valid_members, None),
                Err(GroupCreateError::ControlChar("room_id"))
            );
            assert_eq!(
                GroupCreateRequest::new("room-1", Some(sample), &valid_members, None),
                Err(GroupCreateError::ControlChar("name"))
            );
            assert_eq!(
                validate_and_build_roster(&[cand("alpha"), cand(sample)], None),
                Err(GroupCreateError::ControlChar("profile"))
            );
            assert_eq!(
                validate_and_build_roster(&[cand("alpha"), cand_with_handle("beta", sample)], None),
                Err(GroupCreateError::ControlChar("handle"))
            );
            let bad_display = GroupMemberCandidate {
                display_name: Some(sample.clone()),
                ..cand("beta")
            };
            assert_eq!(
                validate_and_build_roster(&[cand("alpha"), bad_display], None),
                Err(GroupCreateError::ControlChar("display_name"))
            );
            assert_eq!(
                build_capabilities_params(sample),
                Err(GroupRpcError::InvalidParam("profile"))
            );
            assert_eq!(
                build_list_params(sample, 10, 0),
                Err(GroupRpcError::InvalidParam("profile"))
            );
            assert_eq!(
                build_disband_params("default", sample, "c-1"),
                Err(GroupRpcError::InvalidParam("room_id"))
            );
            assert_eq!(
                build_disband_params("default", "r-1", sample),
                Err(GroupRpcError::InvalidParam("cancel_id"))
            );
            let raw_req = GroupCreateRequest {
                room_id: sample.clone(),
                name: "Ok".to_owned(),
                members: Vec::new(),
            };
            assert_eq!(
                build_create_params("default", &raw_req),
                Err(GroupRpcError::InvalidParam("room_id"))
            );
            let bad_name_req = GroupCreateRequest {
                room_id: "r-1".to_owned(),
                name: sample.clone(),
                members: Vec::new(),
            };
            assert_eq!(
                build_create_params("default", &bad_name_req),
                Err(GroupRpcError::InvalidParam("name"))
            );
            assert!(
                parse_create_result(&json!({
                    "room": { "room_id": sample, "name": "Ok", "members": [] }
                }))
                .is_err()
            );
        }
        assert_eq!(
            validate_and_build_roster(
                &[
                    cand("alpha"),
                    cand_with_handle("beta", &format!("@all{ctrl}"))
                ],
                None
            ),
            Err(GroupCreateError::ControlChar("handle"))
        );
    }
    let raw_member = CanonicalRoomMember {
        member_id: "a".to_owned(),
        profile: "a".to_owned(),
        handle: "a".to_owned(),
        display_name: Some("bad\nname".to_owned()),
        target: None,
    };
    assert_eq!(
        normalize_group_name(None, &[raw_member]),
        Err(GroupCreateError::ControlChar("name"))
    );
    assert!(
        GroupCreateError::ControlChar("room_id")
            .to_string()
            .contains("control characters")
    );
}

#[test]
fn an_agent_of_another_computer_is_named_by_its_handle() {
    let target = json!({ "kind": "peer", "installation_id": "gw-b", "profile": "alpha" });
    let there = GroupMemberCandidate {
        connection_id: Some("b".to_owned()),
        target: Some(target.clone()),
        ..cand_with_handle("alpha", "alpha-studio")
    };
    // The same agent name on two computers is two members.
    let roster = validate_and_build_roster(&[cand("alpha"), there.clone()], Some("local")).unwrap();
    assert_eq!(
        (roster[1].member_id.as_str(), roster[1].profile.as_str()),
        ("alpha-studio", "alpha")
    );
    assert_eq!(roster[1].target.as_ref(), Some(&target));
    // Its handle is its id, so it cannot be the name of an agent here.
    let clash = GroupMemberCandidate {
        handle: Some("beta".to_owned()),
        ..there
    };
    assert!(validate_and_build_roster(&[cand("beta"), clash], Some("local")).is_err());
}
