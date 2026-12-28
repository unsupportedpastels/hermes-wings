use super::*;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// Records and locks one edit, returning its revision.
fn sent(j: &mut PinJournal, id: &str, pinned: bool, owner: &PinOwner) -> u64 {
    let rev = j.record(&ids(&[id]), pinned, owner, 10);
    assert!(j.lock_route(id, owner, rev).is_some());
    rev
}

#[test]
fn snapshot_rows_never_trigger_pin_migration() {
    let live = SidebarSession::default();
    let snapshot = SidebarSession {
        from_snapshot: true,
        ..SidebarSession::default()
    };
    assert!(needs_pin_migration(&live, None));
    assert!(!needs_pin_migration(&live, Some(false)));
    assert!(!needs_pin_migration(&snapshot, None));
    assert!(!needs_pin_migration(&snapshot, Some(true)));
}

#[test]
fn snapshot_provenance_stays_out_of_json_and_live_rows() {
    let snapshot = SidebarSession {
        id: "a".into(),
        pinned: true,
        from_snapshot: true,
        ..SidebarSession::default()
    };
    let wire = serde_json::to_value(&snapshot).unwrap();
    assert!(wire.get("from_snapshot").is_none());
    let parsed: SidebarSession =
        serde_json::from_value(json!({"id": "a", "from_snapshot": true})).unwrap();
    assert!(!parsed.from_snapshot);

    // A stale snapshot cannot re-pin a live row, while a live row still can.
    let mut live = SidebarSession::default();
    live.enrich_from(&snapshot);
    assert!(!live.pinned && !live.from_snapshot);
    live.enrich_from(&SidebarSession {
        pinned: true,
        ..SidebarSession::default()
    });
    assert!(live.pinned);
}

#[test]
fn late_ack_keeps_newer_revision() {
    let (mut j, owner) = (PinJournal::default(), PinOwner::new(None, "default"));
    let first = sent(&mut j, "a", true, &owner);
    let edits = j.capture(&ids(&["a"]), owner.clone());
    assert!(!edits.superseded(&j));
    let second = sent(&mut j, "a", false, &owner);
    assert!(second > first && edits.superseded(&j));
    assert!(!edits.settle(&mut j) && !j.settle("a", &owner, first));
    assert_eq!(
        j.find("a", &owner).map(|e| (e.pinned, e.rev)),
        Some((false, second))
    );
    assert!(j.settle("a", &owner, second) && j.is_empty());
}

#[test]
fn archive_ack_requires_captured_revision_and_owner() {
    let owner = PinOwner::new(Some("box"), "work");
    for prior in [false, true] {
        let mut j = PinJournal::default();
        if prior {
            sent(&mut j, "a", true, &owner);
        }
        let edits = j.capture(&ids(&["a", "root"]), owner.clone());
        let newer = sent(&mut j, "a", true, &owner);
        assert!(!edits.settle(&mut j), "prior {prior}");
        assert_eq!(j.find("a", &owner).map(|e| e.rev), Some(newer));
    }
    let mut j = PinJournal::default();
    sent(&mut j, "root", true, &owner);
    let sibling = PinOwner::new(Some("box"), "other");
    let kept = sent(&mut j, "root", true, &sibling);
    let edits = j.capture(&ids(&["a", "root"]), owner.clone());
    assert!(edits.settle(&mut j) && j.find("root", &owner).is_none());
    assert_eq!(j.find("root", &sibling).map(|e| e.rev), Some(kept));
    assert!(!edits.settle(&mut j));
}

#[test]
fn locked_route_survives_owner_hint_and_connection_changes() {
    let (mut j, primary) = (PinJournal::default(), PinOwner::new(Some("local"), " "));
    let rev = sent(&mut j, "a", true, &primary);
    let route = j.find("a", &primary).and_then(PinIntent::route).unwrap();
    assert_eq!(
        (route.connection_id.as_deref(), route.profile.as_str()),
        (None, "default")
    );
    assert!(route.pinned_route && route.is_served_by(None) && route.is_served_by(Some("local")));
    assert!(!route.is_served_by(Some("box")));

    // A remote owner hint that appears later neither matches nor re-routes the edit.
    let hinted = PinOwner::aliased(Some("box"), "remote", "default");
    assert!(j.find("a", &hinted).is_none() && j.lock_route("a", &hinted, rev).is_none());
    assert_eq!(j.lock_route("a", &primary, rev), Some(route));

    let remote = PinOwner::new(Some("box"), "work");
    sent(&mut j, "b", true, &remote);
    let route = j.find("b", &remote).and_then(PinIntent::route).unwrap();
    assert!(!route.pinned_route && route.is_served_by(Some(" box ")));
    assert!(!route.is_served_by(None));
}

#[test]
fn unlocked_alias_matches_until_its_effective_owner_is_locked() {
    let owner = PinOwner::aliased(Some("box"), "remote", "default");
    let mut j = PinJournal::default();
    let rev = j.record(&ids(&["a"]), true, &owner, 1);
    let edit = j.find("a", &owner).unwrap();
    assert!(edit.route().is_none() && edit.profile.as_deref() == Some("default"));
    assert_eq!(j.lock_route("a", &owner, rev).unwrap().profile, "remote");
    let requested = PinOwner::new(Some("box"), "default");
    assert!(j.find("a", &requested).is_none() && j.find("a", &owner).is_some());

    let bare = PinIntent {
        id: "c".into(),
        pinned: true,
        rev: 1,
        profile: None,
        connection_id: None,
        route_locked: false,
    };
    assert!(bare.matches_owner(&owner) && bare.matches_owner(&requested));
}

#[test]
fn newer_edit_replaces_lineage_aliases_of_the_same_owner_only() {
    let (mut j, owner) = (PinJournal::default(), PinOwner::new(None, "default"));
    let sibling = PinOwner::new(None, "ops");
    sent(&mut j, "root", true, &owner);
    sent(&mut j, "root", true, &sibling);
    let rev = j.record(&ids(&["tip", "root"]), false, &owner, 5);
    assert!(j.find("root", &owner).is_none() && j.find("root", &sibling).is_some());
    assert_eq!(j.find("tip", &owner).map(|e| e.rev), Some(rev));
}

#[test]
fn json_round_trip_drops_malformed_entries_and_bounds_size() {
    let (mut j, owner) = (PinJournal::default(), PinOwner::new(Some("box"), "work"));
    let rev = sent(&mut j, "a", true, &owner);
    let mut wire = j.to_json();
    assert_eq!(PinJournal::from_json(&wire), j);
    let list = wire["intents"].as_array_mut().unwrap();
    list.push(json!({"id": "b", "pinned": true}));
    list.push(json!({"id": "c", "pinned": "yes", "rev": 4}));
    list.push(json!({"id": " ", "pinned": true, "rev": 4}));
    list.push(json!(null));
    let restored = PinJournal::from_json(&wire);
    assert_eq!(restored, j);
    assert!(PinJournal::from_json(&json!([1])).is_empty());

    // Revisions stay monotonic after a restart with a clock that moved backwards.
    let mut restored = restored;
    assert!(restored.record(&ids(&["a"]), false, &owner, 0) > rev);
    for i in 0..=MAX_PIN_INTENTS {
        restored.record(&[format!("s{i}")], true, &owner, 0);
    }
    assert_eq!(restored.intents().len(), MAX_PIN_INTENTS);
    assert!(restored.find("a", &owner).is_none());
    let last = restored.last_rev;
    restored.adopt(PinJournal::default());
    assert!(restored.is_empty() && restored.record(&ids(&["z"]), true, &owner, 0) > last);

    // Persisted `last_rev` keeps revisions monotonic even after the journal empties,
    // and `merge_pending` refuses to overwrite an equal or newer revision.
    let mut j = PinJournal::default();
    let r1 = sent(&mut j, "a", true, &owner);
    let r2 = sent(&mut j, "a", false, &owner);
    let old = PinIntent {
        id: "a".into(),
        pinned: true,
        rev: r1,
        profile: Some("work".into()),
        connection_id: Some("box".into()),
        route_locked: true,
    };
    assert!(!j.merge_pending(&ids(&["a"]), old, &owner));
    assert_eq!(j.find("a", &owner).map(|e| e.rev), Some(r2));
    assert!(j.settle("a", &owner, r2) && j.is_empty());
    let mut reloaded = PinJournal::from_json(&j.to_json());
    assert!(reloaded.is_empty() && reloaded.record(&ids(&["b"]), true, &owner, 0) > r2);
}
