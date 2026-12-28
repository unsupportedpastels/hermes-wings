use super::*;
use crate::api::{Connection, Event};
use crate::core::subagents::LiveWorkEntry;
use tokio::sync::mpsc::unbounded_channel;

#[test]
fn malformed_owner_markers_never_fall_back_to_single_gateway_inference() {
    let valid = owner_unread_id("root-1", "atlas", "conn-a");
    assert_eq!(valid, "\u{0000}owner:[\"conn-a\",\"atlas\",\"root-1\"]");
    assert_eq!(
        marker_connection("atlas", &valid),
        MarkerConnection::Scoped("conn-a".into())
    );
    assert_eq!(
        marker_connection("other", &valid),
        MarkerConnection::Malformed
    );
    assert_eq!(marker_connection("atlas", "bare-1"), MarkerConnection::Bare);

    let malformed = [
        "\u{0000}owner:",
        "\u{0000}owner:not-json",
        "\u{0000}owner:[\"conn-a\",\"atlas\"]",
        "\u{0000}owner:[\"conn-a\",\"atlas\",\"root-1\",\"extra\"]",
        "\u{0000}owner:[\"\",\"atlas\",\"root-1\"]",
        "\u{0000}owner:[\"   \",\"atlas\",\"root-1\"]",
        "\u{0000}owner:[\"conn-a\",\"atlas\",\"\"]",
        "\u{0000}owner:[1,\"atlas\",\"root-1\"]",
        "\u{0000}owner:[\"conn-a\",\"birch\",\"root-1\"]",
    ];
    for bad in malformed {
        assert_eq!(
            marker_connection("atlas", bad),
            MarkerConnection::Malformed,
            "must reject {bad:?}"
        );
    }

    let ids: Vec<String> = malformed
        .iter()
        .map(|s| (*s).to_owned())
        .chain([valid, "bare-ok".into()])
        .collect();
    let split = split_unread_markers("atlas", &ids);
    assert_eq!(split.bare, vec!["bare-ok".to_owned()]);
    assert_eq!(split.connections, vec!["conn-a".to_owned()]);
}

#[test]
fn namesake_chats_keep_distinct_delete_cleanup() {
    let mut store = UnreadOwnerStore::default();
    store.mark_session_unread_finished("root-1", "atlas", Some("gw-a"));
    store.mark_session_unread_finished("root-1", "atlas", Some("gw-b"));
    store.mark_session_unread_finished("raw-id", "atlas", None);
    let live_a = owner_unread_id("root-2", "atlas", "gw-a");
    store.live_finishes.insert(live_a.clone());
    store
        .markers
        .entry("atlas".into())
        .or_default()
        .push(live_a);

    // Delete gw-a's atlas even with empty owners/roster metadata.
    let removed = store.forget_bot_chat_unread("atlas", "gw-a");
    assert_eq!(removed, 2);
    assert!(store.live_finishes.is_empty());
    assert!(!store.has_owner_marker("gw-a", "atlas", "root-1"));
    assert!(store.has_owner_marker("gw-b", "atlas", "root-1"));
    assert!(store.markers["atlas"].contains(&"raw-id".to_owned()));
}

#[test]
fn switch_reset_preserves_owner_markers_while_mark_all_clears_and_bumps_version() {
    let mut store = UnreadOwnerStore::default();
    let m = store.mark_session_unread_finished("root-1", "atlas", Some("gw-b"));
    assert_eq!(store.mark_all_read_version, 0);

    let prev_rev = store.roster_revision;
    store.reset_transient_for_switch();
    assert_eq!(store.mark_all_read_version, 0);
    assert!(store.transient.is_empty());
    assert!(store.has_owner_marker("gw-b", "atlas", "root-1"));
    assert!(store.predates_read("gw-b", "atlas", Some(prev_rev)));

    // Recompute restores unlisted owner marker so "Mark all as read" remains enabled.
    let count = store.recompute_unread(&HashSet::new(), &HashSet::new(), &[]);
    assert_eq!(count, 1);
    assert_eq!(store.transient, vec![m]);

    // Explicit mark_all_read bumps version, clears owner marker, keeps unloaded bare marker.
    store.mark_session_unread_finished("bare-unloaded", "birch", None);
    let _ = store.mark_all_read(false, &["atlas"]);
    assert_eq!(store.mark_all_read_version, 1);
    assert!(!store.has_owner_marker("gw-b", "atlas", "root-1"));
    assert!(
        store
            .markers
            .get("birch")
            .is_some_and(|v| v.contains(&"bare-unloaded".into()))
    );
}

#[test]
fn compression_rotates_tip_and_fences_older_snapshots() {
    let mut store = UnreadOwnerStore::default();
    let scope = OwnerScope {
        connection_id: "gw-a".into(),
        profile: "atlas".into(),
        target_profile: Some("atlas-real".into()),
    };
    store.upsert_bot_chat_owner(BotChatUnreadOwner {
        connection_id: "gw-a".into(),
        profile: "atlas-real".into(),
        alias: "atlas".into(),
        id: "root-1".into(),
        tip: Some("tip-1".into()),
        focused: false,
    });
    let rev_before = store.roster_revision;
    assert!(store.rotate_bot_chat_unread("tip-1", "tip-2", &scope));
    assert!(store.predates_read("gw-a", "atlas-real", Some(rev_before)));
    assert_eq!(
        store
            .bot_chat_unread_owner("tip-2", &scope)
            .map(|o| o.id.as_str()),
        Some("root-1")
    );
    assert!(store.bot_chat_unread_owner("tip-1", &scope).is_none());
}

#[test]
fn live_finishes_vs_polled_finish_ack_order_and_reconciliation() {
    let mut store = UnreadOwnerStore::default();
    let scope = OwnerScope::new("gw-a", "atlas");
    store.upsert_bot_chat_owner(BotChatUnreadOwner {
        connection_id: "gw-a".into(),
        profile: "atlas".into(),
        alias: "atlas".into(),
        id: "root-1".into(),
        tip: Some("tip-1".into()),
        focused: false,
    });

    // Live finish -> ack returns true (needs read-through).
    assert!(store.begin_bot_chat_turn("tip-1", &scope));
    let out = store.light_unread_completion("tip-1", Some(&scope), None, false, 100);
    let marker = owner_unread_id("root-1", "atlas", "gw-a");
    assert_eq!(out, CompletionOutcome::MarkedLive(marker.clone()));
    assert!(store.live_finishes.contains(&marker));
    assert!(store.ack_stored_session_id("root-1", "atlas", Some("gw-a"), Some(150)));
    assert!(!store.live_finishes.contains(&marker));

    // Live finish superseded by polled mark_session_unread_finished -> ack returns false.
    let _ = store.light_unread_completion("tip-1", Some(&scope), None, false, 200);
    store.mark_session_unread_finished("root-1", "atlas", Some("gw-a"));
    assert!(!store.live_finishes.contains(&marker));
    assert!(!store.ack_stored_session_id("root-1", "atlas", Some("gw-a"), Some(250)));

    // Polled finish beating late live idle edge is consumed once without re-lighting.
    assert!(store.begin_bot_chat_turn("tip-1", &scope));
    let rev = store.roster_revision;
    assert!(store.record_polled_finish("gw-a", "atlas", "root-1", Some(rev)));
    assert_eq!(
        store.light_unread_completion("tip-1", Some(&scope), None, false, 300),
        CompletionOutcome::ConsumedPolled
    );
    assert!(!store.has_owner_marker("gw-a", "atlas", "root-1"));

    // Timed-out live read reconciles +2 jump (prompt+reply) but not +3 (extra reply/tool).
    let key = bot_unread_key(Some("gw-a"), "atlas");
    let s1 = CanonicalSample {
        id: "root-1".into(),
        resolved_id: Some("tip-1".into()),
        last_active: 10.0,
        message_count: Some(2),
        live_message_count: Some(2),
    };
    assert!(!store.observe_canonical(&key, Some(&s1), 10.0, false));
    let r = store.advance_roster_revision();
    assert!(store.observe_live_read(&key, "tip-1", r, LiveReadSample::TimedOut));
    assert!(reconciles_read(
        store.watermarks.get(&key),
        "tip-1",
        Some(4)
    ));
    assert!(!reconciles_read(
        store.watermarks.get(&key),
        "tip-1",
        Some(5)
    ));
    let s_big = CanonicalSample {
        message_count: Some(5),
        last_active: 10.0,
        ..s1
    };
    assert!(store.observe_canonical(&key, Some(&s_big), 10.0, false));
}

#[test]
fn warm_tab_reply_coverage_and_latest_page_parsing() {
    assert!(!warm_tab_covers_reply(5, false, Some(10), Some(10), 2));
    assert!(warm_tab_covers_reply(1, true, Some(10), Some(10), 99));
    assert!(warm_tab_covers_reply(4, true, None, None, 4));
    assert!(!warm_tab_covers_reply(2, true, Some(8), Some(10), 4));

    let ok = json!({"session_id": "t1", "profile": "atlas", "order": "latest", "messages": [{"role": "assistant", "row_id": 42}]});
    assert_eq!(parse_latest_reply_id(&ok, "t1", Some("atlas")), Some(42));
    let wrong_prof = json!({"session_id": "t1", "profile": "other", "messages": [{"role": "assistant", "row_id": 42}]});
    assert_eq!(
        parse_latest_reply_id(&wrong_prof, "t1", Some("atlas")),
        None
    );
    let oldest = json!({"session_id": "t1", "order": "oldest", "messages": [{"role": "assistant", "row_id": 42}]});
    assert_eq!(parse_latest_reply_id(&oldest, "t1", Some("atlas")), None);
    let user_tail = json!({"session_id": "t1", "messages": [{"role": "user", "row_id": 43}]});
    assert_eq!(parse_latest_reply_id(&user_tail, "t1", None), None);
}

#[test]
fn client_isolation_disconnect_persistence_guards_and_owner_roster() {
    let (tx, mut rx) = unbounded_channel();
    let mut c1 = Client::new(tx);
    let c2 = Client::new(unbounded_channel().0);
    c1.connect(Connection {
        url: "https://gw-a.example.test".into(),
        token: ["tok", "a"].join("-"),
        profile: "atlas".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c1.event(Event::Connecting(String::new()));
    c1.phase = Phase::Online;
    c1.set_unread_connection_id(Some("gw-a"));
    c1.tabs[0].profile = "atlas".into();
    c1.tabs[0].bot_root = Some("root-1".into());
    c1.tabs[0].chat.stored = "tip-1".into();

    c1.set_tab_unread("atlas", "tip-1", true);
    assert!(c1.with_unread_owner(|s| s.has_owner_marker("gw-a", "atlas", "root-1")));
    assert!(!c2.with_unread_owner(|s| s.has_owner_marker("gw-a", "atlas", "root-1")));

    let guards = c1.owner_unread_guards("gw-a", 1_000);
    assert!(guards.contains_key("gw-a::atlas::tip-1"));
    assert!(guards.contains_key("gw-a::atlas::root-1"));
    assert!(c1.owner_unread_guards("gw-b", 1_000).is_empty());

    // Owner roster lookup isolates sibling gateways from active profile_rosters.
    let mut remote_entries = HashMap::new();
    remote_entries.insert(
        "s1".into(),
        LiveWorkEntry {
            subagents: 2,
            background: 0,
            tasks: vec![],
        },
    );
    c1.set_owner_roster_entries("gw-b", "atlas", remote_entries);
    assert!(c1.profile_roster_for_owner(Some("gw-a"), "atlas").is_none());
    assert_eq!(
        c1.profile_roster_for_owner(Some("gw-b"), "atlas").unwrap()["s1"].subagents,
        2
    );

    // Owner markers survive disconnect (gateway switch), then clear on mark_all_tabs_read.
    c1.disconnect();
    assert!(c1.with_unread_owner(|s| s.has_owner_marker("gw-a", "atlas", "root-1")));
    c1.mark_all_tabs_read();
    assert!(!c1.with_unread_owner(|s| s.has_owner_marker("gw-a", "atlas", "root-1")));
}

fn bot_client(conn: &str, profile: &str) -> Client {
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    c.set_unread_connection_id(Some(conn));
    c.tabs[0].view_id = 1;
    c.tabs[0].profile = profile.into();
    c.tabs[0].chat.stored = "main-1".into();
    c.tabs[0].chat.id = "main-1".into();

    let mut bot = Tab::new(2);
    bot.profile = profile.into();
    bot.workspace_mode = WorkspaceMode::Bots;
    bot.bot_root = Some("root-1".into());
    bot.chat.stored = "tip-1".into();
    bot.chat.id = "tip-1".into();
    c.tabs.push(bot);
    c.selected = 0;
    c
}

fn bot_event(kind: &str, sid: &str, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "session_id": sid, "payload": payload}),
    }
}

#[test]
fn background_bot_completion_marks_owner_and_consumed_polled_does_not_relight() {
    let mut c = bot_client("gw-a", "default");
    c.event(bot_event(
        "message.start",
        "tip-1",
        json!({"turn_id": "t1"}),
    ));
    assert!(c.tabs[1].chat.busy);
    let key = bot_unread_key(Some("gw-a"), "default");
    assert!(c.with_unread_owner(|s| s.live_turns.contains_key(&key)));

    c.event(bot_event(
        "message.complete",
        "tip-1",
        json!({"text": "hi"}),
    ));
    assert!(c.tabs[1].unread);
    assert!(c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-b", "default", "root-1")));

    // Clear and start a second turn whose polled finish beats the late live completion.
    c.ack_tab_visit_unread(1);
    c.ack_tab_visit_unread(0);
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));

    c.event(bot_event(
        "message.start",
        "tip-1",
        json!({"turn_id": "t2"}),
    ));
    let rev = c.with_unread_owner(|s| s.roster_revision);
    assert!(c.with_unread_owner_mut(|s| s.record_polled_finish(
        "gw-a",
        "default",
        "root-1",
        Some(rev)
    )));

    // Late live completion must consume the polled finish once without re-lighting even
    // though finish_routed_turn also invokes record_settled_unread.
    c.event(bot_event(
        "message.complete",
        "tip-1",
        json!({"text": "late"}),
    ));
    assert!(!c.tabs[1].unread);
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));
}

#[test]
fn focused_bot_completion_records_live_read_without_marking_unread() {
    let mut c = bot_client("gw-a", "default");
    let key = bot_unread_key(Some("gw-a"), "default");
    let seed = CanonicalSample {
        id: "root-1".into(),
        resolved_id: Some("tip-1".into()),
        last_active: 10.0,
        message_count: Some(2),
        live_message_count: Some(2),
    };
    c.with_unread_owner_mut(|s| {
        assert!(!s.observe_canonical(&key, Some(&seed), 10.0, false));
    });
    let rev_before = c.with_unread_owner(|s| s.read_revisions.get(&key).copied().unwrap_or(0));

    c.select(1);
    c.ack_tab_visit_unread(1);
    c.event(bot_event(
        "message.start",
        "tip-1",
        json!({"turn_id": "t1"}),
    ));
    c.event(bot_event(
        "message.complete",
        "tip-1",
        json!({"text": "seen"}),
    ));

    assert!(!c.tabs[1].unread);
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));
    let rev_after = c.with_unread_owner(|s| s.read_revisions.get(&key).copied().unwrap_or(0));
    assert!(rev_after > rev_before);
    assert!(c.with_unread_owner(|s| reconciles_read(s.watermarks.get(&key), "tip-1", Some(4))));
}

#[test]
fn ack_tab_visit_clears_manual_marker_updates_focus_and_isolates_sibling_gateway() {
    let mut c = bot_client("gw-a", "default");
    c.with_unread_owner_mut(|s| {
        let _ = s.mark_session_unread_finished("root-1", "default", Some("gw-b"));
    });
    c.set_tab_unread("default", "tip-1", true);
    assert!(c.tabs[1].unread);
    assert!(c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));

    // Ordinary visit clears both flag and root marker, updates focus, and clears unread guard.
    c.select(1);
    c.ack_tab_visit_unread(1);
    assert!(!c.tabs[1].unread);
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));
    assert!(c.with_unread_owner(|s| s.has_owner_marker("gw-b", "default", "root-1")));
    let scope = OwnerScope::new("gw-a", "default");
    assert_eq!(
        c.with_unread_owner(|s| s.bot_chat_unread_owner("tip-1", &scope).map(|o| o.focused)),
        Some(true)
    );
    assert_eq!(
        c.owner_unread_guards("gw-a", 1_000)
            .get("gw-a::default::tip-1")
            .map(|g| g.value),
        Some(false)
    );

    // Switching away drops focus while keeping the Bot Chat idle until the next completion.
    c.select(0);
    c.ack_tab_visit_unread(0);
    assert_eq!(
        c.with_unread_owner(|s| s.bot_chat_unread_owner("tip-1", &scope).map(|o| o.focused)),
        Some(false)
    );
    assert!(!c.tabs[1].unread);
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));

    // A later background completion lights up again because focus was cleared.
    c.record_settled_unread(&["tip-1"]);
    assert!(c.tabs[1].unread);
    assert!(c.with_unread_owner(|s| s.has_owner_marker("gw-a", "default", "root-1")));
}

#[test]
fn sync_connection_install_clears_prior_install_and_ignores_missing() {
    let mut store = UnreadOwnerStore::default();
    let work = HashMap::from([(
        "tip-a".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: vec![],
        },
    )]);
    store.record_polled_canonical_owner("peer", "default", "old", "old-tip");
    store.record_polled_canonical_owner("other", "default", "old", "old-tip");
    let peer_scope = OwnerScope::new("peer", "default");
    assert!(store.begin_bot_chat_turn("old-tip", &peer_scope));
    store.mark_session_unread_finished("old", "default", Some("peer"));
    let live = owner_unread_id("old", "default", "peer");
    store.live_finishes.insert(live);
    store.mark_session_unread_finished("old-atlas", "atlas", Some("peer"));
    store.mark_session_unread_finished("old", "default", Some("other"));
    store.mark_session_unread_finished("bare-keep", "default", None);
    store.record_unread_guard("peer", "default", "old-tip", true, false, 100);
    store.record_unread_guard("other", "default", "old-tip", true, false, 100);
    store
        .owner_rosters
        .insert(("peer".into(), "atlas".into()), work.clone());
    store
        .owner_rosters
        .insert(("other".into(), "atlas".into()), work);
    let peer_key = bot_unread_key(Some("peer"), "default");
    let other_key = bot_unread_key(Some("other"), "default");
    let sample = CanonicalSample {
        id: "old".into(),
        resolved_id: Some("old-tip".into()),
        last_active: 20.0,
        message_count: Some(4),
        live_message_count: Some(4),
    };
    assert!(!store.observe_canonical(&peer_key, Some(&sample), 20.0, false));
    assert!(!store.observe_canonical(&other_key, Some(&sample), 20.0, false));
    store.read_revisions.insert(peer_key.clone(), 5);
    store.read_revisions.insert(other_key.clone(), 5);

    // Missing/blank install_id and initial known install never clear state.
    assert!(!store.sync_connection_install("peer", None));
    assert!(!store.sync_connection_install("peer", Some("   ")));
    assert!(!store.sync_connection_install("peer", Some("A")));
    assert!(!store.sync_connection_install("peer", None));
    assert!(!store.sync_connection_install("peer", Some("A")));
    assert!(store.has_owner_marker("peer", "default", "old"));

    // A different known install_id clears all peer-owned state across profiles only.
    assert!(store.sync_connection_install("peer", Some("B")));
    assert_eq!(
        store.connection_installs.get("peer").map(String::as_str),
        Some("B")
    );
    assert!(!store.has_owner_marker("peer", "default", "old"));
    assert!(!store.has_owner_marker("peer", "atlas", "old-atlas"));
    assert!(store.live_finishes.is_empty());
    assert!(store.guards_for_connection("peer", 200).is_empty());
    assert!(
        !store
            .owner_rosters
            .contains_key(&("peer".into(), "atlas".into()))
    );
    assert!(!store.live_turns.contains_key(&peer_key));
    assert!(!store.watermarks.contains_key(&peer_key));
    assert!(!store.read_revisions.contains_key(&peer_key));
    assert!(
        store
            .bot_chat_unread_owner("old-tip", &peer_scope)
            .is_none()
    );

    // Sibling connection and bare markers stay intact.
    assert!(store.has_owner_marker("other", "default", "old"));
    assert!(store.guards.contains_key("other::default::old-tip"));
    assert!(
        store
            .owner_rosters
            .contains_key(&("other".into(), "atlas".into()))
    );
    assert!(store.watermarks.contains_key(&other_key));
    assert!(store.markers["default"].contains(&"bare-keep".into()));
}

#[test]
fn ack_tab_visit_resolves_polled_owner_on_sessions_tab_and_is_idempotent() {
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    c.set_unread_connection_id(Some("peer"));
    let key = bot_unread_key(Some("peer"), "default");
    let seed = CanonicalSample {
        id: "root".into(),
        resolved_id: Some("root-tip".into()),
        last_active: 10.0,
        message_count: Some(2),
        live_message_count: Some(2),
    };
    c.with_unread_owner_mut(|s| {
        s.record_polled_canonical_owner("peer", "default", "root", "root-tip");
        s.record_polled_canonical_owner("sibling", "default", "root", "root-tip");
        assert!(!s.observe_canonical(&key, Some(&seed), 10.0, false));
        s.mark_session_unread_finished("root", "default", Some("peer"));
        s.mark_session_unread_finished("root", "default", Some("sibling"));
    });

    // First open as an ordinary Sessions tab without bot_root clears peer's scoped marker.
    c.open_session_in_place("root-tip");
    assert_eq!(c.tabs[0].workspace_mode, WorkspaceMode::Sessions);
    assert!(c.tabs[0].bot_root.is_none());
    assert!(!c.with_unread_owner(|s| s.has_owner_marker("peer", "default", "root")));
    assert!(c.with_unread_owner(|s| s.has_owner_marker("sibling", "default", "root")));

    // Calling ack_tab_visit_unread twice after a live finish preserves read-through pending state.
    let scope = OwnerScope::new("peer", "default");
    c.with_unread_owner_mut(|s| {
        if let Some(o) = s.owners.iter_mut().find(|o| o.connection_id == "peer") {
            o.focused = false;
        }
        let out = s.light_unread_completion("root-tip", Some(&scope), Some("default"), false, 500);
        assert!(matches!(out, CompletionOutcome::MarkedLive(_)));
    });
    c.ack_tab_visit_unread(0);
    let (rev_after_first, read_rev_after_first) = c.with_unread_owner(|s| {
        assert!(!s.has_owner_marker("peer", "default", "root"));
        assert!(reconciles_read(s.watermarks.get(&key), "root-tip", Some(4)));
        (s.roster_revision, s.read_revisions.get(&key).copied())
    });
    c.ack_tab_visit_unread(0);
    c.with_unread_owner(|s| {
        assert!(reconciles_read(s.watermarks.get(&key), "root-tip", Some(4)));
        assert_eq!(s.roster_revision, rev_after_first);
        assert_eq!(s.read_revisions.get(&key).copied(), read_rev_after_first);
    });
}

#[test]
fn select_silent_preserves_unread_and_owner_markers_across_profiles() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.tools_test_owner(0, "alpha");
    c.tabs[0].view_id = 10;
    c.tabs[0].chat.id = "other".into();
    let (tx_b, _rx_b) = tokio::sync::mpsc::unbounded_channel();
    let mut beta = Client::new(tx_b);
    beta.tools_test_owner(1, "beta");
    c.parked.insert(1, agents::Parked::from(beta));
    let mut tab_b = Tab::new(20);
    tab_b.slot = 1;
    tab_b.profile = "beta".into();
    tab_b.chat.id = "session".into();
    tab_b.unread = true;
    tab_b.snoozed = Some("session".into());
    c.tabs.push(tab_b);
    c.with_unread_owner_mut(|s| s.write_marker("beta", "session"));

    assert!(c.select_silent(1));
    assert_eq!((c.selected, c.agent_slot()), (1, 1));
    assert!(c.tabs[1].unread);
    assert!(c.tabs[1].snoozed.is_some());
    let has_bare = |s: &UnreadOwnerStore| {
        s.markers
            .get("beta")
            .is_some_and(|v| v.iter().any(|x| x == "session"))
    };
    assert!(c.with_unread_owner(has_bare));

    assert!(c.select_silent(0));
    assert_eq!((c.selected, c.agent_slot()), (0, 0));
    assert!(c.tabs[1].unread);
    assert!(c.with_unread_owner(has_bare));

    // Out-of-bounds or unparked slot returns false without switching.
    assert!(!c.select_silent(99));
    c.tabs[1].slot = 77;
    assert!(!c.select_silent(1));
    assert_eq!(c.selected, 0);
    c.tabs[1].slot = 1;

    // Genuine user select clears unread, snoozed, and the owner marker.
    c.select(1);
    assert!(!c.tabs[1].unread);
    assert_eq!(c.tabs[1].snoozed, None);
    assert!(!c.with_unread_owner(has_bare));
}

#[test]
fn mark_all_chats_read_reaches_agents_that_were_not_loaded() {
    let mut c1 = Client::new(unbounded_channel().0);
    c1.with_unread_owner_mut(|s| {
        s.markers.insert("not-loaded".into(), vec!["s-1".into()]);
    });
    c1.mark_all_tabs_read();
    assert_eq!(c1.with_unread_owner(|s| s.markers.len()), 1);
    c1.mark_all_chats_read();
    assert!(c1.with_unread_owner(|s| s.markers.is_empty()));
}
