//! Targeted regression tests for native notification delivery and routing.
use super::super::*;
use super::{
    APP_DISPLAY_NAME, TEST_APP_ID, bg_ctx, drain_approval_rpcs, fg_ctx, live_approval_window,
    seed_approval_route,
};
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::prefs::PREFS_FILE_NAME;
use crate::workspace::sounds_glue::{
    ObservedPrompt, PromptTracker, SEED_QUIET_MS, build_prompt_request, snapshot_live_tabs,
};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{SharedString, SystemNotificationResponse, TestAppContext};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use wings_protocol::core::{Question, Tab};
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

fn fresh_temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "wings-notify-w12-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn mount_recording(ws: &mut WingsWorkspace, cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    ws.secondary.slot_handle = Some(
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
        })
        .expect("mount settings surface"),
    );
    rec
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    let parse = |c: String| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok();
    rec.calls().into_iter().filter_map(parse).collect()
}

#[gpui::test]
fn n1_device_local_prefs_bridge_suppresses_and_survives_reload(cx: &mut TestAppContext) {
    install_test_guards();
    let dir = fresh_temp_dir("n1");
    let shared_path = dir.join(PREFS_FILE_NAME);
    let local_path = prefs_store::device_local_path_for(&shared_path).expect("local path");
    assert_eq!(
        local_path.file_name().and_then(|n| n.to_str()),
        Some(prefs_store::NATIVE_NOTIFY_PREFS_FILE_NAME)
    );

    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        // Default state allows background turnDone on active session.
        assert!(cx.default_global::<NativeNotifyState>().should_fire(
            NativeNotifyKind::TurnDone,
            false,
            Some("s1"),
            &bg_ctx(Some("s1"))
        ));

        // Disable one kind (encoded JSON string, matching Desktop's persistString).
        let one_off = json!({
            "values": {
                NATIVE_NOTIFY_PREF_KEY: r#"{"enabled":true,"kinds":{"turnDone":false}}"#
            }
        });
        assert!(!ws.apply_guest_ui_preferences_at(&[one_off], w, cx, Some(&shared_path)));
        let st = cx.default_global::<NativeNotifyState>();
        assert!(!st.should_fire(
            NativeNotifyKind::TurnDone,
            false,
            Some("s1"),
            &bg_ctx(Some("s1"))
        ));
        assert!(st.should_fire(
            NativeNotifyKind::Approval,
            false,
            Some("s1"),
            &bg_ctx(Some("s1"))
        ));
        // Stored ONLY in device-local file, never in wings-prefs.json (shared prefs).
        assert!(!shared_path.exists());
        assert!(local_path.exists());

        // Simulate restart by loading from the device-local file into fresh state.
        let reloaded = prefs_store::load_from(&local_path).expect("reload one-off");
        assert!(!reloaded.is_kind_enabled(NativeNotifyKind::TurnDone));
        assert!(reloaded.is_kind_enabled(NativeNotifyKind::Approval));
        assert!(reloaded.is_kind_enabled(NativeNotifyKind::Inbox));

        // Seed writes must not overwrite user opt-out.
        let seed = json!({
            "seed": true,
            "values": { NATIVE_NOTIFY_PREF_KEY: r#"{"enabled":true,"kinds":{"turnDone":true}}"# }
        });
        assert!(!ws.apply_guest_ui_preferences_at(&[seed], w, cx, Some(&shared_path)));
        assert!(!prefs_store::load_from(&local_path).expect("still off").is_kind_enabled(NativeNotifyKind::TurnDone));

        // Disable all alerts and verify reload suppresses every kind.
        let all_off = json!({
            "values": { NATIVE_NOTIFY_PREF_KEY: { "enabled": false, "kinds": { "approval": true } } }
        });
        let _ = ws.apply_guest_ui_preferences_at(&[all_off], w, cx, Some(&shared_path));
        let reloaded_all = NativeNotifyState {
            prefs: prefs_store::load_from(&local_path).expect("reload all-off"),
            ..Default::default()
        };
        assert!(!reloaded_all.should_fire(
            NativeNotifyKind::Approval,
            false,
            Some("s2"),
            &fg_ctx(Some("s1"))
        ));
        assert!(!reloaded_all.should_fire(
            NativeNotifyKind::Inbox,
            true,
            None,
            &bg_ctx(Some("s1"))
        ));

        // State preset updates in-memory without writing to disk.
        ws.options.state_preset = Some("01-empty".into());
        let preset_on = json!({ "values": { NATIVE_NOTIFY_PREF_KEY: { "enabled": true } } });
        let _ = ws.apply_guest_ui_preferences_at(&[preset_on], w, cx, Some(&shared_path));
        assert!(!prefs_store::load_from(&local_path).expect("preset ignored").enabled);
        ws.options.state_preset = None;

        // Null resets back to default and persists.
        let reset = json!({ "values": { NATIVE_NOTIFY_PREF_KEY: null } });
        let _ = ws.apply_guest_ui_preferences_at(&[reset], w, cx, Some(&shared_path));
        let reloaded_reset = prefs_store::load_from(&local_path).expect("reload reset");
        assert!(reloaded_reset.enabled && reloaded_reset.is_kind_enabled(NativeNotifyKind::TurnDone));
    })
    .expect("n1 window update");

    // Path safety: relative path, default_path under tests, corrupt/oversized, symlink.
    assert!(prefs_store::device_local_path_for(Path::new("rel/wings-prefs.json")).is_none());
    assert!(prefs_store::default_path().is_none());
    let bad_path = dir.join("bad.json");
    std::fs::write(&bad_path, b"{not json").expect("write bad");
    assert!(prefs_store::load_from(&bad_path).is_none());
    let big_path = dir.join("big.json");
    std::fs::write(&big_path, vec![b' '; 20_000]).expect("write big");
    assert!(prefs_store::load_from(&big_path).is_none());
    #[cfg(unix)]
    {
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&local_path, &link).expect("symlink");
        assert!(prefs_store::load_from(&link).is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[path = "native_notify_w12_route_tests.rs"]
mod route_tests;

#[gpui::test]
fn n2_guest_envelope_text_actions_sessionless_inbox_and_test_reply(cx: &mut TestAppContext) {
    install_test_guards();
    let now = Instant::now();
    let mut st = NativeNotifyState::default();

    // Desktop inbox payload omits `global` and `sessionId`, and uses `{ id, text }` for actions.
    let inbox_req = parse_bridge_request(&json!({
        "kind": "inbox",
        "title": "Daily digest",
        "body": "3 new updates",
        "activate": "/inbox",
        "tag": "inbox:1",
        "actions": [
            { "id": "open", "text": "Open inbox" },
            { "id": "mute", "label": "Mute" }
        ]
    }));
    assert!(inbox_req.global);
    assert!(inbox_req.from_webview);
    assert!(!inbox_req.bypass_gate);
    assert_eq!(
        inbox_req.actions,
        vec![
            ("open".into(), "Open inbox".into()),
            ("mute".into(), "Mute".into()),
        ]
    );
    // Foreground inbox stays suppressed; background inbox fires with parsed `{ id, text }` label.
    assert!(
        st.prepare_notification(inbox_req.clone(), &fg_ctx(Some("s1")), 1, None, &[], now)
            .is_none()
    );
    let prep = st
        .prepare_notification(inbox_req.clone(), &bg_ctx(Some("s1")), 1, None, &[], now)
        .expect("background sessionless inbox fires");
    assert_eq!(prep.notification.actions[0].label.as_ref(), "Open inbox");
    assert!(prep.request_attention);

    // Explicit `global: false` keeps sessionless inbox suppressed.
    let not_global = parse_bridge_request(&json!({
        "kind": "inbox",
        "title": "Local only",
        "body": "Body",
        "global": false
    }));
    assert!(!not_global.global);
    assert!(
        st.prepare_notification(not_global, &bg_ctx(Some("s1")), 1, None, &[], now)
            .is_none()
    );

    // Other guest-gated sessionless kinds (`credits`, `plugin`, `backgroundDone`) also fire in bg.
    for kind in ["credits", "plugin", "backgroundDone"] {
        let req = parse_bridge_request(&json!({ "kind": kind, "title": "T", "body": "B" }));
        assert!(req.global, "{kind} should default global when sessionless");
        assert!(
            st.prepare_notification(req, &bg_ctx(None), 1, None, &[], now)
                .is_some(),
            "{kind} should fire in background"
        );
    }

    // Disabling inbox pref still suppresses guest inbox notifications.
    st.prefs.kinds[NativeNotifyKind::Inbox as usize] = false;
    assert!(
        st.prepare_notification(
            inbox_req,
            &bg_ctx(Some("s1")),
            1,
            None,
            &[],
            now + Duration::from_secs(5),
        )
        .is_none()
    );

    // Guest approval with `{ id, text }` never enables guest approval decisions.
    let spoof = parse_bridge_request(&json!({
        "kind": "approval",
        "title": "Spoof",
        "body": "Run rm",
        "sessionId": "s2",
        "approvalId": "apr-1",
        "actions": [{ "id": "approve", "text": "Approve" }]
    }));
    assert_eq!(spoof.actions, vec![("approve".into(), "Approve".into())]);
    assert!(spoof.from_webview && spoof.approval_id.is_none() && spoof.approval_decision.is_none());
    let sp = st
        .prepare_notification(spoof, &fg_ctx(Some("s1")), 1, None, &[], now)
        .expect("spoof prepares without decision");
    let sr = st.take_route(sp.notification.tag.as_ref()).expect("route");
    assert!(sr.from_webview && sr.approval_id.is_none() && sr.approval_decision.is_none());
    assert_eq!(approval_choice(&sr, Some(ACTION_APPROVE_ID), 1), None);

    // Settings explicit test (`{ kind: "turnDone", title, body }`) bypasses focus/prefs gating
    // without requesting attention when focused, and deduplicates immediate repeats.
    st.prefs.enabled = false;
    let test_req = parse_bridge_request(&json!({
        "kind": "turnDone",
        "title": "Test notification",
        "body": "It works"
    }));
    assert!(test_req.bypass_gate);
    let tp = st
        .prepare_notification(test_req.clone(), &fg_ctx(Some("s1")), 1, None, &[], now)
        .expect("explicit test fires while focused");
    assert!(!tp.request_attention);
    assert!(
        st.prepare_notification(test_req, &fg_ctx(Some("s1")), 1, None, &[], now)
            .is_none()
    );

    // Bridge dispatch under isolation guards drops the Settings test and replies `{ ok: false }`.
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        let rec = mount_recording(ws, cx);
        let msg = json!({
            "type": "guest.notify",
            "payload": { "id": "test-1", "kind": "turnDone", "title": "Test", "body": "Hi" }
        });
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &msg.to_string(), w, cx);
        let replies = host_msgs(&rec);
        let reply = replies
            .iter()
            .find(|m| m["type"] == "host.bridgeResponse" && m["payload"]["id"] == "test-1")
            .expect("host.bridgeResponse for guest.notify");
        assert_eq!(reply["payload"]["payload"], json!({ "ok": false }));
    })
    .expect("bridge test");
}

#[test]
fn n4_quiet_baseline_suppresses_replayed_prompts_for_four_seconds() {
    assert_eq!(SEED_QUIET_MS, 4_000);
    let mut pt = PromptTracker::default();
    let t0 = Instant::now();
    let owners = HashSet::from(["default".to_owned()]);
    let mk = |k: &str| ObservedPrompt {
        key: k.into(),
        kind: NativeNotifyKind::Approval,
        session_id: Some("s1".into()),
        prompt_id: k.into(),
        actionable: true,
        ..Default::default()
    };

    // Empty initial seed at t=0.
    assert!(pt.observe_at(1, true, &owners, vec![], t0).is_empty());
    // Replayed prompt at t=+250ms and t=+3999ms stays silent and is recorded in `seen`.
    assert!(
        pt.observe_at(
            1,
            true,
            &owners,
            vec![mk("replayed")],
            t0 + Duration::from_millis(250)
        )
        .is_empty()
    );
    assert!(
        pt.observe_at(
            1,
            true,
            &owners,
            vec![mk("replayed")],
            t0 + Duration::from_millis(SEED_QUIET_MS - 1),
        )
        .is_empty()
    );
    // Once quiet window passes, the already-replayed prompt still does not fire.
    assert!(
        pt.observe_at(
            1,
            true,
            &owners,
            vec![mk("replayed")],
            t0 + Duration::from_millis(SEED_QUIET_MS),
        )
        .is_empty()
    );
    // A genuinely new prompt at t=+4500ms emits strictly once.
    let added = pt.observe_at(
        1,
        true,
        &owners,
        vec![mk("replayed"), mk("fresh")],
        t0 + Duration::from_millis(4_500),
    );
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].key, "fresh");
    assert!(
        pt.observe_at(
            1,
            true,
            &owners,
            vec![mk("replayed"), mk("fresh")],
            t0 + Duration::from_millis(4_600),
        )
        .is_empty()
    );

    // Reconnect re-opens the 4-second quiet window.
    let t1 = t0 + Duration::from_secs(10);
    assert!(pt.observe_at(2, true, &owners, vec![], t1).is_empty());
    assert!(
        pt.observe_at(
            2,
            true,
            &owners,
            vec![mk("replayed-2")],
            t1 + Duration::from_millis(250)
        )
        .is_empty()
    );
    let after = pt.observe_at(
        2,
        true,
        &owners,
        vec![mk("replayed-2"), mk("fresh-2")],
        t1 + Duration::from_millis(4_500),
    );
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].key, "fresh-2");
}

#[test]
fn n5_approval_actions_only_when_front_and_reevaluated_after_clarify_clears() {
    let mut tab = Tab::new(7);
    tab.profile = "alpha".into();
    (tab.chat.id, tab.chat.stored, tab.chat.generation) = ("s1".into(), "s1".into(), 2);
    let clarify = Question {
        id: json!("clar-1"),
        generation: Some(2),
        approval: false,
        data: json!({ "question": "Which env?", "choices": ["dev", "prod"] }),
        answer: String::new(),
        answers: Value::Null,
        waiting: false,
    };
    let approval = Question {
        id: json!("apr-1"),
        generation: Some(2),
        approval: true,
        data: json!({
            "kind": "command",
            "command": "echo ok",
            "description": "Run echo",
            "choices": ["once", "deny"]
        }),
        answer: String::new(),
        answers: Value::Null,
        waiting: false,
    };
    let slots = HashMap::from([("alpha".to_owned(), 0)]);
    let owners = HashSet::from(["alpha".to_owned()]);
    let mut pt = PromptTracker::default();
    let mut st = NativeNotifyState::default();
    let t0 = Instant::now();
    assert!(pt.observe_at(1, true, &owners, vec![], t0).is_empty());

    // Queue [clarify, approval] after quiet window: approval must have NO action buttons.
    tab.chat.questions.push_back(clarify);
    tab.chat.questions.push_back(approval);
    let t_q = t0 + Duration::from_secs(5);
    let (_, cur) = snapshot_live_tabs(std::slice::from_ref(&tab), &slots);
    let added = pt.observe_at(1, true, &owners, cur, t_q);
    let apr_queued = added
        .iter()
        .find(|p| p.kind == NativeNotifyKind::Approval)
        .expect("queued approval observed")
        .clone();
    assert!(!apr_queued.actionable);
    let queued_req = build_prompt_request(apr_queued, &[]);
    assert!(queued_req.actions.is_empty());
    assert!(queued_req.approval_id.is_none());
    assert!(queued_req.approval_decision.is_none());
    let q_prep = st
        .prepare_notification(queued_req, &bg_ctx(Some("s1")), 1, None, &[], t_q)
        .expect("queued approval prepared");
    assert!(q_prep.notification.actions.is_empty());

    // Preceding clarification clears 200ms later (inside 1s default dedupe):
    // approval reaches front and is re-emitted with Approve/Deny buttons and matching tag.
    tab.chat.questions.pop_front();
    let t_f = t_q + Duration::from_millis(200);
    let (_, cur_front) = snapshot_live_tabs(std::slice::from_ref(&tab), &slots);
    let promoted = pt.observe_at(1, true, &owners, cur_front, t_f);
    assert_eq!(promoted.len(), 1);
    assert!(promoted[0].actionable);
    let front_req = build_prompt_request(promoted.into_iter().next().expect("promoted"), &[]);
    assert_eq!(front_req.actions.len(), 2);
    assert_eq!(front_req.actions[0].0, ACTION_APPROVE_ID);
    assert_eq!(front_req.actions[1].0, ACTION_DENY_ID);
    assert_eq!(front_req.approval_id.as_deref(), Some("apr-1"));
    assert!(front_req.approval_decision.is_some());
    let f_prep = st
        .prepare_notification(front_req, &bg_ctx(Some("s1")), 1, None, &[], t_f)
        .expect("promoted approval not throttled by queued alert");
    assert_eq!(f_prep.notification.actions.len(), 2);
    assert_eq!(f_prep.notification.tag, q_prep.notification.tag);
}

#[gpui::test]
fn n5_non_front_approval_response_does_not_dispatch_rpc(cx: &mut TestAppContext) {
    let (win, mut rx, dec) = live_approval_window(cx, 9, "apr-behind");
    // Insert a clarification ahead of `apr-behind`.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].chat.questions.push_front(Question {
                id: json!("clar-front"),
                generation: Some(4),
                approval: false,
                data: json!({ "question": "Pick one", "choices": ["a", "b"] }),
                answer: String::new(),
                answers: Value::Null,
                waiting: false,
            });
        });
    });
    seed_approval_route(
        cx,
        win,
        "tag-behind",
        "apr-behind",
        Some(dec.clone()),
        9,
        false,
    );
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-behind"),
        action_id: Some(SharedString::from(ACTION_APPROVE_ID)),
    });
    cx.run_until_parked();
    assert!(drain_approval_rpcs(&mut rx).is_empty());

    // Once clarification clears, a fresh route for the now-front approval succeeds.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let _ = g.0.tabs[0].chat.questions.pop_front();
        });
    });
    seed_approval_route(cx, win, "tag-front", "apr-behind", Some(dec), 9, false);
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-front"),
        action_id: Some(SharedString::from(ACTION_APPROVE_ID)),
    });
    cx.run_until_parked();
    let rpcs = drain_approval_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0]["prompt_id"], "apr-behind");
    assert_eq!(rpcs[0]["choice"], "once");
}

#[test]
fn e11_deny_only_approval_promotes_with_deny_button_only() {
    let mut tab = Tab::new(8);
    tab.profile = "alpha".into();
    (tab.chat.id, tab.chat.stored, tab.chat.generation) = ("s1".into(), "s1".into(), 2);
    let mk_q = |id: &str, approval: bool, data: Value| Question {
        id: json!(id),
        generation: Some(2),
        approval,
        data,
        answer: String::new(),
        answers: Value::Null,
        waiting: false,
    };
    let slots = HashMap::from([("alpha".to_owned(), 0)]);
    let owners = HashSet::from(["alpha".to_owned()]);
    let mut pt = PromptTracker::default();
    let mut st = NativeNotifyState::default();
    let t0 = Instant::now();
    assert!(pt.observe_at(1, true, &owners, vec![], t0).is_empty());

    // Queue [clarify, deny-only approval]: queued notification has no action buttons.
    tab.chat.questions.push_back(mk_q(
        "clar-1",
        false,
        json!({ "question": "Continue?", "choices": ["yes", "no"] }),
    ));
    tab.chat.questions.push_back(mk_q(
        "apr-deny",
        true,
        json!({ "kind": "command", "command": "ls", "choices": ["deny"] }),
    ));
    let t_q = t0 + Duration::from_secs(5);
    let (_, cur) = snapshot_live_tabs(std::slice::from_ref(&tab), &slots);
    let Some(queued) = pt
        .observe_at(1, true, &owners, cur, t_q)
        .into_iter()
        .find(|p| p.kind == NativeNotifyKind::Approval)
    else {
        panic!("queued approval missing");
    };
    assert!(!queued.actionable && !queued.allow_approve && !queued.allow_deny);
    let q_req = build_prompt_request(queued, &[]);
    assert!(q_req.actions.is_empty());
    let Some(q_prep) = st.prepare_notification(q_req, &bg_ctx(Some("s1")), 1, None, &[], t_q)
    else {
        panic!("queued approval not prepared");
    };

    // Once clarify clears, deny-only approval promotes with Deny only (never Approve).
    tab.chat.questions.pop_front();
    let t_f = t_q + Duration::from_millis(200);
    let (_, cur_front) = snapshot_live_tabs(std::slice::from_ref(&tab), &slots);
    let mut promoted = pt.observe_at(1, true, &owners, cur_front, t_f);
    assert_eq!(promoted.len(), 1);
    let p = promoted.remove(0);
    assert!(p.actionable && !p.allow_approve && p.allow_deny);
    let f_req = build_prompt_request(p, &[]);
    let action_ids: Vec<&str> = f_req.actions.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(action_ids, vec![ACTION_DENY_ID]);
    assert_eq!(f_req.approval_id.as_deref(), Some("apr-deny"));
    let Some(f_prep) = st.prepare_notification(f_req, &bg_ctx(Some("s1")), 1, None, &[], t_f)
    else {
        panic!("promoted deny-only approval not prepared");
    };
    assert_eq!(f_prep.notification.tag, q_prep.notification.tag);
    assert_eq!(f_prep.notification.actions.len(), 1);
    assert_eq!(f_prep.notification.actions[0].id.as_ref(), ACTION_DENY_ID);

    // Other shapes rejected for `"once"` by `Question::allows` also omit Approve.
    for data in [
        json!({ "kind": "command", "command": "", "choices": ["once", "deny"] }),
        json!({ "kind": "command", "command": "ls", "choices": ["session", "deny"] }),
    ] {
        tab.chat.questions.clear();
        tab.chat.questions.push_back(mk_q("apr-x", true, data));
        let (_, snap) = snapshot_live_tabs(std::slice::from_ref(&tab), &slots);
        assert_eq!(snap.len(), 1);
        assert!(!snap[0].allow_approve && snap[0].allow_deny);
    }

    // Default `ObservedPrompt` stays fail-closed even when `actionable` is set.
    let empty_req = build_prompt_request(
        ObservedPrompt {
            kind: NativeNotifyKind::Approval,
            prompt_id: "apr-default".into(),
            actionable: true,
            ..Default::default()
        },
        &[],
    );
    assert!(empty_req.actions.is_empty() && empty_req.approval_id.is_none());
}

#[gpui::test]
fn e11_deny_only_approval_response_rejects_approve_and_accepts_deny(cx: &mut TestAppContext) {
    let (win, mut rx, dec) = live_approval_window(cx, 15, "apr-deny-live");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].chat.questions[0].data["choices"] = json!(["deny"]);
        });
    });
    seed_approval_route(
        cx,
        win,
        "tag-no-once",
        "apr-deny-live",
        Some(dec.clone()),
        15,
        false,
    );
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-no-once"),
        action_id: Some(SharedString::from(ACTION_APPROVE_ID)),
    });
    cx.run_until_parked();
    assert!(drain_approval_rpcs(&mut rx).is_empty());

    seed_approval_route(
        cx,
        win,
        "tag-deny-ok",
        "apr-deny-live",
        Some(dec),
        15,
        false,
    );
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("tag-deny-ok"),
        action_id: Some(SharedString::from(ACTION_DENY_ID)),
    });
    cx.run_until_parked();
    let rpcs = drain_approval_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0]["prompt_id"], "apr-deny-live");
    assert_eq!(rpcs[0]["choice"], "deny");
}

#[path = "native_notify_f16_tests.rs"]
mod f16_tests;
