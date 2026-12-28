use super::*;
use crate::globals::register_globals;
use crate::prefs::SHARED_UI_PREFS_KEY;
use crate::workspace::sounds_glue::{
    DEFAULT_APPROVAL_BODY, MAX_SEEN_PROMPTS, ObservedPrompt, PromptTracker, SEED_QUIET_MS,
    SoundsTracker, TabRunSnapshot, TurnTransitions, build_prompt_request,
};
use crate::{APP_DISPLAY_NAME, RuntimeOptions, install_test_guards};
use gpui::{SharedString, SystemNotificationResponse, TestAppContext};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_protocol::core::{ApprovalKind, Client, Question};

const TEST_APP_ID: &str = "ai.nousresearch.hermes.wings";

fn bg_ctx(active: Option<&str>) -> NotifyWindowContext {
    NotifyWindowContext {
        window_active: false,
        window_visible: true,
        active_profile: None,
        active_session_id: active.map(str::to_owned),
    }
}

fn fg_ctx(active: Option<&str>) -> NotifyWindowContext {
    NotifyWindowContext {
        window_active: true,
        window_visible: true,
        active_profile: None,
        active_session_id: active.map(str::to_owned),
    }
}

fn live_approval_window(
    cx: &mut TestAppContext,
    gen_id: u64,
    prompt_id: &str,
) -> (
    WindowHandle<WingsWorkspace>,
    UnboundedReceiver<Command>,
    Decision,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.notification_generation = gen_id;
    client.phase = Phase::Online;
    let tab = &mut client.tabs[0];
    (tab.chat.id, tab.chat.stored, tab.chat.generation) = ("s1".into(), "s1".into(), 4);
    tab.chat.questions.push_back(Question {
        id: json!(prompt_id),
        generation: Some(4),
        approval: true,
        data: json!({
            "kind": "command",
            "command": "echo hi",
            "description": "Run echo",
            "choices": ["once", "deny"]
        }),
        answer: String::new(),
        answers: Value::Null,
        waiting: false,
    });
    while rx.try_recv().is_ok() {}
    let dec = client.tabs[0].approval_cards()[0].decision.clone();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.connection_generation = gen_id;
        ws.live.last_timeline_rev = None;
        ws.project_client_now(cx);
        install_notification_response_handler(cx);
    })
    .unwrap();
    while rx.try_recv().is_ok() {}
    (win, rx, dec)
}

fn drain_approval_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<Value> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } if method == "approval.respond" => Some(params),
            _ => None,
        })
        .collect()
}

fn seed_approval_route(
    cx: &mut TestAppContext,
    win: WindowHandle<WingsWorkspace>,
    tag: &str,
    approval_id: &str,
    decision: Option<Decision>,
    gen_id: u64,
    from_webview: bool,
) {
    cx.update(|cx| {
        cx.update_default_global::<NativeNotifyState, _>(|st, _| {
            st.pending_routes.insert(
                tag.to_owned(),
                PendingNotifyRoute {
                    seq: 1,
                    kind: NativeNotifyKind::Approval,
                    window_id: Some(win.window_id()),
                    profile: None,
                    slot: None,
                    view_id: None,
                    session_id: Some("s1".into()),
                    focus_session_id: None,
                    approval_id: Some(approval_id.into()),
                    approval_decision: decision,
                    activate: None,
                    action_activates: HashMap::new(),
                    connection_generation: gen_id,
                    from_webview,
                },
            );
        });
    });
}

#[test]
fn suppression_flags_are_independent() {
    assert!(!is_suppressed(false, false, false, false));
    assert!(is_suppressed(true, false, false, false));
    assert!(is_suppressed(false, true, false, false));
    assert!(is_suppressed(false, false, true, false));
    assert!(is_suppressed(false, false, false, true));
}

#[gpui::test]
fn dispatch_suppressed_under_guards_and_state_preset(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("empty".into()),
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, window, cx| {
        assert!(notifications_suppressed(ws));
        let payload = json!({ "kind": "plugin", "title": "Hi", "body": "World", "global": true });
        assert!(!dispatch_from_bridge(ws, &payload, window, cx));
        let mut req = NativeNotifyRequest::new(NativeNotifyKind::Approval, "Need ok", "Check");
        req.session_id = Some("other".into());
        assert!(!dispatch_request(ws, req, window, cx));
        let st = cx.default_global::<NativeNotifyState>();
        assert!(st.pending_routes.is_empty());
        assert!(!st.attention_requested);
    })
    .unwrap();
    assert!(cx.shown_system_notifications().is_empty());
}

#[test]
fn policy_matrix_covers_attention_completion_global_and_other_kinds() {
    use NativeNotifyKind as K;
    let mut st = NativeNotifyState::default();
    st.note_session("tracked");
    let hidden = NotifyWindowContext {
        window_active: true,
        window_visible: false,
        active_profile: None,
        active_session_id: Some("s1".into()),
    };

    for kind in [K::Approval, K::Input] {
        assert!(!st.should_fire(kind, false, Some("s1"), &fg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("s2"), &fg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("s1"), &fg_ctx(None)));
        assert!(!st.should_fire(kind, false, None, &fg_ctx(None)));
        assert!(st.should_fire(kind, false, Some("s1"), &bg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("s1"), &hidden));
    }

    for kind in [K::TurnDone, K::TurnError] {
        assert!(!st.should_fire(kind, false, Some("s1"), &fg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("s1"), &bg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("tracked"), &bg_ctx(Some("s1"))));
        assert!(!st.should_fire(kind, false, Some("cron-bot"), &bg_ctx(Some("s1"))));
        assert!(!st.should_fire(kind, false, None, &bg_ctx(Some("s1"))));
    }

    for kind in [K::BackgroundDone, K::Inbox, K::Credits, K::Plugin] {
        assert!(!st.should_fire(kind, true, None, &fg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, true, None, &bg_ctx(Some("s1"))));
        assert!(st.should_fire(kind, false, Some("s1"), &bg_ctx(Some("s1"))));
        assert!(!st.should_fire(kind, false, Some("s2"), &bg_ctx(Some("s1"))));
        assert!(!st.should_fire(kind, false, None, &bg_ctx(Some("s1"))));
    }
}

#[test]
fn prefs_parsing_and_kind_gating() {
    use NativeNotifyKind as K;
    let obj = json!({ "enabled": true, "kinds": { "turnDone": false, "plugin": false } });
    let prefs = parse_prefs_value(&obj).expect("parse obj");
    assert!(prefs.is_kind_enabled(K::Approval));
    assert!(!prefs.is_kind_enabled(K::TurnDone));
    assert!(!prefs.is_kind_enabled(K::Plugin));

    let encoded = json!(r#"{"enabled":false,"kinds":{"approval":true}}"#);
    let disabled = parse_prefs_value(&encoded).expect("parse str");
    assert!(!disabled.is_kind_enabled(K::Approval));

    assert_eq!(
        parse_prefs_value(&Value::Null),
        Some(NativeNotifyPrefs::default())
    );
    assert!(parse_prefs_value(&json!("not-json")).is_none());
    assert!(parse_prefs_value(&json!(42)).is_none());

    let mut raw = Map::new();
    raw.insert(
        SHARED_UI_PREFS_KEY.into(),
        json!({ NATIVE_NOTIFY_PREF_KEY: r#"{"enabled":true,"kinds":{"credits":false}}"# }),
    );
    let loaded = load_prefs_from_raw(&raw);
    assert!(!loaded.is_kind_enabled(K::Credits));
    assert!(loaded.is_kind_enabled(K::Inbox));

    let st = NativeNotifyState {
        prefs,
        ..Default::default()
    };
    assert!(!st.should_fire(K::TurnDone, false, Some("s1"), &bg_ctx(Some("s1"))));
}

#[test]
fn lru_bounds_at_100_and_refreshes_recency() {
    let mut st = NativeNotifyState::default();
    for i in 0..MAX_TRACKED_SESSIONS {
        st.note_session(&format!("s{i}"));
    }
    assert_eq!(st.tracked_sessions.len(), MAX_TRACKED_SESSIONS);
    st.note_session("s0");
    st.note_session("s100");
    assert_eq!(st.tracked_sessions.len(), MAX_TRACKED_SESSIONS);
    assert!(st.is_tracked("s0"));
    assert!(!st.is_tracked("s1"));
    assert!(st.is_tracked("s100"));

    st.note_session("   ");
    st.note_session("bad\nid");
    st.note_session(&"x".repeat(300));
    assert_eq!(st.tracked_sessions.len(), MAX_TRACKED_SESSIONS);
}

#[test]
fn dedupe_coalesce_and_map_bounds() {
    let mut st = NativeNotifyState::default();
    let t0 = Instant::now();
    let ctx = bg_ctx(Some("s1"));

    let make = |key: Option<&str>, ttl: Option<u64>, sid: &str| {
        let mut r = NativeNotifyRequest::new(NativeNotifyKind::Plugin, "T", "B");
        r.global = true;
        r.session_id = Some(sid.into());
        r.coalesce_key = key.map(str::to_owned);
        r.coalesce_ttl_ms = ttl;
        r
    };

    assert!(
        st.prepare_notification(make(None, None, "s1"), &ctx, 1, None, &[], t0)
            .is_some()
    );
    let t_in = t0 + Duration::from_millis(DEFAULT_COALESCE_TTL_MS - 1);
    assert!(
        st.prepare_notification(make(None, None, "s1"), &ctx, 1, None, &[], t_in)
            .is_none()
    );
    let t_out = t0 + Duration::from_millis(DEFAULT_COALESCE_TTL_MS);
    assert!(
        st.prepare_notification(make(None, None, "s1"), &ctx, 1, None, &[], t_out)
            .is_some()
    );

    let k = Some("shared-key");
    assert!(
        st.prepare_notification(make(k, Some(5_000), "a"), &ctx, 1, None, &[], t_out)
            .is_some()
    );
    assert!(
        st.prepare_notification(
            make(k, Some(5_000), "b"),
            &ctx,
            1,
            None,
            &[],
            t_out + Duration::from_millis(4_999)
        )
        .is_none()
    );
    assert!(
        st.prepare_notification(
            make(k, Some(0), "b"),
            &ctx,
            1,
            None,
            &[],
            t_out + Duration::from_millis(5_000)
        )
        .is_some()
    );
    assert!(
        st.prepare_notification(
            make(Some("huge"), Some(u64::MAX), "c"),
            &ctx,
            1,
            None,
            &[],
            t_out
        )
        .is_some()
    );

    for i in 0..400 {
        let mut r = make(Some(&format!("flood-{i}")), Some(60_000), "s1");
        r.tag = Some(format!("tag-{i}"));
        let _ = st.prepare_notification(r, &ctx, 1, None, &[], t_out);
        assert!(st.dedupe.len() <= MAX_DEDUPE_ENTRIES);
        assert!(st.pending_routes.len() <= MAX_PENDING_ROUTES);
    }
    assert_eq!(st.dedupe.len(), MAX_DEDUPE_ENTRIES);
    assert_eq!(st.pending_routes.len(), MAX_PENDING_ROUTES);
}

#[test]
fn sanitization_redacts_secrets_strips_controls_and_caps_lengths() {
    let secrets = ["tok-card-77", "tok-conn-88"];
    let raw_title = "Hi\x00 \x1b[31mred\x1b[0m\u{202e}\r\n\tBearer gw-secret-99 tok-card-77";
    let title = sanitize_title(raw_title, &secrets);
    for forbidden in [
        "\x00",
        "\x1b",
        "\u{202e}",
        "\r",
        "\n",
        "\t",
        "gw-secret-99",
        "tok-card-77",
    ] {
        assert!(
            !title.contains(forbidden),
            "title leaked {forbidden:?}: {title:?}"
        );
    }
    assert_eq!(
        sanitize_title(&"a".repeat(200), &[]).chars().count(),
        MAX_TITLE_CHARS
    );
    assert!(sanitize_title(&"a".repeat(200), &[]).ends_with('…'));

    let raw_body =
        "line1 tok-conn-88\r\n\r\nline2 https://u:pw@ex.test/p?token=abc\x00\x1b[1m\n\u{2066}line3";
    let body = sanitize_body(raw_body, &secrets);
    assert!(body.contains('\n'));
    assert!(!body.contains("\n\n"));
    for forbidden in [
        "tok-conn-88",
        "pw",
        "token=abc",
        "\x00",
        "\x1b",
        "\u{2066}",
        "\r",
    ] {
        assert!(
            !body.contains(forbidden),
            "body leaked {forbidden:?}: {body:?}"
        );
    }
    assert_eq!(
        sanitize_body(&"b".repeat(800), &[]).chars().count(),
        MAX_BODY_CHARS
    );
    assert_eq!(
        truncate_session_name(&"c".repeat(150), &[]).chars().count(),
        MAX_SESSION_NAME_CHARS
    );

    let long_a = format!("{}-a", "t".repeat(200));
    let long_b = format!("{}-b", "t".repeat(200));
    let ta = build_tag(NativeNotifyKind::Approval, Some(&long_a), 1);
    let tb = build_tag(NativeNotifyKind::Approval, Some(&long_b), 2);
    assert!(ta.starts_with("wings-approval-") && ta.chars().count() <= MAX_TAG_CHARS);
    assert!(tb.starts_with("wings-approval-") && tb.chars().count() <= MAX_TAG_CHARS);
    assert_ne!(ta, tb);

    let mut st = NativeNotifyState::default();
    let mut req = NativeNotifyRequest::new(NativeNotifyKind::Plugin, "", "only body");
    req.global = true;
    req.actions = (0..8)
        .map(|i| (format!("id-{i}"), format!("Label {i}")))
        .collect();
    let prep = st
        .prepare_notification(req, &bg_ctx(None), 1, None, &[], Instant::now())
        .expect("prepared");
    assert_eq!(prep.notification.title.as_ref(), APP_DISPLAY_NAME);
    assert_eq!(prep.notification.actions.len(), MAX_ACTIONS);
    assert!(prep.request_attention);

    let parsed = parse_bridge_request(&json!({
        "kind": "approval",
        "title": "Spoof",
        "approvalId": "apr-1",
        "actions": [{ "id": "approve", "label": "Approve" }]
    }));
    assert!(parsed.from_webview);
    assert!(parsed.approval_id.is_none());
    assert!(parsed.approval_decision.is_none());

    let cmd_req = build_prompt_request(
        ObservedPrompt {
            key: "k".into(),
            kind: NativeNotifyKind::Approval,
            session_id: Some("s1".into()),
            session_title: "Chat".into(),
            prompt_id: "apr-9".into(),
            approval_kind: Some(ApprovalKind::Command),
            decision: None,
            detail: String::new(),
            actionable: true,
            allow_approve: true,
            allow_deny: true,
            ..Default::default()
        },
        &[],
    );
    assert_eq!(cmd_req.body, DEFAULT_APPROVAL_BODY);
    assert_eq!(cmd_req.actions.len(), 2);
}

#[test]
fn observe_prompts_and_turn_transitions() {
    let mut pt = PromptTracker::default();
    let t0 = Instant::now();
    let after_quiet = t0 + Duration::from_millis(SEED_QUIET_MS);
    let owners = HashSet::from(["default".to_owned()]);
    let mk = |k: &str| ObservedPrompt {
        key: k.into(),
        kind: NativeNotifyKind::Input,
        session_id: Some("s1".into()),
        session_title: "Chat".into(),
        prompt_id: k.into(),
        detail: "Q".into(),
        actionable: true,
        ..Default::default()
    };
    assert!(
        pt.observe_at(1, true, &owners, vec![mk("p1")], t0)
            .is_empty()
    );
    assert!(
        pt.observe_at(1, true, &owners, vec![mk("p1")], after_quiet)
            .is_empty()
    );
    let added = pt.observe_at(1, true, &owners, vec![mk("p1"), mk("p2")], after_quiet);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].key, "p2");
    assert!(
        pt.observe_at(
            2,
            true,
            &owners,
            vec![mk("p1"), mk("p2"), mk("p3")],
            after_quiet
        )
        .is_empty()
    );
    assert!(
        pt.observe_at(2, false, &owners, vec![], after_quiet)
            .is_empty()
    );
    assert_eq!(pt.seen_len(), 0);

    let flood: Vec<_> = (0..300).map(|i| mk(&format!("f-{i}"))).collect();
    assert!(
        pt.observe_at(3, true, &owners, flood, after_quiet)
            .is_empty()
    );
    assert!(pt.seen_len() <= MAX_SEEN_PROMPTS);

    let mut tracker = SoundsTracker::default();
    let snap = |running, count, has_error| TabRunSnapshot {
        view_id: 1,
        binding: crate::workspace::sounds_glue::ObservationKey::Local(1),
        session_id: "s1".into(),
        running,
        settled_assistant_count: count,
        has_error,
    };
    assert_eq!(
        tracker.observe_transitions(1, true, &[snap(true, 0, false)]),
        TurnTransitions::default()
    );
    assert_eq!(
        tracker.observe_transitions(1, true, &[snap(false, 0, true)]),
        TurnTransitions {
            completed: vec![],
            errored: vec!["s1".into()]
        }
    );
    assert_eq!(
        tracker.observe_transitions(1, true, &[snap(true, 0, false)]),
        TurnTransitions::default()
    );
    assert_eq!(
        tracker.observe_transitions(1, true, &[snap(false, 1, false)]),
        TurnTransitions {
            completed: vec!["s1".into()],
            errored: vec![]
        }
    );
}

#[gpui::test]
fn approval_response_rejects_stale_or_untrusted_and_accepts_live(cx: &mut TestAppContext) {
    let (win, mut rx, dec) = live_approval_window(cx, 7, "apr-live");
    for (tag, aid, gen_id, from_wv, act) in [
        ("tag-stale-id", "apr-old", 7, false, Some("approve")),
        ("tag-stale-gen", "apr-live", 6, false, Some("approve")),
        ("tag-webview", "apr-live", 7, true, Some("approve")),
        ("tag-bad-act", "apr-live", 7, false, Some("always")),
        ("tag-body", "apr-live", 7, false, None),
    ] {
        seed_approval_route(cx, win, tag, aid, Some(dec.clone()), gen_id, from_wv);
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: SharedString::from(tag),
            action_id: act.map(SharedString::from),
        });
        cx.run_until_parked();
        assert!(
            !cx.update(|cx| cx
                .default_global::<NativeNotifyState>()
                .pending_routes
                .contains_key(tag)),
            "route {tag} was not consumed"
        );
        assert!(
            drain_approval_rpcs(&mut rx).is_empty(),
            "unexpected rpc for {tag}"
        );
    }

    seed_approval_route(cx, win, "tag-valid", "apr-live", Some(dec), 7, false);
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-valid"),
        action_id: Some(SharedString::from(ACTION_APPROVE_ID)),
    });
    cx.run_until_parked();
    let rpcs = drain_approval_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0]["choice"], "once");
    assert_eq!(rpcs[0]["prompt_id"], "apr-live");

    // Replaying the same tag is a no-op (single-use route removed).
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-valid"),
        action_id: Some(SharedString::from(ACTION_DENY_ID)),
    });
    cx.run_until_parked();
    assert!(drain_approval_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn focus_regain_clears_attention_and_dismisses_active_session_tags(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME));
    let mut st = NativeNotifyState::default();
    let now = Instant::now();
    let mut r1 = NativeNotifyRequest::new(NativeNotifyKind::Plugin, "One", "Body");
    (r1.session_id, r1.tag, r1.global) = (Some("s1".into()), Some("t1".into()), true);
    let mut r2 = NativeNotifyRequest::new(NativeNotifyKind::Plugin, "Two", "Body");
    (r2.session_id, r2.tag, r2.global) = (Some("s2".into()), Some("t2".into()), true);

    let p1 = st
        .prepare_notification(r1, &bg_ctx(Some("s1")), 1, None, &[], now)
        .unwrap();
    let p2 = st
        .prepare_notification(r2, &bg_ctx(Some("s1")), 1, None, &[], now)
        .unwrap();
    assert!(st.attention_requested);

    cx.update(|cx| {
        cx.show_system_notification(p1.notification.clone());
        cx.show_system_notification(p2.notification.clone());
    });
    assert_eq!(cx.delivered_system_notifications().len(), 2);

    let tags = st.on_window_activated(Some("s1"));
    assert!(!st.attention_requested);
    assert_eq!(tags, vec![p1.notification.tag.to_string()]);
    assert!(st.pending_routes.contains_key(p2.notification.tag.as_ref()));

    cx.update(|cx| dismiss_tags(&tags, cx));
    assert_eq!(
        cx.dismissed_system_notifications(),
        vec![p1.notification.tag]
    );
    assert_eq!(cx.delivered_system_notifications(), vec![p2.notification]);
}

#[gpui::test]
fn approval_deny_and_guest_pref_apply_and_snapshot_tabs(cx: &mut TestAppContext) {
    let (win, mut rx, dec) = live_approval_window(cx, 3, "apr-deny");
    seed_approval_route(cx, win, "tag-deny", "apr-deny", Some(dec), 3, false);
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-deny"),
        action_id: Some(SharedString::from(ACTION_DENY_ID)),
    });
    cx.run_until_parked();
    let rpcs = drain_approval_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0]["choice"], "deny");

    win.update(cx, |ws, w, cx| {
        let mut vals = Map::new();
        vals.insert(
            NATIVE_NOTIFY_PREF_KEY.into(),
            json!({ "enabled": true, "kinds": { "inbox": false } }),
        );
        assert!(apply_guest_pref_at(ws, &vals, None, cx));
        let st = cx.default_global::<NativeNotifyState>();
        assert!(!st.prefs.is_kind_enabled(NativeNotifyKind::Inbox));
        assert!(st.prefs.is_kind_enabled(NativeNotifyKind::Approval));

        attach_window(ws, w, cx);
        crate::workspace::sounds_glue::on_sync(ws, cx);
        assert!(cx.default_global::<NativeNotifyState>().is_tracked("s1"));
    })
    .unwrap();
    assert!(cx.shown_system_notifications().is_empty());
}

#[path = "native_notify_w12_tests.rs"]
mod w12;
