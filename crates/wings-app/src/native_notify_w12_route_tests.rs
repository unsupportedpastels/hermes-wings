//! Cross-profile notification routing regression tests (N3).
use super::super::super::*;
use super::super::{APP_DISPLAY_NAME, TEST_APP_ID, bg_ctx};
use crate::globals::register_globals;
use crate::workspace::sounds_glue::{
    PromptTracker, SEED_QUIET_MS, SoundsTracker, build_turn_request, prompt_owner_key,
    snapshot_live_client, snapshot_live_tabs,
};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{SharedString, SystemNotificationResponse, TestAppContext};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;

fn bring_online(client: &mut Client, rx: &mut UnboundedReceiver<Command>) -> u64 {
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let mut roster_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "profiles.list"
        {
            roster_id = Some(id);
        }
    }
    roster_id.expect("profiles.list rpc")
}

fn drain_cmds(rx: &mut UnboundedReceiver<Command>) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            // `w.activate_window()` may emit `Command::ProbeLiveness` (`gateway.ping`) on open sockets.
            Command::ProbeLiveness => None,
            Command::Rpc { method, params, .. } => Some(format!("rpc:{method}:{params}")),
            Command::Fork { slot, .. } => Some(format!("fork:{slot}")),
            Command::Connect(cn) => Some(format!("connect:{}", cn.profile)),
            Command::Disconnect => Some("disconnect".into()),
            Command::Reply { id, .. } => Some(format!("reply:{id}")),
            Command::Notify { method, params } => Some(format!("notify:{method}:{params}")),
        })
        .collect()
}

fn make_conn(profile: &str) -> Connection {
    Connection {
        url: "https://primary.example.test".into(),
        token: "tok-syn".into(),
        profile: profile.into(),
        oauth: false,
    }
}

fn turn_route(
    seq: u64,
    win: WindowHandle<WingsWorkspace>,
    owner: (&str, u64, Option<u64>),
    sessions: (&str, Option<&str>),
    gen_id: u64,
) -> PendingNotifyRoute {
    PendingNotifyRoute {
        seq,
        kind: NativeNotifyKind::TurnDone,
        window_id: Some(win.window_id()),
        profile: Some(owner.0.into()),
        slot: Some(owner.1),
        view_id: owner.2,
        session_id: Some(sessions.0.into()),
        focus_session_id: sessions.1.map(str::to_owned),
        approval_id: None,
        approval_decision: None,
        activate: None,
        action_activates: HashMap::new(),
        connection_generation: gen_id,
        from_webview: false,
    }
}

struct TwoProfileEnv {
    win: WindowHandle<WingsWorkspace>,
    alpha_rx: UnboundedReceiver<Command>,
    beta_rx: UnboundedReceiver<Command>,
    alpha_slot: u64,
    alpha_vid: u64,
    beta_slot: u64,
    beta_vid: u64,
}

fn two_profile_window(cx: &mut TestAppContext, beta_session: &str, gen_id: u64) -> TwoProfileEnv {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.notification_generation = gen_id;
    client.connect(make_conn("alpha"));
    let _ = rx.try_recv();
    let rid = bring_online(&mut client, &mut rx);
    client.event(Event::Result {
        id: rid,
        result: Ok(json!({
            "profiles": [
                {"name": "alpha", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "beta", "last_session": null, "canonical_session": null, "worker_session": null}
            ]
        })),
    });
    let alpha_slot = client.agent_slot();
    let alpha_vid = client.tabs[0].view_id;
    client.tabs[0].chat.id = "A".into();
    client.tabs[0].chat.stored = "A".into();
    client.tabs[0].chat.title = "Alpha Work".into();
    assert!(client.new_agent_tab("beta"));
    let (beta_slot, mut beta_rx) = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("fork beta");
    let _ = beta_rx.try_recv();
    client.event(Event::Agent {
        slot: beta_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    client.event(Event::Agent {
        slot: beta_slot,
        event: Box::new(Event::Connected),
    });
    let beta_idx = client
        .tabs
        .iter()
        .position(|t| t.profile == "beta")
        .expect("beta tab");
    let beta_vid = client.tabs[beta_idx].view_id;
    client.tabs[beta_idx].chat.id = beta_session.into();
    client.tabs[beta_idx].chat.stored = beta_session.into();
    client.tabs[beta_idx].chat.title = "Beta Work".into();
    client.select(beta_idx);
    while rx.try_recv().is_ok() {}
    while beta_rx.try_recv().is_ok() {}

    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        cx.set_app_identity(TEST_APP_ID, APP_DISPLAY_NAME);
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.connection_generation = gen_id;
        ws.sync_live_after(w, cx);
        install_notification_response_handler(cx);
    })
    .expect("init window");
    while rx.try_recv().is_ok() {}
    while beta_rx.try_recv().is_ok() {}
    TwoProfileEnv {
        win,
        alpha_rx: rx,
        beta_rx,
        alpha_slot,
        alpha_vid,
        beta_slot,
        beta_vid,
    }
}

#[gpui::test]
fn n3_cross_profile_click_activates_alpha_without_overwriting_beta(cx: &mut TestAppContext) {
    let TwoProfileEnv {
        win,
        mut alpha_rx,
        mut beta_rx,
        alpha_slot,
        alpha_vid,
        beta_vid,
        ..
    } = two_profile_window(cx, "B", 11);

    let (req, alpha_tag) = win
        .update(cx, |_, _, cx| {
            let mut tracker = SoundsTracker::default();
            tracker.note_profile_slot("alpha", alpha_slot);
            let mut st = NativeNotifyState::default();
            st.note_session("A");
            let tabs = &cx.global::<Pcg>().0.tabs;
            let (meta, _) = snapshot_live_tabs(tabs, &tracker.profile_slots);
            let r = build_turn_request(
                NativeNotifyKind::TurnDone,
                "A",
                meta.get(&alpha_vid),
                "Done",
                &[],
            );
            assert_eq!(r.profile.as_deref(), Some("alpha"));
            assert_eq!(r.slot, Some(alpha_slot));
            assert_eq!(r.view_id, Some(alpha_vid));
            let prep = st
                .prepare_notification(
                    r.clone(),
                    &bg_ctx(Some("B")),
                    11,
                    Some(win.window_id()),
                    &[],
                    Instant::now(),
                )
                .expect("prepare alpha turnDone");
            let tag = prep.notification.tag.to_string();
            let route = st.pending_routes.get(&tag).expect("stored route").clone();
            cx.update_default_global::<NativeNotifyState, _>(|g, _| {
                g.pending_routes.insert(tag.clone(), route);
            });
            (r, tag)
        })
        .expect("seed route");
    assert_eq!(req.focus_session_id.as_deref(), Some("A"));

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(alpha_tag),
        action_id: None,
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.profile(), "alpha");
        assert_eq!(c.tabs[c.selected].view_id, alpha_vid);
        assert_eq!(c.tabs[c.selected].chat.stored, "A");
        let beta = c
            .tabs
            .iter()
            .find(|t| t.view_id == beta_vid)
            .expect("beta preserved");
        assert_eq!(beta.profile, "beta");
        assert_eq!(beta.chat.stored, "B");
    });
    let beta_cmds = drain_cmds(&mut beta_rx);
    assert!(beta_cmds.is_empty(), "beta received: {beta_cmds:?}");

    // Close alpha/A, switch back to beta/B, click alert -> opens new tab under alpha, keeps beta/B.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let bi = g.0.index_of(beta_vid).expect("beta idx");
            g.0.select(bi);
            let ai = g.0.index_of(alpha_vid).expect("alpha idx");
            g.0.close(ai);
        });
        let r = turn_route(
            2,
            win,
            ("alpha", alpha_slot, Some(alpha_vid)),
            ("rt-A", Some("stored-A")),
            11,
        );
        cx.update_default_global::<NativeNotifyState, _>(|st, _| {
            st.pending_routes.insert("alpha-closed".into(), r);
        });
    });
    while alpha_rx.try_recv().is_ok() {}
    while beta_rx.try_recv().is_ok() {}
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("alpha-closed"),
        action_id: None,
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.profile(), "alpha");
        let sel = &c.tabs[c.selected];
        assert_eq!(sel.profile, "alpha");
        assert!(sel.owns_session("stored-A"));
        assert_ne!(sel.view_id, beta_vid);
        let beta = c
            .tabs
            .iter()
            .find(|t| t.view_id == beta_vid)
            .expect("beta preserved");
        assert_eq!(beta.profile, "beta");
        assert_eq!(beta.chat.stored, "B");
    });
    let beta_cmds = drain_cmds(&mut beta_rx);
    assert!(beta_cmds.is_empty(), "beta received: {beta_cmds:?}");
    let alpha_resumed = std::iter::from_fn(|| alpha_rx.try_recv().ok()).any(|c| {
        matches!(c, Command::Rpc { method, params, .. } if method == "session.resume" && params["session_id"] == "stored-A")
    });
    assert!(alpha_resumed, "alpha must resume stored-A");
}

#[gpui::test]
fn n3_same_session_id_across_profiles_does_not_hit_beta(cx: &mut TestAppContext) {
    let TwoProfileEnv {
        win,
        mut beta_rx,
        alpha_slot,
        alpha_vid,
        beta_vid,
        ..
    } = two_profile_window(cx, "A", 12);
    cx.update(|cx| {
        let r = turn_route(1, win, ("alpha", alpha_slot, None), ("A", None), 12);
        cx.update_default_global::<NativeNotifyState, _>(|st, _| {
            st.pending_routes.insert("alpha-dup".into(), r);
        });
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from("alpha-dup"),
        action_id: None,
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.profile(), "alpha");
        assert_eq!(c.tabs[c.selected].view_id, alpha_vid);
        assert_ne!(c.tabs[c.selected].view_id, beta_vid);
    });
    let beta_cmds = drain_cmds(&mut beta_rx);
    assert!(beta_cmds.is_empty(), "beta received: {beta_cmds:?}");
}

#[gpui::test]
fn n3_unavailable_profile_or_wrong_slot_leaves_beta_untouched(cx: &mut TestAppContext) {
    let TwoProfileEnv {
        win,
        mut beta_rx,
        beta_slot,
        beta_vid,
        ..
    } = two_profile_window(cx, "B", 13);
    cx.update(|cx| {
        let r1 = turn_route(1, win, ("ghost", 99, None), ("X", None), 13);
        let r2 = turn_route(2, win, ("beta", beta_slot + 50, None), ("Y", None), 13);
        cx.update_default_global::<NativeNotifyState, _>(|st, _| {
            st.pending_routes.insert("missing-profile".into(), r1);
            st.pending_routes.insert("wrong-slot".into(), r2);
        });
    });
    for tag in ["missing-profile", "wrong-slot"] {
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: SharedString::from(tag),
            action_id: None,
        });
        cx.run_until_parked();
    }
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.profile(), "beta");
        assert_eq!(c.tabs[c.selected].view_id, beta_vid);
        assert_eq!(c.tabs[c.selected].chat.stored, "B");
    });
    let beta_cmds = drain_cmds(&mut beta_rx);
    assert!(beta_cmds.is_empty(), "beta received: {beta_cmds:?}");
}

#[gpui::test]
fn e10_parked_alpha_reconnect_suppresses_replay_without_disturbing_beta(cx: &mut TestAppContext) {
    assert_ne!(
        prompt_owner_key("alpha", Some("https://a.example.test")),
        prompt_owner_key("alpha", Some("https://b.example.test"))
    );
    let TwoProfileEnv {
        win: _win,
        mut alpha_rx,
        mut beta_rx,
        alpha_slot,
        alpha_vid,
        beta_slot,
        beta_vid,
    } = two_profile_window(cx, "B", 14);
    let mk_apr = |id: &str, gen_id: u64| wings_protocol::core::Question {
        id: json!(id),
        generation: Some(gen_id),
        approval: true,
        data: json!({
            "kind": "command",
            "command": "echo ok",
            "choices": ["once", "deny"]
        }),
        answer: String::new(),
        answers: Value::Null,
        waiting: false,
    };
    let slots = HashMap::from([
        ("alpha".to_owned(), alpha_slot),
        ("beta".to_owned(), beta_slot),
    ]);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut pt = PromptTracker::default();
    let alpha_key = prompt_owner_key("alpha", Some("https://primary.example.test"));
    let beta_key = prompt_owner_key("beta", Some("https://primary.example.test"));
    let step = |cx: &mut TestAppContext,
                pt: &mut PromptTracker,
                sel_conn: bool,
                ms: u64|
     -> (HashSet<String>, Vec<String>) {
        cx.update(|cx| {
            let snap = snapshot_live_client(&cx.global::<Pcg>().0, sel_conn, &slots);
            let added = pt.observe_at(14, true, &snap.online_owners, snap.prompts, at(ms));
            (
                snap.online_owners,
                added.into_iter().map(|p| p.prompt_id).collect(),
            )
        })
    };

    // Seed with an existing alpha approval while online beta is selected; let baseline expire.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let Some(ai) = g.0.index_of(alpha_vid) else {
                panic!("alpha tab missing");
            };
            g.0.tabs[ai].chat.generation = 1;
            g.0.tabs[ai].chat.questions.push_back(mk_apr("apr-old", 1));
        });
    });
    let (owners, added) = step(cx, &mut pt, true, 0);
    assert!(owners.contains(&alpha_key) && owners.contains(&beta_key) && added.is_empty());
    assert!(step(cx, &mut pt, true, 5_000).1.is_empty());

    // Disconnect parked alpha at 6,000 ms while beta remains selected and online.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Agent {
                slot: alpha_slot,
                event: Box::new(Event::Disconnected("Gateway closed the connection".into())),
            });
            let Some(ai) = g.0.index_of(alpha_vid) else {
                panic!("alpha tab missing");
            };
            assert_eq!(g.0.profile(), "beta");
            assert_eq!(g.0.phase, Phase::Online);
            assert_eq!(g.0.phase_for(&g.0.tabs[ai]), Phase::Lost);
            assert!(g.0.tabs[ai].chat.questions.is_empty());
        });
    });
    let (owners, added) = step(cx, &mut pt, true, 6_000);
    assert!(!owners.contains(&alpha_key) && owners.contains(&beta_key) && added.is_empty());

    // Reconnect parked alpha at 6,500 ms; its quiet baseline restarts to 10,500 ms.
    let resume_id = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let Some((timer_id, _)) = g.0.retry_timer() else {
                panic!("alpha retry timer missing");
            };
            assert!(g.0.retry_due(timer_id));
            g.0.event(Event::Agent {
                slot: alpha_slot,
                event: Box::new(Event::Connecting(String::new())),
            });
            g.0.event(Event::Agent {
                slot: alpha_slot,
                event: Box::new(Event::Connected),
            });
            assert_eq!(g.0.profile(), "beta");
        });
        std::iter::from_fn(|| alpha_rx.try_recv().ok()).find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
            _ => None,
        })
    });
    let Some(resume_id) = resume_id else {
        panic!("alpha session.resume rpc missing");
    };
    let (owners, added) = step(cx, &mut pt, true, 6_500);
    assert!(owners.contains(&alpha_key) && owners.contains(&beta_key) && added.is_empty());

    // Replay alpha's approval at +250 ms (6,750 ms): suppressed (0 alerts).
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Agent {
                slot: alpha_slot,
                event: Box::new(Event::Result {
                    id: resume_id,
                    result: Ok(json!({
                        "session_id": "A",
                        "stored_session_id": "A",
                        "subscription_id": "sub-a2",
                        "execution_generation": 1,
                        "prompts": [{
                            "kind": "approval",
                            "prompt_id": "apr-old",
                            "execution_generation": 1,
                            "command": "echo ok",
                            "choices": ["once", "deny"]
                        }]
                    })),
                }),
            });
            let Some(ai) = g.0.index_of(alpha_vid) else {
                panic!("alpha tab missing");
            };
            assert!(!g.0.opening_tab(alpha_vid));
            assert_eq!(g.0.tabs[ai].chat.questions.len(), 1);
        });
    });
    assert!(step(cx, &mut pt, true, 6_750).1.is_empty());

    // Genuine new prompt on unrelated online beta still emits 1 alert during alpha's quiet window.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let Some(bi) = g.0.index_of(beta_vid) else {
                panic!("beta tab missing");
            };
            g.0.tabs[bi].chat.generation = 1;
            g.0.tabs[bi].chat.questions.push_back(mk_apr("apr-beta", 1));
        });
    });
    assert_eq!(step(cx, &mut pt, true, 6_800).1, vec!["apr-beta"]);

    // After alpha's 4-second quiet window ends, replayed prompt stays silent; new prompt emits.
    assert!(step(cx, &mut pt, true, 6_500 + SEED_QUIET_MS).1.is_empty());
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let Some(ai) = g.0.index_of(alpha_vid) else {
                panic!("alpha tab missing");
            };
            g.0.tabs[ai]
                .chat
                .questions
                .push_back(mk_apr("apr-alpha-new", 1));
        });
    });
    assert_eq!(
        step(cx, &mut pt, true, 6_600 + SEED_QUIET_MS).1,
        vec!["apr-alpha-new"]
    );

    // Dropping selected beta while parked alpha stays online must not suppress alpha's new prompts.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Agent {
                slot: beta_slot,
                event: Box::new(Event::Disconnected("Gateway closed the connection".into())),
            });
            let Some(ai) = g.0.index_of(alpha_vid) else {
                panic!("alpha tab missing");
            };
            g.0.tabs[ai]
                .chat
                .questions
                .push_back(mk_apr("apr-alpha-2", 1));
        });
    });
    let (owners, added) = step(cx, &mut pt, false, 6_700 + SEED_QUIET_MS);
    assert!(owners.contains(&alpha_key) && !owners.contains(&beta_key));
    assert_eq!(added, vec!["apr-alpha-2"]);
    while beta_rx.try_recv().is_ok() {}
}

#[gpui::test]
fn int14_s2_webview_notifications_stay_tied_to_window_and_dedupe_across_windows(
    cx: &mut TestAppContext,
) {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::workspace::{ConnectionMode, WingsWorkspace};

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let w2 = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let (wid1, wid2) = (w1.window_id(), w2.window_id());
    let (e1, e2) = (
        w1.entity(cx).unwrap().entity_id(),
        w2.entity(cx).unwrap().entity_id(),
    );

    // 1. Unit check on prepare_for_windows: a page in w2 cannot hijack w1's window/session
    //    via BackgroundDone (either with w1's sessionId or with sessionId omitted).
    let now = std::time::Instant::now();
    let mut st = NativeNotifyState::default();
    st.record_win(
        e1,
        wid1,
        false,
        true,
        Some("default".into()),
        Some("s1".into()),
    );
    st.record_win(
        e2,
        wid2,
        false,
        true,
        Some("default".into()),
        Some("s2".into()),
    );
    let steal = parse_bridge_request(&json!({
        "kind": "backgroundDone",
        "sessionId": "s1",
        "title": "Done",
        "body": "ok",
    }));
    assert!(
        prepare_for_windows(&mut st, steal, &bg_ctx(Some("s2")), Some(wid2), 0, &[], now).is_none(),
        "page in w2 must not retarget BackgroundDone onto w1's session"
    );

    // Sessionless global BackgroundDone from w2's page stays pinned to wid2 (even if w1
    // also has active_session_id == None) and dedupes a duplicate from w1's page.
    st.record_win(e1, wid1, false, true, Some("default".into()), None);
    st.record_win(e2, wid2, false, true, Some("default".into()), None);
    let global_bg = parse_bridge_request(&json!({
        "kind": "backgroundDone",
        "tag": "bg-global-1",
        "title": "Done",
        "body": "ok",
    }));
    let first = prepare_for_windows(
        &mut st,
        global_bg.clone(),
        &bg_ctx(None),
        Some(wid2),
        0,
        &[],
        now,
    )
    .expect("w2 global BackgroundDone prepared");
    let tag1 = first.notification.tag.as_ref().to_owned();
    assert_eq!(
        st.pending_routes.get(&tag1).and_then(|r| r.window_id),
        Some(wid2),
        "w2 page notification must stay tied to wid2"
    );
    assert!(
        prepare_for_windows(&mut st, global_bg, &bg_ctx(None), Some(wid1), 0, &[], now).is_none(),
        "duplicate page notification from w1 must be suppressed"
    );

    // 2. End-to-end across two windows: identical guest.notify (inbox) from w2 then w1
    //    registers exactly one pending route tied to wid2; clicking opens Inbox in w2 only.
    let inbox_req = parse_bridge_request(&json!({
        "kind": "inbox",
        "tag": "inbox:r-int14-s2",
        "activate": "/inbox",
        "title": "Morning brief",
        "body": "Ready",
    }));
    cx.update(|cx| {
        install_notification_response_handler(cx);
        cx.update_default_global::<NativeNotifyState, _>(|st, _| {
            st.pending_routes.clear();
            st.dedupe.clear();
            st.record_win(e1, wid1, false, true, Some("default".into()), None);
            st.record_win(e2, wid2, false, true, Some("default".into()), None);
            let p = prepare_for_windows(
                st,
                inbox_req.clone(),
                &bg_ctx(None),
                Some(wid2),
                0,
                &[],
                now,
            )
            .expect("w2 inbox prepared");
            assert!(
                prepare_for_windows(st, inbox_req, &bg_ctx(None), Some(wid1), 0, &[], now)
                    .is_none(),
                "w1 duplicate inbox must be deduped"
            );
            assert_eq!(st.pending_routes.len(), 1);
            let tag = p.notification.tag.as_ref().to_owned();
            assert_eq!(
                st.pending_routes.get(&tag).and_then(|r| r.window_id),
                Some(wid2)
            );
        });
    });
    let tag = cx.read(|cx| {
        cx.global::<NativeNotifyState>()
            .pending_routes
            .keys()
            .next()
            .cloned()
            .expect("single pending route")
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: SharedString::from(tag),
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(
        w2.read_with(cx, |ws, _| ws.shell.active_nav).unwrap(),
        NavDestination::Inbox,
        "clicking w2's page notification must open Inbox in w2"
    );
    assert_eq!(
        w1.read_with(cx, |ws, _| ws.shell.active_nav).unwrap(),
        NavDestination::Chats,
        "w1 must stay on Chats"
    );
}

#[gpui::test]
fn inbox_without_explicit_profile_stays_with_the_page_owner(cx: &mut TestAppContext) {
    let env = two_profile_window(cx, "B", 11);
    let tag = cx.update(|cx| {
        let req = parse_bridge_request(
            &json!({"kind":"inbox", "title":"Report", "activate":"/inbox", "global":true}),
        );
        let mut ctx = bg_ctx(Some("A"));
        ctx.active_profile = Some("alpha".into());
        cx.default_global::<NativeNotifyState>()
            .prepare_notification(
                req,
                &ctx,
                11,
                Some(env.win.window_id()),
                &[],
                Instant::now(),
            )
            .unwrap()
            .notification
            .tag
    });
    let owner = cx.update(|cx| {
        cx.global::<NativeNotifyState>().pending_routes[tag.as_ref()]
            .profile
            .clone()
    });
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag,
        action_id: None,
    });
    cx.run_until_parked();
    env.win
        .read_with(cx, |ws, _| {
            if ws.shell.active_nav == NavDestination::Inbox {
                assert_eq!(ws.workspace.active_profile, "alpha");
            }
        })
        .unwrap();
    assert_eq!(owner.as_deref(), Some("alpha"));
}
