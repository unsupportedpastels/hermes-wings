use super::*;

fn online_client() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://qa.example.test".into(),
        token: "synthetic-token".into(),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn attach_session(client: &mut Client, stored: &str, runtime: &str, sub: &str) {
    client.chat = Chat::snapshot(&json!({
        "session_id": runtime,
        "stored_session_id": stored,
        "subscription_id": sub,
        "replay_epoch": "e1",
        "execution_generation": 1,
    }));
}

#[test]
fn close_last_tab_keeps_blank_tab_even_when_detach_channel_is_closed() {
    let (mut client, rx) = online_client();
    attach_session(&mut client, "s-1", "r-1", "sub-1");
    let first_view = client.view_id;

    // Closing the receiver forces `session.detach` to transition phase to Lost.
    drop(rx);
    client.close(0);

    assert_eq!(client.phase, Phase::Lost);
    assert_eq!(client.tabs.len(), 1);
    assert_eq!(client.selected, 0);
    assert_ne!(client.view_id, first_view);
    assert!(client.chat.stored.is_empty());
    assert!(client.draft.is_empty());
}

#[test]
fn park_primary_with_closed_detach_channel_inserts_blank_tab_without_rotating_existing() {
    let (mut client, mut rx) = online_client();
    attach_session(&mut client, "s-1", "r-1", "sub-1");
    client.draft = "keep-me".into();
    client.sessions.push(Session {
        id: "s-1".into(),
        busy: false,
        active_at: 1.0,
        title: "One".into(),
        detail: String::new(),
    });
    client.new_tab();
    attach_session(&mut client, "s-2", "r-2", "");
    client.new_tab();
    attach_session(&mut client, "s-3", "r-3", "");
    while rx.try_recv().is_ok() {}
    drop(rx);

    assert!(client.park_primary());
    assert_eq!(client.tabs.len(), 3);
    assert_eq!(client.selected, 0);
    assert!(client.tabs[0].chat.stored.is_empty());
    assert_eq!(client.tabs[1].chat.stored, "s-2");
    assert_eq!(client.tabs[2].chat.stored, "s-3");
    assert!(client.has_parked_draft());
}

#[test]
fn close_guards_protected_and_oob_and_tracks_selected_index() {
    let (mut client, _rx) = online_client();
    attach_session(&mut client, "s-1", "r-1", "");
    client.new_tab();
    attach_session(&mut client, "s-2", "r-2", "");
    client.chat.busy = true;
    client.new_tab();
    attach_session(&mut client, "s-3", "r-3", "");
    client.select(1);

    client.close(99);
    assert_eq!(client.tabs.len(), 3);

    client.close(1);
    assert_eq!(client.tabs.len(), 3);
    assert!(!client.error.is_empty());

    // Closing a tab before the selected tab shifts `selected` down cleanly.
    client.close(0);
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 0);
    assert_eq!(client.chat.stored, "s-2");

    // Closing after the selected tab leaves `selected` unchanged.
    client.close(1);
    assert_eq!(client.tabs.len(), 1);
    assert_eq!(client.selected, 0);

    // Force-closing the protected last tab replaces it with a fresh blank tab.
    client.close_confirmed(0);
    assert_eq!(client.tabs.len(), 1);
    assert_eq!(client.selected, 0);
    assert!(client.chat.stored.is_empty());
    assert!(!client.chat.busy);
}

#[test]
fn open_session_in_new_tab_dedups_within_slot_and_allows_other_agents() {
    let (mut client, mut rx) = online_client();
    client.set_agents_for_test(vec!["default".into(), "lab".into()]);
    attach_session(&mut client, "s-1", "r-1", "");
    while rx.try_recv().is_ok() {}

    assert!(!client.open_session_in_new_tab("default", ""));
    assert!(client.open_session_in_new_tab("default", "s-2"));
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 1);
    assert_eq!(client.chat.stored, "s-2");

    // Re-opening s-1 (stored or runtime id) focuses tab 0 instead of duplicating.
    client.tabs[0].unread = true;
    assert!(client.open_session_in_new_tab("default", "s-1"));
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 0);
    assert!(!client.tabs[0].unread);

    client.select(1);
    assert!(client.open_session_in_new_tab("default", "r-1"));
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 0);

    // Re-opening a session whose first resume is still in flight also dedups.
    assert!(client.open_session_in_new_tab("default", "s-2"));
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.selected, 1);

    // Same stored id on a different agent profile opens its own slot's tab.
    assert!(client.open_session_in_new_tab("lab", "s-1"));
    assert_eq!(client.tabs.len(), 3);
    assert_eq!(client.selected, 2);
    assert_eq!(client.tabs[2].profile, "lab");
    assert_ne!(client.tabs[2].slot, client.tabs[0].slot);
}

#[test]
fn new_tab_select_and_set_tab_unread_behave_cleanly() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut offline = Client::new(tx);
    offline.new_tab();
    assert_eq!(offline.tabs.len(), 1);

    let (mut client, mut rx) = online_client();
    client.set_agents_for_test(vec!["default".into(), "lab".into()]);
    attach_session(&mut client, "s-1", "r-1", "");
    assert!(client.open_session_in_new_tab("lab", "s-1"));
    while rx.try_recv().is_ok() {}
    client.select(0);
    client.select(42);
    assert_eq!(client.selected, 0);

    client.set_tab_unread("lab", "s-1", true);
    assert!(!client.tabs[0].unread);
    assert!(client.tabs[1].unread);
    assert!(!client.session_extras.get("s-1").is_some_and(|e| e.unread));

    client.select(1);
    assert!(!client.tabs[1].unread);
    assert!(client.session_extras.get("s-1").is_some_and(|e| e.unread));

    client.set_tab_unread("default", "s-1", true);
    assert!(client.tabs[0].unread);
    assert!(!client.tabs[1].unread);
    client.set_tab_unread("default", "s-1", false);
    assert!(!client.tabs[0].unread);
}

fn push_queued(client: &mut Client, text: &str) {
    client.queue.entries.push(queue::QueuedPrompt {
        id: "q-1".into(),
        text: text.into(),
        attachments: Vec::new(),
        expanded: false,
        reply_to: None,
    });
}

#[test]
fn open_session_in_place_preserves_creating_and_queued_tabs_and_prunes_pending() {
    let (mut client, mut rx) = online_client();
    client.creating = Some("unsent create".into());
    client.open_session_in_place("s-2");
    assert_eq!(client.tabs.len(), 2);
    assert_eq!(client.tabs[0].creating.as_deref(), Some("unsent create"));
    while rx.try_recv().is_ok() {}

    client.new_tab();
    client.creating_slash = Some("/status".into());
    assert!(client.protected(&client.tabs[client.selected]));
    client.open_session_in_place("s-3");
    assert_eq!(client.tabs.len(), 4);
    assert_eq!(client.tabs[2].creating_slash.as_deref(), Some("/status"));
    while rx.try_recv().is_ok() {}

    client.new_tab();
    attach_session(&mut client, "s-4", "r-4", "");
    push_queued(&mut client, "queued follow-up");
    client.open_session_in_place("s-5");
    assert_eq!(client.tabs.len(), 6);
    assert_eq!(client.tabs[4].queue.entries.len(), 1);
    while rx.try_recv().is_ok() {}

    // Replacing a loading (non-protected-draft) tab in place prunes its stale pending Resume.
    let loading_view = client.view_id;
    assert!(client.opening_tab(loading_view));
    client.open_session_in_place("s-6");
    assert_eq!(client.tabs.len(), 6);
    assert!(!client.opening_tab(loading_view));
    assert!(
        client
            .pending
            .values()
            .all(|p| p.owner != Some(loading_view))
    );
}

#[test]
fn notify_never_auto_drains_while_busy_or_opening() {
    let (mut client, mut rx) = online_client();
    attach_session(&mut client, "s-1", "r-1", "sub-1");
    client.chat.busy = true;
    push_queued(&mut client, "after turn");
    client.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.info",
            "session_id": "r-1",
            "subscription_id": "sub-1",
            "replay_epoch": "e1",
            "seq": 2,
            "payload": {"title": "Still busy"}
        }),
    });
    assert_eq!(client.queue.entries.len(), 1);

    client.chat.busy = false;
    client.refresh_chat();
    assert!(client.opening_tab(client.view_id));
    while rx.try_recv().is_ok() {}
    client.notify(json!({
        "type": "message.complete",
        "session_id": "r-1",
        "subscription_id": "sub-1",
        "replay_epoch": "e1",
        "seq": 3,
        "payload": {"text": "done"}
    }));
    assert_eq!(client.queue.entries.len(), 1);
    let sent_submit = std::iter::from_fn(|| rx.try_recv().ok())
        .any(|c| matches!(c, Command::Rpc { method, .. } if method == "session.prompt"));
    assert!(!sent_submit);
}

#[test]
fn reopen_ignores_closed_tab_whose_slot_no_longer_exists() {
    let (mut client, _rx) = online_client();
    client.closed.push(ClosedTab {
        view: 0,
        before: None,
        workspace_mode: WorkspaceMode::Sessions,
        bot_root: None,
        slot: 999,
        parked: false,
        draft_directory: None,
        lookup: String::new(),
        stored: "s-gone".into(),
        draft: "lost".into(),
        draft_key: String::new(),
        profile: "gone".into(),
        files: attachments::Files::default(),
        by_user: true,
        unsent: queue::Unsent::default(),
        model: Model::default(),
        effort: None,
    });
    client.reopen();
    assert_eq!(client.tabs.len(), 1);
    assert!(client.chat.stored.is_empty());
    assert_eq!(client.closed.len(), 1);
}

#[test]
fn sessions_install_snapshot_guards_scope_and_stale_same_epoch() {
    let (mut client, _rx) = online_client();
    client.chat = Chat::snapshot(&json!({
        "session_id": "r-1",
        "stored_session_id": "s-1",
        "subscription_id": "sub-1",
        "replay_epoch": "e1",
        "execution_generation": 5,
        "revision": 4,
        "title": "Fresh"
    }));
    // Stale generation in same epoch is ignored while keeping the live subscription.
    client.install_snapshot(
        &json!({
            "session_id": "r-1",
            "stored_session_id": "s-1",
            "subscription_id": "sub-old",
            "replay_epoch": "e1",
            "execution_generation": 3,
            "revision": 4,
            "title": "Stale"
        }),
        false,
    );
    assert_eq!(client.chat.title, "Fresh");
    assert_eq!(client.chat.subscription, "sub-1");
    assert!(!client.retry);

    // Stale revision when detached (no subscription) marks retry instead of stranding.
    client.chat.subscription.clear();
    client.install_snapshot(
        &json!({
            "session_id": "r-1",
            "stored_session_id": "s-1",
            "subscription_id": "sub-old",
            "replay_epoch": "e1",
            "execution_generation": 5,
            "revision": 2,
            "title": "StaleRev"
        }),
        false,
    );
    assert!(client.retry);
    assert_eq!(client.chat.title, "Fresh");

    // Foreign profile nested under `info.usage` is rejected.
    client.install_snapshot(
        &json!({
            "session_id": "r-2",
            "stored_session_id": "s-2",
            "replay_epoch": "e2",
            "info": {"usage": {"profile": "other"}}
        }),
        false,
    );
    assert!(client.chat.id.is_empty());
}

#[test]
fn sessions_apply_list_guards_stale_revision_failed_stored_and_token_overflow() {
    let (mut client, mut rx) = online_client();
    client.list(false);
    let rev = client.sidebar_revision;
    let stored_id = rev;
    let live_id = rev + 1;
    while rx.try_recv().is_ok() {}

    client.apply_session_list(
        rev - 1,
        false,
        &json!({"sessions": [{"id": "stale", "title": "Stale"}]}),
    );
    assert!(client.sessions.is_empty());
    assert!(!client.list_settled);

    client.event(Event::Result {
        id: stored_id,
        result: Ok(json!({"sessions": [{
            "id": "s-1",
            "title": "Kept",
            "input_tokens": u64::MAX,
            "output_tokens": 10
        }]})),
    });
    client.event(Event::Result {
        id: live_id,
        result: Ok(json!({"sessions": []})),
    });
    assert_eq!(client.sessions.len(), 1);
    assert_eq!(client.session_extras["s-1"].tokens, u64::MAX);

    // If stored fails first, trailing live reply must not wipe cached stored sessions.
    client.list(false);
    let rev2 = client.sidebar_revision;
    client.event(Event::Result {
        id: rev2,
        result: Err("boom".into()),
    });
    client.event(Event::Result {
        id: rev2 + 1,
        result: Ok(json!({"sessions": []})),
    });
    assert_eq!(client.sessions.len(), 1);
    assert_eq!(client.sessions[0].id, "s-1");
}

#[test]
fn sessions_apply_models_catalog_updates_all_tabs_in_slot() {
    let (mut client, _rx) = online_client();
    attach_session(&mut client, "s-1", "r-1", "sub-1");
    let first_view = client.view_id;
    client.new_tab();
    attach_session(&mut client, "s-2", "r-2", "sub-2");
    client.apply_models_catalog(&json!({
        "profile": "default",
        "provider": "nous",
        "providers": [{
            "slug": "nous",
            "name": "Nous",
            "models": ["m1"],
            "plan_usage": {
                "kind": "usage_window",
                "gauges": [{"label": "day", "left_fraction": 0.25}]
            }
        }]
    }));
    assert_eq!(
        client.status_metrics_for(first_view).plan_label.as_deref(),
        Some("Today 75%")
    );
    assert_eq!(
        client.status_metrics().plan_label.as_deref(),
        Some("Today 75%")
    );
}

#[test]
fn apply_models_catalog_keeps_all_configured_providers_without_truncation() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.chat.id = "sess-1".into();
    c.load_models_refresh(true);
    let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
        panic!("expected model.options RPC");
    };
    assert_eq!(method, "model.options");
    assert_eq!(
        params,
        json!({"explicit_only": true, "refresh": true, "session_id": "sess-1", "profile": "default"})
    );
    let nous_models: Vec<String> = (1..=12).map(|i| format!("nous/model-{i:02}")).collect();
    c.apply_models_catalog(&json!({
        "profile": "default", "provider": "gemini", "model": "gemini-synth-1",
        "providers": [
            {"slug": "nous", "name": "Nous Portal", "models": nous_models, "unavailable_models": ["nous/model-12"],
             "pricing": {"nous/model-01": {"input": "1", "output": "2", "discount_percent": 1u64 << 32}}},
            {"slug": "gemini", "name": "Google AI", "models": ["gemini-synth-1", "gemini-synth-2"]},
            {"slug": "openai-api", "name": "OpenAI API", "models": ["gpt-synth"]},
            {"slug": "anthropic", "name": "Anthropic", "models": ["claude-synth"]},
            {"slug": "openrouter", "name": "", "models": ["or/synth"]},
            {"slug": "custom:proxy", "name": "Proxy", "models": ["proxy-m"]},
            {"slug": "empty-skeleton", "name": "Empty", "models": []},
            {"slug": "", "name": "Missing Slug", "models": ["skip-me"]}
        ]
    }));
    let slugs: Vec<&str> = c.model_catalog.iter().map(|p| p.slug.as_str()).collect();
    assert_eq!(
        slugs,
        [
            "nous",
            "gemini",
            "openai-api",
            "anthropic",
            "openrouter",
            "custom:proxy"
        ]
    );
    assert_eq!(c.model_catalog[0].models.len(), 11);
    assert_eq!(
        c.model_catalog[0].pricing["nous/model-01"].discount_percent,
        Some(u32::MAX)
    );
    assert_eq!(c.model_catalog[4].name, "openrouter");
    assert_eq!(c.models.len(), 17);
    assert_eq!(
        c.default_model.label(),
        Model {
            provider: "gemini".into(),
            model: "gemini-synth-1".into()
        }
        .label()
    );
    c.apply_models_catalog(
        &json!({"profile": "other", "providers": [{"slug": "nous", "models": ["foreign"]}]}),
    );
    assert_eq!(c.model_catalog.len(), 6);
}

#[test]
fn sessions_expire_unknown_slot_query_cap_models_refresh_and_todo_merge() {
    let (mut c, mut rx) = online_client();
    c.draft = "hi".into();
    c.send();
    let Command::Rpc { id: create_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(!c.expire_create(999, create_id));
    assert!(c.expire_create(0, create_id));

    // Search query is capped at 200 UTF-8 characters (`gateway/session_listing.py`).
    c.pending.clear();
    c.search = format!("  {}  ", "é".repeat(250));
    c.list(false);
    let Command::Rpc { params, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(params["query"].as_str().unwrap().chars().count(), 200);
    while rx.try_recv().is_ok() {}

    // `load_models_refresh(true)` retires earlier pending `Action::Models`.
    c.load_models();
    let Command::Rpc { id: old_m, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.load_models_refresh(true);
    let Command::Rpc { id: new_m, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(!c.pending.contains_key(&old_m) && c.pending.contains_key(&new_m));
    c.event(Event::Result {
        id: new_m,
        result: Ok(json!({"providers": [{"slug": "fresh", "models": ["m"]}]})),
    });
    c.event(Event::Result {
        id: old_m,
        result: Ok(json!({"providers": [{"slug": "stale", "models": ["m"]}]})),
    });
    assert_eq!(c.model_catalog[0].slug, "fresh");

    // Same-session snapshot applies newer `todo_state`, clears `pending_action`, and ignores OOB `active_user`.
    attach_session(&mut c, "s-1", "r-1", "sub-1");
    c.chat.status_stack.control.pending_action = Some("goal.pause".into());
    c.chat.queued_submission = true;
    c.chat.admission = "adm-1".into();
    c.chat.active_user = Some(99);
    c.install_snapshot(&json!({
        "session_id": "r-1", "stored_session_id": "s-1", "subscription_id": "sub-2",
        "replay_epoch": "e1", "execution_generation": 2, "revision": 2, "running": false,
        "pending": [{"status": "queued", "admission_id": "adm-1"}],
        "todo_state": {"revision": 3, "todos": [{"id": "1", "content": "Updated", "status": "completed"}]}
    }), false);
    assert_eq!(c.chat.status_stack.control.pending_action, None);
    assert_eq!(c.chat.status_stack.retained_todos.len(), 1);
    assert_eq!(c.chat.status_stack.retained_todos[0].content, "Updated");

    // Foreign top-level `usage` or `todo_state` is rejected.
    c.install_snapshot(
        &json!({"session_id": "r-x", "usage": {"profile": "other"}}),
        false,
    );
    assert!(c.chat.id.is_empty() && c.retry);
    c.retry = false;
    c.install_snapshot(
        &json!({"session_id": "r-y", "todo_state": {"profile": "other"}}),
        false,
    );
    assert!(c.chat.id.is_empty() && c.retry);
}

#[test]
fn workspace_routing_select_reopen_reclaim_notify_scope_and_early_cap() {
    let (mut c, mut rx) = online_client();
    attach_session(&mut c, "s-1", "r-1", "sub-1");
    c.tabs[0].unread = true;
    // `open_session` inside `with_tab` must open into the new tab, not overwrite tab 0.
    c.with_tab(0, |client| client.open_session("s-2"));
    assert_eq!(c.tabs.len(), 2);
    assert_eq!(c.tabs[0].chat.stored, "s-1");
    assert_eq!(c.tabs[1].chat.stored, "s-2");
    assert_eq!(c.selected, 1);
    assert!(
        c.tabs[0].unread,
        "select inside with_tab must not clear routed tab's unread"
    );

    // `reopen` for an already-open tab on another slot does not append a spurious blank tab.
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.open_session_in_new_tab("lab", "s-lab"));
    let lab_slot = c.tabs[2].slot;
    c.select(0);
    c.parked.get_mut(&lab_slot).unwrap().phase = Phase::Online;
    c.closed.push(ClosedTab {
        view: 0,
        before: None,
        workspace_mode: WorkspaceMode::Sessions,
        bot_root: None,
        slot: lab_slot,
        parked: false,
        draft_directory: None,
        lookup: String::new(),
        stored: "s-lab".into(),
        draft: String::new(),
        draft_key: String::new(),
        profile: "lab".into(),
        files: attachments::Files::default(),
        by_user: true,
        unsent: queue::Unsent::default(),
        model: Model::default(),
        effort: None,
    });
    let tabs_before = c.tabs.len();
    c.reopen();
    assert_eq!(c.tabs.len(), tabs_before);
    assert_eq!(c.tabs[c.selected].chat.stored, "s-lab");

    // `refresh_chat` and `session.reclaimed` clear dropped pending control/steer/slash state.
    c.select(0);
    c.queue.steering_ids.push("q1".into());
    c.chat.status_stack.control.pending_action = Some("goal.pause".into());
    c.refresh_chat();
    assert!(c.queue.steering_ids.is_empty());
    assert_eq!(c.chat.status_stack.control.pending_action, None);
    while rx.try_recv().is_ok() {}
    c.pending.clear();
    c.queue.steering_ids.push("q2".into());
    c.chat.status_stack.control.pending_action = Some("loop.stop".into());
    c.slash.message = "Looking up commands…";
    let seed_suggestion = |c: &mut Client| {
        let ps = &mut c.chat.prompt_suggestion;
        ps.note_start(&json!({"turn_id": "t-1"}));
        ps.note_complete();
        ps.note_suggestion(&json!({"turn_id": "t-1", "text": "next"}));
        assert_eq!(ps.offered(false, false, false), Some("next"));
    };
    seed_suggestion(&mut c);
    c.notify(json!({"type": "session.reclaimed", "session_id": "r-1", "subscription_id": "sub-1"}));
    assert!(c.queue.steering_ids.is_empty() && c.slash.message.is_empty());
    assert_eq!(c.chat.status_stack.control.pending_action, None);
    assert!(
        c.chat
            .prompt_suggestion
            .offered(false, false, false)
            .is_none()
    );
    assert!(c.chat.prompt_suggestion.turn_id.is_none());
    seed_suggestion(&mut c);
    c.failed(Action::Resume, "boom");
    assert!(
        c.chat
            .prompt_suggestion
            .offered(false, false, false)
            .is_none()
    );
    assert!(c.chat.prompt_suggestion.turn_id.is_none());

    // Foreign `payload.info.usage` on `session.info` is dropped.
    attach_session(&mut c, "s-1", "r-1", "sub-1");
    c.notify(json!({
        "type": "session.info", "session_id": "r-1", "subscription_id": "sub-1", "seq": 9,
        "payload": {"title": "Spoof", "info": {"usage": {"profile": "other"}}}
    }));
    assert_ne!(c.chat.title, "Spoof");

    // `early` buffer is bounded while a resume is in flight, and `park_primary`/`with_tab` guard empty/OOB.
    c.retry = false;
    c.refresh_chat();
    while rx.try_recv().is_ok() {}
    c.route_frame(
        Event::Request {
            id: json!("req-0"),
            method: "approval".into(),
            params: json!({"session_id": "r-1"}),
        },
        c.next_id,
    );
    for i in 0..4100 {
        c.route_frame(Event::Notification { method: "event".into(), params: json!({"type": "notice", "session_id": "r-1", "payload": {"message": i.to_string()}}) }, c.next_id);
    }
    assert_eq!(c.early.len(), 4096);
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok()).any(
            |cmd| matches!(cmd, Command::Reply { id, result: Err(_) } if id == json!("req-0"))
        )
    );
    c.with_tab(999, |_| panic!("oob with_tab"));
    c.tabs.clear();
    assert!(!c.park_primary());
}

#[test]
fn archiving_forgets_attachment_and_resumes_when_reselected() {
    let (mut c, mut rx) = online_client();
    attach_session(&mut c, "stored-1", "run-1", "sub-1");
    c.tabs[0].chat.seq = 5;
    c.new_tab();
    attach_session(&mut c, "stored-2", "run-2", "sub-2");
    assert_eq!(c.selected, 1);
    while rx.try_recv().is_ok() {}

    // `archived: false` and stale `seq` leave the attachment intact.
    for params in [
        json!({
            "type": "session.updated",
            "session_id": "run-1",
            "seq": 3,
            "payload": {"session_id": "run-1", "operation": "sidebar", "archived": true}
        }),
        json!({
            "type": "session.updated",
            "session_id": "run-1",
            "seq": 6,
            "payload": {"session_id": "run-1", "operation": "sidebar", "archived": false}
        }),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
    }
    assert_eq!(c.tabs[0].chat.subscription, "sub-1");
    assert!(rx.try_recv().is_err());

    // `archived: true` clears the parked attachment without immediately calling session.resume
    // (which would unpark it and trigger billed background turns) or flipping `retry` into error.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.updated",
            "session_id": "run-1",
            "seq": 7,
            "payload": {"session_id": "run-1", "operation": "sidebar", "archived": true}
        }),
    });
    assert!(
        c.tabs[0].chat.subscription.is_empty(),
        "archive must clear the socket attachment"
    );
    assert!(!c.tabs[0].retry, "archive is not an error state");
    assert!(
        rx.try_recv().is_err(),
        "archive must not immediately resume the chat"
    );

    // Switching back to the open tab resumes it once so it does not stay parked/silent.
    c.select(0);
    c.open_session("stored-1");
    let resumes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "session.resume"))
        .collect();
    assert_eq!(resumes.len(), 1, "reselecting parked tab resumes once");
    assert!(!c.tabs[0].archived_parked);

    // Re-attaching then archiving by stored id on the active tab: reopening triggers resume,
    // and closing a parked tab sends no stale `session.detach`.
    c.pending.clear();
    attach_session(&mut c, "stored-1", "run-1", "sub-1b");
    while rx.try_recv().is_ok() {}
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.updated",
            "payload": {"session_id": "stored-1", "operation": "sidebar", "archived": true}
        }),
    });
    assert!(c.tabs[0].chat.subscription.is_empty());
    c.open_session("stored-1");
    let resumes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "session.resume"))
        .collect();
    assert_eq!(resumes.len(), 1, "reopening active parked tab resumes once");
    c.tabs[1].chat.subscription.clear();
    c.tabs[1].archived_parked = true;
    c.close(1);
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .all(|cmd| !matches!(cmd, Command::Rpc { method, .. } if method == "session.detach")),
        "closing a parked tab sends no stale session.detach"
    );
}
