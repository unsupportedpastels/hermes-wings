//! Deterministic unit tests for `groups.members.update` protocol helpers.

use serde_json::json;

use super::{
    EVENT_ROOM_MEMBERS_CHANGED, GroupMembersUpdateRequest, LiveAgentInfo,
    METHOD_GROUPS_MEMBERS_UPDATE, MemberEditorCandidate, MemberUpdateErrorKind,
    build_member_candidates, build_members_update_params, build_members_update_request,
    classify_member_update_error, classify_member_update_rpc_error, is_peer_member,
    member_update_intent_key, parse_members_changed_event, parse_members_update_response,
    parse_members_update_result, roster_equals, validate_member_roster,
};
use crate::groups::{
    CanonicalRoom, CanonicalRoomMember, GroupCreateError, GroupMemberCandidate, GroupRpcError,
};
use crate::groups_room::CanonicalRoomEvent;

fn member(id: &str, handle: &str) -> CanonicalRoomMember {
    CanonicalRoomMember {
        member_id: id.into(),
        profile: id.into(),
        handle: handle.into(),
        display_name: Some(id.to_uppercase()),
        target: Some(json!({ "kind": "local", "profile": id })),
    }
}

#[test]
fn request_from_candidates_reuses_roster_validation() {
    let cands = vec![
        GroupMemberCandidate::local("default"),
        GroupMemberCandidate::local("reviewer"),
    ];
    let req = GroupMembersUpdateRequest::from_candidates("room-1", "ev-1", 3, &cands, Some("c1"))
        .unwrap();
    assert_eq!(req.expected_revision, 3);
    assert_eq!(req.members.len(), 2);
    assert_eq!(req.members[0].handle, "hermes");

    let params = build_members_update_params(None, &req).unwrap();
    assert!(params.get("profile").is_none());
    assert_eq!(params["room_id"], "room-1");
    assert_eq!(params["event_id"], "ev-1");
    assert_eq!(params["expected_revision"], 3);
    assert_eq!(params.as_object().unwrap().len(), 4);

    let frame = build_members_update_request(4, Some("default"), &req).unwrap();
    assert_eq!(frame["method"], METHOD_GROUPS_MEMBERS_UPDATE);
    assert_eq!(frame["params"]["profile"], "default");
    assert_eq!(frame["params"].as_object().unwrap().len(), 5);
}

#[test]
fn validates_bounds_duplicates_reserved_handles_and_event_id_cap() {
    let one = vec![member("alpha", "alpha")];
    assert!(matches!(
        validate_member_roster(&one),
        Err(GroupCreateError::GroupSize {
            min: 2,
            max: 6,
            actual: 1
        })
    ));

    let seven: Vec<_> = (0..7)
        .map(|i| member(&format!("m{i}"), &format!("m{i}")))
        .collect();
    assert!(matches!(
        validate_member_roster(&seven),
        Err(GroupCreateError::GroupSize {
            min: 2,
            max: 6,
            actual: 7
        })
    ));

    let dup_id = vec![member("alpha", "a1"), member("ALPHA", "a2")];
    assert!(matches!(
        validate_member_roster(&dup_id),
        Err(GroupCreateError::DuplicateProfile(_))
    ));

    let dup_handle = vec![member("alpha", "Same"), member("beta", "same")];
    assert!(matches!(
        validate_member_roster(&dup_handle),
        Err(GroupCreateError::DuplicateHandle(_))
    ));

    let reserved = vec![member("alpha", "all"), member("beta", "beta")];
    assert!(matches!(
        validate_member_roster(&reserved),
        Err(GroupCreateError::ReservedHandle(_))
    ));
    let reserved_upper = vec![member("alpha", "Everyone"), member("beta", "beta")];
    assert!(matches!(
        validate_member_roster(&reserved_upper),
        Err(GroupCreateError::ReservedHandle(_))
    ));

    let too_long_ev = "e".repeat(121);
    let pair = vec![member("alpha", "alpha"), member("beta", "beta")];
    assert!(GroupMembersUpdateRequest::new("room-1", &too_long_ev, 1, &pair).is_err());

    let ok_ev = "e".repeat(120);
    assert!(GroupMembersUpdateRequest::new("room-1", &ok_ev, 1, &pair).is_ok());

    // Foreign connection rejected by from_candidates
    let foreign = vec![
        GroupMemberCandidate {
            connection_id: Some("other".into()),
            ..GroupMemberCandidate::local("alpha")
        },
        GroupMemberCandidate::local("beta"),
    ];
    assert!(matches!(
        GroupMembersUpdateRequest::from_candidates("room-1", "ev-1", 0, &foreign, Some("local")),
        Err(GroupCreateError::OtherConnection { .. })
    ));
}

#[test]
fn preserves_peer_seat_descriptors_and_intent_key_tracks_payload() {
    let peer = CanonicalRoomMember {
        member_id: "peer-1".into(),
        profile: "remote".into(),
        handle: "remote".into(),
        display_name: Some("Remote".into()),
        target: Some(json!({ "kind": "peer", "profile": "remote", "gateway": "gw-2" })),
    };
    let local = member("alpha", "alpha");
    let roster = vec![peer.clone(), local.clone()];
    let req = GroupMembersUpdateRequest::new("room-1", "ev-2", 5, &roster).unwrap();
    assert_eq!(req.members[0].target, peer.target);

    let k1 = member_update_intent_key("room-1", 5, &roster);
    let k2 = member_update_intent_key("room-1", 5, &roster);
    let k_rev = member_update_intent_key("room-1", 6, &roster);
    let k_order = member_update_intent_key("room-1", 5, &[local.clone(), peer.clone()]);
    assert_eq!(k1, k2);
    assert_ne!(k1, k_rev);
    assert_ne!(k1, k_order);
    assert!(roster_equals(&roster, &[peer.clone(), local.clone()]));
    assert!(!roster_equals(&roster, &[local, peer]));
}

#[test]
fn parses_response_classifies_errors_and_diffs_members_changed() {
    let res = json!({
        "room": {
            "room_id": "room-1",
            "name": "Ops",
            "revision": 4,
            "members": [
                { "member_id": "alpha", "profile": "alpha", "handle": "alpha" },
                { "member_id": "gamma", "profile": "gamma", "handle": "gamma" }
            ]
        }
    });
    let room = parse_members_update_result(&res).unwrap();
    assert_eq!(room.revision, Some(4));
    assert_eq!(room.members.len(), 2);
    let env = json!({ "jsonrpc": "2.0", "id": 9, "result": res });
    assert_eq!(
        parse_members_update_response(&env).unwrap().room_id,
        "room-1"
    );

    let bad = json!({ "room": { "room_id": "   ", "name": "Ops", "members": [] } });
    assert!(parse_members_update_result(&bad).is_err());

    assert_eq!(
        classify_member_update_error("refused: runtime_coordination_required"),
        MemberUpdateErrorKind::RuntimeCoordinationRequired
    );
    assert_eq!(
        classify_member_update_error("ROOM_MEMBERSHIP_BUSY"),
        MemberUpdateErrorKind::RoomMembershipBusy
    );
    assert_eq!(
        classify_member_update_error("revision_conflict expected 2"),
        MemberUpdateErrorKind::RevisionConflict
    );
    assert_eq!(
        classify_member_update_error("permission_denied"),
        MemberUpdateErrorKind::PermissionDenied
    );
    let structured = GroupRpcError::RpcError {
        code: Some(-32000),
        message: "failed".into(),
        data: Some(json!({ "reason": "room_membership_busy" })),
    };
    assert_eq!(
        classify_member_update_rpc_error(&structured),
        MemberUpdateErrorKind::RoomMembershipBusy
    );

    let ev: CanonicalRoomEvent = serde_json::from_value(json!({
        "seq": 10,
        "kind": EVENT_ROOM_MEMBERS_CHANGED,
        "payload": {
            "previous_members": [
                { "member_id": "alpha", "profile": "alpha", "handle": "alpha" },
                { "member_id": "beta", "profile": "beta", "handle": "beta" }
            ],
            "members": [
                { "member_id": "alpha", "profile": "alpha", "handle": "alpha" },
                { "member_id": "gamma", "profile": "gamma", "handle": "gamma" }
            ]
        }
    }))
    .unwrap();
    let diff = parse_members_changed_event(&ev).unwrap();
    assert_eq!(diff.removed.len(), 1);
    assert_eq!(diff.removed[0].member_id, "beta");
    assert_eq!(diff.added.len(), 1);
    assert_eq!(diff.added[0].member_id, "gamma");
}

#[test]
fn build_member_candidates_preserves_seats_flags_conflicts_and_unavailable() {
    let mut room = CanonicalRoom {
        room_id: "r1".into(),
        name: "Ops".into(),
        revision: Some(2),
        members: vec![
            member("alpha", "alpha"),
            CanonicalRoomMember {
                member_id: "peer-1".into(),
                profile: "remote".into(),
                handle: "dup".into(),
                display_name: Some("Remote".into()),
                target: Some(json!({ "kind": "peer", "profile": "remote" })),
            },
        ],
        ..Default::default()
    };
    let agents = [
        LiveAgentInfo {
            profile: "alpha",
            display_name: "Alpha Live",
        },
        LiveAgentInfo {
            profile: "default",
            display_name: "Hermes",
        },
        LiveAgentInfo {
            profile: "dup",
            display_name: "Dup Bot",
        },
        LiveAgentInfo {
            profile: "unseated",
            display_name: "Not Seatable",
        },
    ];
    let seatable = vec!["alpha".into(), "default".into(), "dup".into()];
    let mut picked = std::collections::HashMap::new();
    picked.insert(
        "gone".into(),
        MemberEditorCandidate {
            member: member("gone", "gone"),
            label: "Gone".into(),
            remote: false,
            conflict: false,
            unavailable: false,
        },
    );
    let selected = vec!["alpha".into(), "peer-1".into(), "gone".into()];
    let cands = build_member_candidates(&room, &agents, Some(&seatable), &picked, &selected);
    let ids: Vec<&str> = cands.iter().map(|c| c.member.member_id.as_str()).collect();
    assert_eq!(ids, vec!["alpha", "peer-1", "default", "gone", "dup"]);
    assert_eq!(cands[0].label, "Alpha Live");
    assert!(cands[1].remote && is_peer_member(&cands[1].member));
    assert_eq!(cands[2].member.handle, "hermes");
    assert!(cands[3].unavailable);
    assert!(cands[4].conflict);
    room.members.clear();
    assert!(build_member_candidates(&room, &agents, None, &picked, &[]).is_empty());
}

#[test]
fn preserves_mixed_case_retained_handle_while_deduping_case_insensitively() {
    let peer = CanonicalRoomMember {
        member_id: "peer-ops".into(),
        profile: "remote".into(),
        handle: "OpsBot".into(),
        display_name: Some("Ops Bot".into()),
        target: Some(json!({ "kind": "peer", "profile": "remote", "gateway": "gw-2" })),
    };
    let local = member("alpha", "alpha");
    let roster = vec![peer.clone(), local.clone()];
    let req = GroupMembersUpdateRequest::new("room-1", "ev-3", 7, &roster).unwrap();
    assert_eq!(req.members[0].handle, "OpsBot");
    let params = build_members_update_params(Some("default"), &req).unwrap();
    assert_eq!(params["members"][0]["handle"], "OpsBot");
    assert_eq!(params["members"][1]["handle"], "alpha");

    let dup = vec![peer.clone(), member("opsbot", "opsbot")];
    assert!(matches!(
        validate_member_roster(&dup),
        Err(GroupCreateError::DuplicateHandle(ref h)) if h == "opsbot"
    ));

    let room = CanonicalRoom {
        room_id: "room-1".into(),
        name: "Ops".into(),
        revision: Some(7),
        members: vec![peer, local],
        ..Default::default()
    };
    let agents = [
        LiveAgentInfo {
            profile: "alpha",
            display_name: "Alpha",
        },
        LiveAgentInfo {
            profile: "opsbot",
            display_name: "Local Ops",
        },
    ];
    let seatable = vec!["alpha".into(), "opsbot".into()];
    let selected = vec!["peer-ops".into(), "alpha".into()];
    let cands = build_member_candidates(
        &room,
        &agents,
        Some(&seatable),
        &std::collections::HashMap::new(),
        &selected,
    );
    assert_eq!(cands[0].member.handle, "OpsBot");
    assert!(!cands[0].conflict && cands[0].remote);
    let colliding = cands.iter().find(|c| c.member.profile == "opsbot").unwrap();
    assert!(colliding.conflict);
}
