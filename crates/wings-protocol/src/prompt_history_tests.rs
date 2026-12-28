use super::*;
use serde_json::json;

#[test]
fn method_and_limit_constants_match_desktop_contract() {
    assert_eq!(PROMPT_HISTORY_LIST_METHOD, "prompt.history.list");
    assert_eq!(PROMPT_HISTORY_ADD_METHOD, "prompt.history.add");
    assert_eq!(PROMPT_HISTORY_REFRESH_MS, 60_000);
    assert_eq!(PROMPT_HISTORY_MAX_ENTRIES, 1_000);
}

#[test]
fn build_list_params_matches_profile_truthiness() {
    assert_eq!(build_list_params(None), json!({}));
    assert_eq!(build_list_params(Some("")), json!({}));
    assert_eq!(
        build_list_params(Some("default")),
        json!({ "profile": "default" })
    );
    assert_eq!(
        build_list_params(Some("work")),
        json!({ "profile": "work" })
    );
}

#[test]
fn build_add_params_trims_rejects_blank_and_preserves_profile_and_long_text() {
    assert_eq!(build_add_params(None, ""), None);
    assert_eq!(build_add_params(None, "   \t\r\n  "), None);
    assert_eq!(build_add_params(Some("work"), "\n\t "), None);

    assert_eq!(
        build_add_params(None, "  deploy staging\n"),
        Some(json!({ "text": "deploy staging" }))
    );
    assert_eq!(
        build_add_params(Some(""), "\thello\t"),
        Some(json!({ "text": "hello" }))
    );
    assert_eq!(
        build_add_params(Some("work"), "ship build"),
        Some(json!({ "profile": "work", "text": "ship build" }))
    );
    assert_eq!(
        build_add_params(Some("default"), "  line 1\nline 2  "),
        Some(json!({ "profile": "default", "text": "line 1\nline 2" }))
    );

    // Desktop does not enforce a client-side length cap on `prompt.history.add`.
    let long = "x".repeat(2_500);
    assert_eq!(
        build_add_params(Some("work"), &long),
        Some(json!({ "profile": "work", "text": long }))
    );
}

#[test]
fn parse_list_response_handles_malformed_empty_non_strings_dedupe_and_cap() {
    assert!(parse_list_response(&json!(null)).is_empty());
    assert!(parse_list_response(&json!(true)).is_empty());
    assert!(parse_list_response(&json!("bad")).is_empty());
    assert!(parse_list_response(&json!([])).is_empty());
    assert!(parse_list_response(&json!({})).is_empty());
    assert!(parse_list_response(&json!({ "entries": null })).is_empty());
    assert!(parse_list_response(&json!({ "entries": "not-an-array" })).is_empty());
    assert!(parse_list_response(&json!({ "entries": { "0": "a" } })).is_empty());

    let parsed = parse_list_response(&json!({
        "entries": [
            "",
            "   \t\n ",
            42,
            null,
            false,
            ["nested"],
            { "text": "obj" },
            "newest",
            "middle",
            "newest",
            "  kept-spaces  ",
            "oldest"
        ]
    }));
    assert_eq!(
        parsed,
        vec!["newest", "middle", "  kept-spaces  ", "oldest"]
    );

    let many: Vec<Value> = (0..(PROMPT_HISTORY_MAX_ENTRIES + 40))
        .map(|i| Value::String(format!("prompt-{i}")))
        .chain(std::iter::once(Value::String("prompt-0".to_owned())))
        .collect();
    let capped = parse_list_response(&json!({ "entries": many }));
    assert_eq!(capped.len(), PROMPT_HISTORY_MAX_ENTRIES);
    assert_eq!(capped.first().map(String::as_str), Some("prompt-0"));
    assert_eq!(capped.last().map(String::as_str), Some("prompt-999"));
}

#[test]
fn parse_add_response_matches_strict_remembered_not_false() {
    assert!(parse_add_response(
        &json!({ "ok": true, "remembered": true })
    ));
    assert!(!parse_add_response(
        &json!({ "ok": true, "remembered": false })
    ));
    assert!(!parse_add_response(&json!({ "remembered": false })));
    // Missing, null, or non-boolean `remembered` matches `result?.remembered !== false`.
    assert!(parse_add_response(&json!({ "ok": true })));
    assert!(parse_add_response(&json!({})));
    assert!(parse_add_response(&json!({ "entries": ["first"] })));
    assert!(parse_add_response(&json!({ "remembered": null })));
    assert!(parse_add_response(&json!({ "remembered": "false" })));
    assert!(parse_add_response(&json!({ "remembered": 0 })));
    assert!(parse_add_response(&json!(null)));
}

#[test]
fn sync_connecting_coalesces_list_and_queues_deduped_adds() {
    let mut sync = PromptHistorySync::new();
    assert_eq!(
        sync.connection_state("other"),
        PromptHistoryConnectionState::Disconnected
    );
    assert_eq!(
        sync.status("other", Some("work")),
        PromptHistoryStatus::Idle
    );
    assert_eq!(
        sync.begin_list("other", Some("work"), 0),
        PromptHistoryListDecision::Disconnected
    );
    assert_eq!(
        sync.request_add("other", Some("work"), "too early"),
        PromptHistoryAddDecision::Disconnected
    );
    assert!(sync.queued_adds("other", Some("work")).is_empty());

    // Begin dialing remote pool; queue one list read.
    sync.set_connecting("other");
    assert_eq!(
        sync.begin_list("other", Some("work"), 0),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.status("other", Some("work")),
        PromptHistoryStatus::Pending
    );
    assert!(sync.is_list_queued("other", Some("work")));
    assert_eq!(sync.pending_token("other", Some("work")), None);

    // Picking the same connecting pool again and re-requesting must coalesce.
    sync.set_connecting("other");
    assert_eq!(
        sync.begin_list("other", Some("work"), 25),
        PromptHistoryListDecision::AlreadyPending
    );

    // Queue adds while connecting: blank skipped, duplicates moved to newest (back).
    assert_eq!(
        sync.request_add("other", Some("work"), "   "),
        PromptHistoryAddDecision::IgnoredEmpty
    );
    assert_eq!(
        sync.request_add("other", Some("work"), "first"),
        PromptHistoryAddDecision::Queued
    );
    assert_eq!(
        sync.request_add("other", Some("work"), "second"),
        PromptHistoryAddDecision::Queued
    );
    assert_eq!(
        sync.request_add("other", Some("work"), "  first \n"),
        PromptHistoryAddDecision::Queued
    );
    assert_eq!(
        sync.queued_adds("other", Some("work")),
        &["second".to_owned(), "first".to_owned()]
    );

    // Opening the socket emits exactly one list read and the deduped adds in order.
    let flush = sync.set_connected("other");
    assert!(!flush.is_empty());
    assert_eq!(flush.lists.len(), 1);
    let list_req = &flush.lists[0];
    assert_eq!(
        list_req.scope,
        PromptHistoryScope::new("other", Some("work"))
    );
    assert_eq!(list_req.params, json!({ "profile": "work" }));
    assert_eq!(
        sync.pending_token("other", Some("work")),
        Some(list_req.token)
    );
    assert!(!sync.is_list_queued("other", Some("work")));
    assert!(sync.queued_adds("other", Some("work")).is_empty());

    assert_eq!(
        flush.adds,
        vec![
            PromptHistoryAddRequest {
                scope: PromptHistoryScope::new("other", Some("work")),
                text: "second".to_owned(),
                params: json!({ "profile": "work", "text": "second" }),
            },
            PromptHistoryAddRequest {
                scope: PromptHistoryScope::new("other", Some("work")),
                text: "first".to_owned(),
                params: json!({ "profile": "work", "text": "first" }),
            },
        ]
    );

    // Re-invoking `set_connected` or `begin_list` while the promoted read is in flight is a no-op.
    assert!(sync.set_connected("other").is_empty());
    assert_eq!(
        sync.begin_list("other", Some("work"), 200),
        PromptHistoryListDecision::AlreadyPending
    );

    // Completing the read marks the scope Loaded and enforces the refresh window.
    assert_eq!(
        sync.finish_list(list_req.token, 225),
        Some(PromptHistoryScope::new("other", Some("work")))
    );
    assert_eq!(
        sync.status("other", Some("work")),
        PromptHistoryStatus::Loaded
    );
    assert_eq!(sync.loaded_at_ms("other", Some("work")), Some(225));
    assert_eq!(sync.pending_token("other", Some("work")), None);
    assert_eq!(
        sync.begin_list("other", Some("work"), 225 + PROMPT_HISTORY_REFRESH_MS - 1),
        PromptHistoryListDecision::Fresh
    );
    assert_eq!(sync.finish_list(list_req.token, 300), None);
}

#[test]
fn sync_connected_add_and_failed_list_cooldown_and_retry() {
    let mut sync = PromptHistorySync::new();
    assert!(sync.set_connected("local").is_empty());

    let req = match sync.begin_list("local", None, 1_000) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    assert_eq!(req.params, json!({}));
    // `Some("")` normalizes to `None`.
    assert_eq!(
        sync.begin_list("local", Some(""), 1_001),
        PromptHistoryListDecision::AlreadyPending
    );

    assert_eq!(
        sync.request_add("local", Some(""), "  just sent "),
        PromptHistoryAddDecision::Send(PromptHistoryAddRequest {
            scope: PromptHistoryScope::new("local", None),
            text: "just sent".to_owned(),
            params: json!({ "text": "just sent" }),
        })
    );

    // Unknown and zero tokens are ignored.
    assert_eq!(sync.fail_list(0, 1_010), None);
    assert_eq!(sync.fail_list(req.token + 99, 1_010), None);
    assert_eq!(sync.status("local", None), PromptHistoryStatus::Pending);

    assert_eq!(
        sync.fail_list(req.token, 1_100),
        Some(PromptHistoryScope::new("local", None))
    );
    assert_eq!(sync.status("local", None), PromptHistoryStatus::Failed);
    assert_eq!(sync.loaded_at_ms("local", None), Some(1_100));
    assert_eq!(
        sync.begin_list("local", None, 1_100 + PROMPT_HISTORY_REFRESH_MS - 1),
        PromptHistoryListDecision::Fresh
    );

    let retry = match sync.begin_list("local", None, 1_100 + PROMPT_HISTORY_REFRESH_MS) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send on retry, got {other:?}"),
    };
    assert!(retry.token > req.token);
    assert_eq!(sync.status("local", None), PromptHistoryStatus::Pending);
}

#[test]
fn sync_queued_adds_cap_evicts_oldest_only_for_distinct_entries() {
    let mut sync = PromptHistorySync::new();
    sync.set_connecting("c1");
    for i in 0..(PROMPT_HISTORY_MAX_ENTRIES + 5) {
        assert_eq!(
            sync.request_add("c1", Some("work"), &format!("item-{i}")),
            PromptHistoryAddDecision::Queued
        );
    }
    // Re-adding an already-queued entry at capacity moves it to the back without evicting `item-5`.
    assert_eq!(
        sync.request_add("c1", Some("work"), "item-6"),
        PromptHistoryAddDecision::Queued
    );
    let queued = sync.queued_adds("c1", Some("work"));
    assert_eq!(queued.len(), PROMPT_HISTORY_MAX_ENTRIES);
    assert_eq!(queued.first().map(String::as_str), Some("item-5"));
    assert_eq!(queued.last().map(String::as_str), Some("item-6"));
}

#[test]
fn sync_disconnect_redial_and_profile_connection_isolation() {
    let mut sync = PromptHistorySync::new();
    sync.set_connected("local");
    sync.set_connecting("remote");

    let local_default = match sync.begin_list("local", Some("default"), 10) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    let local_work = match sync.begin_list("local", Some("work"), 10) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    let local_ambient = match sync.begin_list("local", None, 10) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    assert_eq!(
        sync.begin_list("remote", Some("work"), 10),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.request_add("remote", Some("work"), "remote-queued"),
        PromptHistoryAddDecision::Queued
    );

    assert_eq!(
        sync.finish_list(local_default.token, 20),
        Some(PromptHistoryScope::new("local", Some("default")))
    );
    assert_eq!(
        sync.status("local", Some("default")),
        PromptHistoryStatus::Loaded
    );
    assert_eq!(
        sync.status("local", Some("work")),
        PromptHistoryStatus::Pending
    );
    assert_eq!(sync.status("local", None), PromptHistoryStatus::Pending);
    assert_eq!(
        sync.status("remote", Some("work")),
        PromptHistoryStatus::Pending
    );

    // Disconnecting `local` resets all of `local`'s profiles and ignores late tokens, without
    // touching `remote`.
    sync.disconnect("local");
    assert_eq!(
        sync.connection_state("local"),
        PromptHistoryConnectionState::Disconnected
    );
    assert_eq!(
        sync.status("local", Some("default")),
        PromptHistoryStatus::Idle
    );
    assert_eq!(
        sync.status("local", Some("work")),
        PromptHistoryStatus::Idle
    );
    assert_eq!(sync.finish_list(local_work.token, 30), None);
    assert_eq!(sync.fail_list(local_ambient.token, 30), None);
    assert_eq!(
        sync.connection_state("remote"),
        PromptHistoryConnectionState::Connecting
    );
    assert_eq!(
        sync.queued_adds("remote", Some("work")),
        &["remote-queued".to_owned()]
    );

    // Disconnecting while connecting drops queued reads and adds cleanly.
    sync.disconnect("remote");
    sync.set_connecting("remote");
    assert!(sync.set_connected("remote").is_empty());
    assert_eq!(
        sync.status("remote", Some("work")),
        PromptHistoryStatus::Idle
    );

    // Reconnecting `local` issues a strictly higher token and immediately starts fresh.
    sync.set_connected("local");
    let local_again = match sync.begin_list("local", Some("default"), 25) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send after reconnect, got {other:?}"),
    };
    assert!(local_again.token > local_ambient.token);

    // Redialing from Connected clears prior state and invalidates prior in-flight tokens.
    sync.set_connecting("local");
    assert_eq!(
        sync.status("local", Some("default")),
        PromptHistoryStatus::Idle
    );
    assert_eq!(sync.finish_list(local_again.token, 40), None);

    // Deterministic flush ordering across multiple profiles.
    sync.set_connecting("multi");
    assert_eq!(
        sync.begin_list("multi", Some("zeta"), 0),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.begin_list("multi", None, 0),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.begin_list("multi", Some("alpha"), 0),
        PromptHistoryListDecision::Queued
    );
    let flush = sync.set_connected("multi");
    let profiles: Vec<Option<&str>> = flush
        .lists
        .iter()
        .map(|r| r.scope.profile.as_deref())
        .collect();
    assert_eq!(profiles, vec![None, Some("alpha"), Some("zeta")]);

    // `reset` wipes every connection while preserving token monotonicity.
    let last_token = flush.lists.last().map_or(0, |r| r.token);
    sync.reset();
    assert_eq!(
        sync.connection_state("multi"),
        PromptHistoryConnectionState::Disconnected
    );
    assert_eq!(sync.finish_list(last_token, 50), None);
    sync.set_connected("multi");
    let post_reset = match sync.begin_list("multi", None, 50) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send after reset, got {other:?}"),
    };
    assert!(post_reset.token > last_token);
}

#[test]
fn sync_connection_cap_evicts_idle_lru_first_and_rejects_stale_tokens() {
    assert_eq!(PROMPT_HISTORY_MAX_CONNECTIONS, 64);
    let mut sync = PromptHistorySync::new();
    sync.set_connected("conn-00");
    let active_req = match sync.begin_list("conn-00", None, 1) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    for i in 1..PROMPT_HISTORY_MAX_CONNECTIONS {
        sync.set_connected(&format!("conn-{i:02}"));
    }
    // Refresh conn-01 so conn-02 becomes the oldest idle empty connection.
    assert!(sync.set_connected("conn-01").is_empty());

    sync.set_connected("conn-extra");
    assert_eq!(sync.connections.len(), PROMPT_HISTORY_MAX_CONNECTIONS);
    assert_eq!(
        sync.connection_state("conn-02"),
        PromptHistoryConnectionState::Disconnected
    );
    assert_eq!(
        sync.connection_state("conn-00"),
        PromptHistoryConnectionState::Connected
    );
    assert_eq!(
        sync.connection_state("conn-01"),
        PromptHistoryConnectionState::Connected
    );
    assert_eq!(
        sync.finish_list(active_req.token, 10),
        Some(PromptHistoryScope::new("conn-00", None))
    );

    // Connecting a new connection at capacity also enforces the cap.
    sync.set_connecting("conn-extra-2");
    assert_eq!(sync.connections.len(), PROMPT_HISTORY_MAX_CONNECTIONS);
    assert_eq!(
        sync.connection_state("conn-03"),
        PromptHistoryConnectionState::Disconnected
    );

    // When every connection holds a pending request, evict LRU and reject its stale token.
    let mut active = PromptHistorySync::new();
    let mut tokens = Vec::new();
    for i in 0..PROMPT_HISTORY_MAX_CONNECTIONS {
        let id = format!("p-{i:02}");
        active.set_connected(&id);
        let req = match active.begin_list(&id, None, 10) {
            PromptHistoryListDecision::Send(req) => req,
            other => panic!("expected Send, got {other:?}"),
        };
        tokens.push(req.token);
    }
    let last_token = *tokens.last().unwrap_or(&0);
    active.set_connected("p-overflow");
    assert_eq!(active.connections.len(), PROMPT_HISTORY_MAX_CONNECTIONS);
    assert_eq!(
        active.connection_state("p-00"),
        PromptHistoryConnectionState::Disconnected
    );
    assert_eq!(active.finish_list(tokens[0], 20), None);
    assert_eq!(active.fail_list(tokens[0], 20), None);

    active.set_connected("p-00");
    let retried = match active.begin_list("p-00", None, 30) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send on reconnect, got {other:?}"),
    };
    assert!(retried.token > last_token + 1);
    assert_eq!(active.finish_list(tokens[0], 40), None);
    assert_eq!(active.status("p-00", None), PromptHistoryStatus::Pending);
    assert_eq!(
        active.finish_list(retried.token, 50),
        Some(PromptHistoryScope::new("p-00", None))
    );
    assert_eq!(
        active.finish_list(tokens[2], 60),
        Some(PromptHistoryScope::new("p-02", None))
    );
}

#[test]
fn sync_scope_cap_evicts_non_pending_lru_first_and_bounds_connecting_adds() {
    assert_eq!(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION, 64);
    let mut sync = PromptHistorySync::new();
    sync.set_connected("c1");
    let mut tokens = Vec::new();
    for i in 0..PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION {
        let profile = format!("s-{i:02}");
        let req = match sync.begin_list("c1", Some(&profile), 10) {
            PromptHistoryListDecision::Send(req) => req,
            other => panic!("expected Send, got {other:?}"),
        };
        tokens.push(req.token);
    }
    assert!(sync.finish_list(tokens[5], 20).is_some());
    assert!(sync.finish_list(tokens[6], 20).is_some());
    // Touch s-05 while fresh so s-06 is the oldest non-pending scope.
    assert_eq!(
        sync.begin_list("c1", Some("s-05"), 30),
        PromptHistoryListDecision::Fresh
    );

    assert!(matches!(
        sync.begin_list("c1", Some("s-extra"), 40),
        PromptHistoryListDecision::Send(_)
    ));
    assert_eq!(
        sync.connections.get("c1").map(|c| c.scopes.len()),
        Some(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION)
    );
    assert_eq!(sync.status("c1", Some("s-06")), PromptHistoryStatus::Idle);
    assert_eq!(sync.status("c1", Some("s-05")), PromptHistoryStatus::Loaded);
    assert_eq!(
        sync.status("c1", Some("s-00")),
        PromptHistoryStatus::Pending
    );

    // Refreshing an existing stale scope updates in place without evicting another scope.
    assert!(matches!(
        sync.begin_list("c1", Some("s-05"), 20 + PROMPT_HISTORY_REFRESH_MS),
        PromptHistoryListDecision::Send(_)
    ));
    assert_eq!(
        sync.connections.get("c1").map(|c| c.scopes.len()),
        Some(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION)
    );
    assert_eq!(
        sync.status("c1", Some("s-00")),
        PromptHistoryStatus::Pending
    );

    // Distinct queued adds while connecting are also bounded per connection.
    sync.set_connecting("c2");
    for i in 0..(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION + 3) {
        let profile = format!("q-{i:02}");
        assert_eq!(
            sync.request_add("c2", Some(&profile), "draft"),
            PromptHistoryAddDecision::Queued
        );
    }
    assert_eq!(
        sync.connections.get("c2").map(|c| c.scopes.len()),
        Some(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION)
    );
    assert!(sync.queued_adds("c2", Some("q-00")).is_empty());
    assert!(sync.queued_adds("c2", Some("q-02")).is_empty());
    assert_eq!(sync.queued_adds("c2", Some("q-03")), &["draft".to_owned()]);
}

#[test]
fn sync_scope_cap_evicting_pending_rejects_stale_completion() {
    let mut sync = PromptHistorySync::new();
    sync.set_connected("c1");
    let mut tokens = Vec::new();
    for i in 0..PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION {
        let profile = format!("p-{i:02}");
        let req = match sync.begin_list("c1", Some(&profile), 10) {
            PromptHistoryListDecision::Send(req) => req,
            other => panic!("expected Send, got {other:?}"),
        };
        tokens.push(req.token);
    }
    let last_token = *tokens.last().unwrap_or(&0);
    let overflow = match sync.begin_list("c1", Some("p-overflow"), 20) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    assert_eq!(
        sync.connections.get("c1").map(|c| c.scopes.len()),
        Some(PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION)
    );
    assert!(overflow.token > last_token + 1);
    assert_eq!(sync.status("c1", Some("p-00")), PromptHistoryStatus::Idle);
    assert_eq!(sync.finish_list(tokens[0], 30), None);
    assert_eq!(sync.fail_list(tokens[0], 30), None);

    let retried = match sync.begin_list("c1", Some("p-00"), 40) {
        PromptHistoryListDecision::Send(req) => req,
        other => panic!("expected Send, got {other:?}"),
    };
    assert!(retried.token > overflow.token);
    assert_eq!(sync.finish_list(tokens[0], 50), None);
    assert_eq!(
        sync.status("c1", Some("p-00")),
        PromptHistoryStatus::Pending
    );
    assert_eq!(
        sync.finish_list(retried.token, 60),
        Some(PromptHistoryScope::new("c1", Some("p-00")))
    );
    assert_eq!(
        sync.finish_list(tokens[2], 70),
        Some(PromptHistoryScope::new("c1", Some("p-02")))
    );
}

#[test]
fn sync_set_connected_prunes_empty_drained_scopes_and_disconnect_removes_connection() {
    let mut sync = PromptHistorySync::new();
    sync.set_connecting("c1");
    assert_eq!(
        sync.request_add("c1", Some("add-only"), "hello"),
        PromptHistoryAddDecision::Queued
    );
    assert_eq!(
        sync.begin_list("c1", Some("list-only"), 10),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.begin_list("c1", Some("both"), 10),
        PromptHistoryListDecision::Queued
    );
    assert_eq!(
        sync.request_add("c1", Some("both"), "world"),
        PromptHistoryAddDecision::Queued
    );

    let flush = sync.set_connected("c1");
    assert_eq!(flush.lists.len(), 2);
    assert_eq!(flush.adds.len(), 2);
    assert_eq!(sync.connections.get("c1").map(|c| c.scopes.len()), Some(2));
    assert!(sync.scope_ref("c1", Some("add-only")).is_none());
    assert!(sync.scope_ref("c1", Some("list-only")).is_some());
    assert!(sync.scope_ref("c1", Some("both")).is_some());

    sync.set_connecting("c2");
    assert_eq!(
        sync.request_add("c2", None, "solo"),
        PromptHistoryAddDecision::Queued
    );
    let flush_c2 = sync.set_connected("c2");
    assert!(flush_c2.lists.is_empty());
    assert_eq!(flush_c2.adds.len(), 1);
    assert_eq!(sync.connections.get("c2").map(|c| c.scopes.len()), Some(0));
    assert_eq!(
        sync.connection_state("c2"),
        PromptHistoryConnectionState::Connected
    );

    sync.disconnect("c2");
    assert!(!sync.connections.contains_key("c2"));
    assert_eq!(
        sync.connection_state("c2"),
        PromptHistoryConnectionState::Disconnected
    );
}
