//! Regression tests for `parity13b #16`: `BackgroundDone` and `Inbox` native notifications,
//! `activate` route validation/click navigation, multi-window suppression & single delivery,
//! cross-agent/machine same-session-id isolation, and command-secret scrubbing.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{SharedString, SystemNotificationResponse, TestAppContext};
use serde_json::json;
use wings_protocol::core::Tab;
use wings_protocol::core::status_stack::{BackgroundProcess, BackgroundState};
use wings_sidebar::model::encode_fleet_agent_target;

use super::super::activate::normalize_activate_route;
use super::super::events::{
    EventNotifyTracker, InboxBatch, InboxItemSnap, format_background_body, parse_inbox_items,
    scrub_command_secrets,
};
use super::super::*;
use super::{APP_DISPLAY_NAME, TEST_APP_ID, bg_ctx, fg_ctx};
use crate::globals::register_globals;
use crate::workspace::sounds_glue::SEED_QUIET_MS;
use crate::{RuntimeOptions, install_test_guards};

fn make_tab(
    view_id: u64,
    binding: u64,
    profile: &str,
    sid: &str,
    bg: Vec<BackgroundProcess>,
) -> Tab {
    let mut t = Tab::new(view_id);
    t.binding = binding;
    t.profile = profile.to_owned();
    t.chat.id = sid.to_owned();
    t.chat.stored = sid.to_owned();
    t.chat.status_stack.background = bg;
    t
}

fn proc_row(
    id: &str,
    title: &str,
    state: BackgroundState,
    exit_code: Option<i64>,
    out: Option<&str>,
) -> BackgroundProcess {
    BackgroundProcess {
        id: id.to_owned(),
        title: title.to_owned(),
        state,
        exit_code,
        output: out.map(str::to_owned),
    }
}

#[test]
fn activate_route_normalization_accepts_safe_and_rejects_unsafe() {
    assert_eq!(
        normalize_activate_route("/inbox").as_deref(),
        Some("/inbox")
    );
    assert_eq!(
        normalize_activate_route("#/settings?tab=gateway#frag").as_deref(),
        Some("/settings?tab=gateway")
    );
    assert_eq!(
        normalize_activate_route("hermes://open/kanban?filter=mine").as_deref(),
        Some("/kanban?filter=mine")
    );
    assert_eq!(
        normalize_activate_route("hermes://index-network/intent/42?a=1").as_deref(),
        Some("/index-network/intent/42?a=1")
    );
    for bad in [
        "",
        "/",
        "//evil.example/inbox",
        "https://evil.example/inbox",
        "javascript:alert(1)",
        "/inbox/../settings",
        "/inbox/%2e%2e/settings",
        "/inbox\\settings",
        "/inbox:foo",
        "/inbox@evil",
        "/inbox?x=javascript:alert(1)",
        "/inbox\n/evil",
        "/inbox\u{202E}",
        "hermes://settings/foo",
        "hermes://chat/s1",
        "hermes://plugin/install?x=1",
        "hermes://open/../../etc",
        "hermes://Bad Host/x",
    ] {
        assert_eq!(normalize_activate_route(bad), None, "must reject {bad:?}");
    }
}

#[test]
fn background_body_scrubs_secrets_is_plain_text_and_short() {
    let syn_api = ["sk", "proj", "0000000000abcdef"].join("-");
    let syn_bearer = ["tok", "live", "0000000000xyz"].join("_");
    let syn_gh = ["ghp", "000000000000000000000000000000000000"].join("_");
    let syn_aws = ["AKIA", "SYNTHETIC0000001"].concat();
    let pem_begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let pem_end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let pem_body = "MIIEowIBAAKCAQEAsyntheticline";
    let raw_cmd = format!(
        "OPENAI_API_KEY={syn_api} curl -H 'Authorization: Bearer {syn_bearer}' https://user:pass123@api.example/v1"
    );
    let raw_out = format!(
        "\x1b[31mstep 1\x1b[0m\n{pem_begin}\n{pem_body}\n{pem_end}\n{syn_gh}\n{syn_aws}\nPASSWORD=supersecret \u{202E}done\nok\n"
    );
    let body = format_background_body(&raw_cmd, Some(0), Some(&raw_out), &[&syn_bearer]);
    for leak in [
        syn_api.as_str(),
        syn_bearer.as_str(),
        "pass123",
        pem_body,
        syn_gh.as_str(),
        syn_aws.as_str(),
        "supersecret",
        "\x1b",
        "\u{202E}",
    ] {
        assert!(!body.contains(leak), "leaked {leak:?} in {body:?}");
    }
    assert!(body.contains("(exit 0)"), "got {body:?}");
    assert!(body.chars().count() <= 240);

    let long = format_background_body(&"a".repeat(400), Some(1), Some(&"b".repeat(400)), &[]);
    assert!(long.chars().count() <= 240);
    assert!(scrub_command_secrets("build ok", &[]).contains("build ok"));
}

#[test]
fn route_live_tab_never_crosses_agents_with_same_session_id() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = wings_protocol::core::Client::new(tx);
    client.tabs.clear();
    let t_alpha = make_tab(10, 1, "alpha", "shared-sid", vec![]);
    let t_beta = make_tab(20, 2, "beta", "shared-sid", vec![]);
    client.tabs.push(t_alpha);
    client.tabs.push(t_beta);
    client.selected = 0;

    let route = PendingNotifyRoute {
        seq: 1,
        kind: NativeNotifyKind::BackgroundDone,
        window_id: None,
        profile: Some("beta".into()),
        slot: None,
        view_id: None,
        session_id: Some("shared-sid".into()),
        focus_session_id: Some("shared-sid".into()),
        approval_id: None,
        approval_decision: None,
        activate: None,
        action_activates: HashMap::new(),
        connection_generation: 0,
        from_webview: false,
    };
    assert!(super::super::route_live_tab(
        &mut client,
        &route,
        Some("shared-sid")
    ));
    assert_eq!(client.selected, 1, "must select beta's tab, not alpha's");

    // Stale view_id pointing to alpha's tab with same session_id is ignored in favor of beta.
    let mut stale_vid = route.clone();
    stale_vid.view_id = Some(10);
    client.selected = 0;
    assert!(super::super::route_live_tab(
        &mut client,
        &stale_vid,
        Some("shared-sid")
    ));
    assert_eq!(
        client.selected, 1,
        "must not open alpha's tab via stale view_id"
    );

    // Missing/unknown agent returns false instead of opening alpha's same-id chat.
    let mut unknown = route;
    unknown.profile = Some("gamma".into());
    client.selected = 0;
    assert!(!super::super::route_live_tab(
        &mut client,
        &unknown,
        Some("shared-sid")
    ));
    assert_eq!(client.selected, 0);
}

#[test]
fn background_tracker_seeds_emits_done_and_failed_and_dedupes() {
    let mut tracker = EventNotifyTracker::default();
    let slots = HashMap::from([("default".to_owned(), 1u64)]);
    let t_seed = make_tab(
        1,
        1,
        "default",
        "s1",
        vec![
            proc_row("old", "already done", BackgroundState::Done, Some(0), None),
            proc_row("p1", "cargo build", BackgroundState::Running, None, None),
            proc_row("p2", "cargo test", BackgroundState::Running, None, None),
        ],
    );
    assert!(
        tracker
            .observe_background_tabs(1, true, &[&t_seed], &slots, &[])
            .is_empty(),
        "initial seed must not notify"
    );

    let t_next = make_tab(
        1,
        1,
        "default",
        "s1",
        vec![
            proc_row("old", "already done", BackgroundState::Done, Some(0), None),
            proc_row(
                "p1",
                "cargo build",
                BackgroundState::Done,
                Some(0),
                Some("ok"),
            ),
            proc_row(
                "p2",
                "cargo test",
                BackgroundState::Failed,
                Some(101),
                Some("1 failed"),
            ),
        ],
    );
    let reqs = tracker.observe_background_tabs(1, true, &[&t_next], &slots, &[]);
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].kind, NativeNotifyKind::BackgroundDone);
    assert_eq!(reqs[0].title, "Background task finished");
    assert_eq!(reqs[0].profile.as_deref(), Some("default"));
    assert_eq!(reqs[0].session_id.as_deref(), Some("s1"));
    assert_eq!(reqs[1].title, "Background task failed");

    // Second observation of the same snapshot (e.g. from a peer window) emits zero.
    assert!(
        tracker
            .observe_background_tabs(1, true, &[&t_next], &slots, &[])
            .is_empty()
    );
}

#[test]
fn inbox_tracker_seeds_respects_quiet_baseline_and_dedupes_full_and_limit1() {
    let mut tracker = EventNotifyTracker::default();
    let t0 = Instant::now();
    let seed_reply = json!({
        "unread_count": 1,
        "items": [{"session_id": "r0", "job_name": "Old", "preview": "x", "running": false, "unread": true}]
    });
    assert!(
        tracker
            .observe_inbox(
                InboxBatch {
                    gen_id: 1,
                    scope_key: "https://gw.test",
                    profile: "default",
                    items: &parse_inbox_items(&seed_reply),
                    unread_count: Some(1),
                    from_full_list: false,
                },
                &[],
                t0,
            )
            .is_none()
    );

    // During SEED_QUIET_MS baseline, new items are absorbed without notifying.
    let quiet_item = vec![InboxItemSnap {
        session_id: "r1".into(),
        job_name: "Quiet".into(),
        preview: "hi".into(),
        running: false,
        unread: true,
    }];
    assert!(
        tracker
            .observe_inbox(
                InboxBatch {
                    gen_id: 1,
                    scope_key: "https://gw.test",
                    profile: "default",
                    items: &quiet_item,
                    unread_count: Some(2),
                    from_full_list: false,
                },
                &[],
                t0 + Duration::from_millis(SEED_QUIET_MS / 2),
            )
            .is_none()
    );

    // After baseline, single unread item with empty preview uses INBOX_NO_PREVIEW.
    let t1 = t0 + Duration::from_millis(SEED_QUIET_MS + 10);
    let single = vec![InboxItemSnap {
        session_id: "r2".into(),
        job_name: "Morning brief".into(),
        preview: String::new(),
        running: false,
        unread: true,
    }];
    let req = tracker
        .observe_inbox(
            InboxBatch {
                gen_id: 1,
                scope_key: "https://gw.test",
                profile: "default",
                items: &single,
                unread_count: Some(3),
                from_full_list: false,
            },
            &[],
            t1,
        )
        .expect("single inbox notification");
    assert_eq!(req.kind, NativeNotifyKind::Inbox);
    assert!(req.global);
    assert_eq!(req.activate.as_deref(), Some("/inbox"));
    assert_eq!(req.title, "Morning brief");
    assert_eq!(req.body, wings_i18n::generated::strings::INBOX_NO_PREVIEW);

    // Overlapping full mail list containing the same session_id emits nothing.
    assert!(
        tracker
            .observe_inbox(
                InboxBatch {
                    gen_id: 1,
                    scope_key: "https://gw.test",
                    profile: "default",
                    items: &single,
                    unread_count: Some(3),
                    from_full_list: true,
                },
                &[],
                t1 + Duration::from_millis(50),
            )
            .is_none()
    );

    // limit=1 jump from 3 to 6 reports "3 new routine results".
    let burst = vec![InboxItemSnap {
        session_id: "r5".into(),
        job_name: "Nightly".into(),
        preview: "ok".into(),
        running: false,
        unread: true,
    }];
    let req2 = tracker
        .observe_inbox(
            InboxBatch {
                gen_id: 1,
                scope_key: "https://gw.test",
                profile: "default",
                items: &burst,
                unread_count: Some(6),
                from_full_list: false,
            },
            &[],
            t1 + Duration::from_secs(2),
        )
        .expect("multi inbox notification");
    assert_eq!(req2.title, "3 new routine results");
    assert_eq!(
        req2.body,
        wings_i18n::generated::strings::INBOX_NEW_RESULTS_BODY
    );
}

#[gpui::test]
fn multi_window_focus_suppression_routing_and_single_delivery(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
        install_notification_response_handler(cx);
    });
    let w1 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts.clone(), w, cx));
    let w2 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let (e1, wid1) = (w1.entity(cx).unwrap().entity_id(), w1.window_id());
    let (e2, wid2) = (w2.entity(cx).unwrap().entity_id(), w2.window_id());
    let now = Instant::now();

    let mut req = NativeNotifyRequest::new(
        NativeNotifyKind::BackgroundDone,
        "Background task finished",
        "ok",
    );
    req.profile = Some("default".into());
    req.session_id = Some("s1".into());
    req.coalesce_key = Some("bg-done:default:s1:p1".into());

    cx.update(|cx| {
        let st = cx.default_global::<NativeNotifyState>();
        // Window 1 focused, Window 2 unfocused on s1 -> suppressed.
        st.record_win(
            e1,
            wid1,
            true,
            true,
            Some("default".into()),
            Some("s2".into()),
        );
        st.record_win(
            e2,
            wid2,
            false,
            true,
            Some("default".into()),
            Some("s1".into()),
        );
        assert!(
            prepare_for_windows(
                st,
                req.clone(),
                &bg_ctx(Some("s1")),
                Some(wid2),
                0,
                &[],
                now
            )
            .is_none()
        );

        // Inbox global notification also suppressed while Window 1 is focused.
        let mut inb = NativeNotifyRequest::new(NativeNotifyKind::Inbox, "Brief", "hi");
        inb.global = true;
        inb.activate = Some("/inbox".into());
        assert!(prepare_for_windows(st, inb, &bg_ctx(None), Some(wid2), 0, &[], now).is_none());

        // Both windows unfocused; Window 1 shows s2, Window 2 shows s1.
        // Calling from Window 1 still prepares and targets Window 2 (which displays s1).
        st.record_win(
            e1,
            wid1,
            false,
            true,
            Some("default".into()),
            Some("s2".into()),
        );
        let first = prepare_for_windows(
            st,
            req.clone(),
            &bg_ctx(Some("s2")),
            Some(wid1),
            0,
            &[],
            now,
        )
        .expect("fires when all windows unfocused");
        let tag = first.notification.tag.to_string();
        assert_eq!(
            st.pending_routes.get(&tag).and_then(|r| r.window_id),
            Some(wid2)
        );

        // Second dispatch from Window 2 for the same coalesce_key yields zero duplicates.
        assert!(
            prepare_for_windows(
                st,
                req.clone(),
                &bg_ctx(Some("s1")),
                Some(wid2),
                0,
                &[],
                now
            )
            .is_none()
        );

        // Disabled preference suppresses even when unfocused.
        st.prefs.kinds[NativeNotifyKind::BackgroundDone as usize] = false;
        let mut req2 = req.clone();
        req2.coalesce_key = Some("bg-done:default:s1:p2".into());
        assert!(
            prepare_for_windows(st, req2, &bg_ctx(Some("s1")), Some(wid2), 0, &[], now).is_none()
        );
        st.prefs.kinds[NativeNotifyKind::BackgroundDone as usize] = true;

        // Different agent with the same session id does not match Window 2's (default, s1).
        let mut other_agent = req;
        other_agent.profile = Some("ops".into());
        other_agent.coalesce_key = Some("bg-done:ops:s1:p3".into());
        assert!(
            prepare_for_windows(
                st,
                other_agent,
                &fg_ctx(Some("s1")),
                Some(wid2),
                0,
                &[],
                now
            )
            .is_none()
        );
    });
}

#[gpui::test]
fn activate_route_from_bridge_opens_inbox_and_action_override(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
        install_notification_response_handler(cx);
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let req = parse_bridge_request(&json!({
        "kind": "inbox",
        "title": "Daily digest",
        "body": "All green",
        "global": true,
        "activate": "/inbox",
        "actions": [{"id": "cfg", "text": "Settings", "activate": "/settings?tab=gateway"}]
    }));
    let tag1 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                req.clone(),
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("inbox notification prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag1),
        action_id: None,
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Inbox);
    })
    .unwrap();

    let mut req_action = req;
    req_action.coalesce_key = Some("inbox:action-test".into());
    let tag2 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                req_action,
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("action notification prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag2),
        action_id: Some(SharedString::from("cfg")),
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/settings?tab=gateway")
        );
    })
    .unwrap();

    // Non-live click with an unknown agent profile must NOT open the active agent's chat.
    let mut bad_agent = NativeNotifyRequest::new(NativeNotifyKind::BackgroundDone, "Done", "ok");
    bad_agent.profile = Some(encode_fleet_agent_target("lab", "ops"));
    bad_agent.session_id = Some("shared-id".into());
    bad_agent.global = true;
    bad_agent.coalesce_key = Some("bg-done:bad-agent".into());
    let tag3 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                bad_agent,
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("bad_agent prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag3),
        action_id: None,
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, _| {
        assert_ne!(
            ws.workspace.active_session_id.as_deref(),
            Some("shared-id"),
            "unknown/remote agent notification in fixture mode must not select active agent's chat"
        );
    })
    .unwrap();
}

#[gpui::test]
fn open_activate_route_skips_when_requested_profile_not_active(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
        install_notification_response_handler(cx);
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));

    // 1) Remote fleet profile requested from an embedded page must NOT open /inbox on active agent.
    let remote_from_page = parse_bridge_request(&json!({
        "kind": "inbox",
        "title": "Remote",
        "body": "hi",
        "global": true,
        "profile": encode_fleet_agent_target("lab", "ops"),
        "activate": "/inbox"
    }));
    let tag1 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                remote_from_page,
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("remote_from_page prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag1),
        action_id: None,
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.shell.active_nav,
            NavDestination::Chats,
            "remote profile from page must not open /inbox for active agent"
        );
    })
    .unwrap();

    // 2) Unknown profile must NOT open /inbox for active agent.
    let mut unknown_prof = NativeNotifyRequest::new(NativeNotifyKind::Inbox, "Ghost", "hi");
    unknown_prof.global = true;
    unknown_prof.profile = Some("nonexistent-agent".into());
    unknown_prof.activate = Some("/inbox".into());
    unknown_prof.coalesce_key = Some("inbox:unknown-prof".into());
    let tag2 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                unknown_prof,
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("unknown_prof prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag2),
        action_id: None,
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.shell.active_nav,
            NavDestination::Chats,
            "unknown profile must not open /inbox for active agent"
        );
    })
    .unwrap();

    // 3) Slow/async switch in live mode where active_profile stays "default" must NOT open /inbox.
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let mut client = wings_protocol::core::Client::new(tx);
        client.notification_generation = 0;
        client.tabs.clear();
        client.tabs.push(make_tab(1, 1, "default", "s1", vec![]));
        client.selected = 0;
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    let _ = win.update(cx, |ws, _, _| {
        ws.connection_mode = ConnectionMode::Connected;
    });
    let mut slow = NativeNotifyRequest::new(NativeNotifyKind::Inbox, "Ops", "hi");
    slow.global = true;
    slow.profile = Some("ops".into());
    slow.activate = Some("/inbox".into());
    slow.coalesce_key = Some("inbox:slow-switch".into());
    let tag3 = cx.update(|cx| {
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                slow,
                &bg_ctx(None),
                0,
                Some(win.window_id()),
                &[],
                Instant::now(),
            )
            .expect("slow prepared")
            .notification
            .tag
            .to_string()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag3),
        action_id: None,
    });
    cx.run_until_parked();
    win.read_with(cx, |ws, _| {
        assert_eq!(
            ws.shell.active_nav,
            NavDestination::Chats,
            "slow switch that has not landed on requested profile must not open /inbox"
        );
    })
    .unwrap();
}

#[test]
fn remote_background_task_is_not_announced_as_the_local_twin() {
    let key = encode_fleet_agent_target("east", "default");
    let mut tracker = EventNotifyTracker::default();
    let task = proc_row("job", "build", BackgroundState::Running, None, None);
    let mut tab = make_tab(2, 1, &key, "twin", vec![task]);
    let slots = HashMap::new();
    assert!(
        tracker
            .observe_background_tabs(1, true, &[&tab], &slots, &[])
            .is_empty()
    );
    tab.chat.status_stack.background[0].state = BackgroundState::Done;
    let req = tracker
        .observe_background_tabs(1, true, &[&tab], &slots, &[])
        .pop()
        .unwrap();
    let mut ctx = bg_ctx(Some("twin"));
    ctx.active_profile = Some("default".into());
    let mut st = NativeNotifyState::default();
    let now = Instant::now();
    assert!(
        st.prepare_notification(req.clone(), &ctx, 1, None, &[], now)
            .is_none()
    );
    ctx.active_profile = Some(key.clone());
    let p = st
        .prepare_notification(req, &ctx, 1, None, &[], now)
        .unwrap();
    assert_eq!(
        st.take_route(&p.notification.tag).unwrap().profile,
        Some(key)
    );
}
