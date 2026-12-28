use std::time::{Duration, Instant};

use wings_protocol::core::Phase;
use wings_shell::model::StatusBarModel;

use super::*;

fn input(now: Instant) -> HoldInput {
    HoldInput {
        phase: Phase::Online,
        machine: MachineKey {
            connection_id: "c1".into(),
            url: "http://127.0.0.1:8080".into(),
        },
        profile: "default".into(),
        has_tab: true,
        view_id: 1,
        view_binding: 0,
        session_id: "s1".into(),
        runtime_id: String::new(),
        live_views: None,
        owner_online: true,
        opening: false,
        retry: false,
        busy: true,
        continuing: false,
        metrics_loading: false,
        metrics_total: Some(500_000),
        model_key: ("anthropic".into(), "claude".into()),
        row_cwd: None,
        status_bar_open: true,
        now,
    }
}

fn full_bar() -> StatusBarModel {
    StatusBarModel {
        cwd: Some("/home/dev/wings".into()),
        cwd_is_home: false,
        running_timer: Some("9:42".into()),
        context_used: Some(347_800),
        context_max: Some(1_000_000),
        context_pct: Some(35.0),
        context_bar: Some("[███░░░░░░░] 35%".into()),
        compressions: Some(1),
        cache_hit_pct: Some(88.0),
        cache_live: true,
        prompt_cache_label: Some("Cache live · 54m".into()),
        cache_miss: Some(Arc::default()),
        tokens_per_sec: Some(84.0),
        session_timer: Some("9:42".into()),
        plan_usage: Some("Today 42%".into()),
        system_resources: Some("GPU 0% · 0G/24G".into()),
        mode_label: Some("Off".into()),
        approvals_off: true,
        approvals_unread: false,
        client_version: Some("0.1.0".into()),
        backend_version: Some("1.2.3".into()),
        backend_update_available: true,
        backend_update_hint: Some("(+5)".into()),
        ..StatusBarModel::default()
    }
}

#[test]
fn transient_reconnect_keeps_every_same_scope_chip_and_resumes_session_timer() {
    let t0 = Instant::now();
    let mut hold = StatusHold::default();
    let mut bar = full_bar();
    let s0 = hold.reconcile(&input(t0), &mut bar);

    // Mid-turn drop: protocol clears metrics, approval mode, resources, and update hint.
    let mut lost = input(t0 + Duration::from_secs(5));
    lost.phase = Phase::Lost;
    lost.owner_online = false;
    let mut empty = StatusBarModel::default();
    let s1 = hold.reconcile(&lost, &mut empty);
    assert_eq!(s1, s0);
    assert_eq!(empty.cwd.as_deref(), Some("/home/dev/wings"));
    assert_eq!(empty.running_timer.as_deref(), Some("9:42"));
    assert_eq!(empty.context_used, Some(347_800));
    assert_eq!(empty.context_bar.as_deref(), Some("[███░░░░░░░] 35%"));
    assert_eq!(empty.cache_hit_pct, Some(88.0));
    assert_eq!(
        empty.prompt_cache_label.as_deref(),
        Some("Cache live · 54m")
    );
    assert!(empty.cache_miss.is_some());
    assert_eq!(empty.tokens_per_sec, Some(84.0));
    assert_eq!(empty.session_timer.as_deref(), Some("9:42"));
    assert_eq!(empty.plan_usage.as_deref(), Some("Today 42%"));
    // `system_resources` holding is owned by `system_resources_poll` (ba63308d), not `StatusHold`.
    assert_eq!(empty.system_resources, None);
    assert_eq!(empty.mode_label.as_deref(), Some("Off"));
    assert!(empty.approvals_off);
    assert!(empty.approvals_unread);
    assert_eq!(empty.backend_version.as_deref(), Some("1.2.3"));
    assert_eq!(empty.backend_update_hint.as_deref(), Some("(+5)"));

    // Reconnected, before approvals.mode read completes, and protocol reset session_timer to 0:00.
    let mut online = input(t0 + Duration::from_secs(10));
    let mut resumed = StatusBarModel {
        cwd: Some("/home/dev/wings".into()),
        mode_label: Some("Unknown".into()),
        approvals_unread: true,
        session_timer: Some("0:00".into()),
        running_timer: Some("9:52".into()),
        backend_version: Some("1.2.3".into()),
        backend_update_available: true,
        backend_update_hint: Some("(+5)".into()),
        ..StatusBarModel::default()
    };
    hold.reconcile(&online, &mut resumed);
    assert_eq!(resumed.mode_label.as_deref(), Some("Off"));
    assert!(resumed.approvals_unread);
    assert_eq!(resumed.session_timer.as_deref(), Some("9:52"));

    // Approval read settles back to Smart: unread clears and new label takes over.
    online.now = t0 + Duration::from_secs(11);
    resumed.mode_label = Some("Smart".into());
    resumed.approvals_off = false;
    resumed.approvals_unread = false;
    hold.reconcile(&online, &mut resumed);
    assert_eq!(resumed.mode_label.as_deref(), Some("Smart"));
    assert!(!resumed.approvals_off);
    assert!(!resumed.approvals_unread);
}

#[test]
fn never_leaks_across_chat_agent_or_machine_switches_or_setup() {
    let t0 = Instant::now();
    let mut hold = StatusHold::default();
    let mut bar = full_bar();
    let s0 = hold.reconcile(&input(t0), &mut bar);

    // Different chat: drops chat-scoped fields, keeps agent & machine fields, bumps scope.
    let mut other_chat = input(t0);
    other_chat.session_id = "s2".into();
    other_chat.opening = true;
    other_chat.row_cwd = Some(Some("/home/dev/other".into()));
    let mut b_chat = StatusBarModel {
        approvals_unread: true,
        ..StatusBarModel::default()
    };
    let s1 = hold.reconcile(&other_chat, &mut b_chat);
    assert_ne!(s1, s0);
    assert_eq!(b_chat.cwd.as_deref(), Some("/home/dev/other"));
    assert_eq!(b_chat.context_used, None);
    assert_eq!(b_chat.running_timer, None);
    assert_eq!(b_chat.tokens_per_sec, None);
    assert_eq!(b_chat.cache_miss, None);
    assert_eq!(b_chat.system_resources, None);
    assert_eq!(b_chat.mode_label.as_deref(), Some("Off"));

    // Different agent: drops approval mode & plan usage, keeps machine fields.
    let mut other_agent = input(t0);
    other_agent.profile = "ops".into();
    other_agent.owner_online = false;
    let mut b_agent = StatusBarModel::default();
    let s2 = hold.reconcile(&other_agent, &mut b_agent);
    assert_ne!(s2, s1);
    assert_eq!(b_agent.mode_label, None);
    assert_eq!(b_agent.plan_usage, None);
    assert_eq!(b_agent.system_resources, None);

    // Different machine: drops hardware & backend version too.
    let mut other_machine = input(t0);
    other_machine.machine.url = "https://other.example".into();
    other_machine.phase = Phase::Lost;
    other_machine.owner_online = false;
    let mut b_machine = StatusBarModel::default();
    let s3 = hold.reconcile(&other_machine, &mut b_machine);
    assert_ne!(s3, s2);
    assert_eq!(b_machine.system_resources, None);
    assert_eq!(b_machine.backend_version, None);

    // Phase::Setup clears everything.
    hold.reconcile(&input(t0), &mut full_bar());
    let mut setup = input(t0);
    setup.phase = Phase::Setup;
    let mut b_setup = StatusBarModel::default();
    hold.reconcile(&setup, &mut b_setup);
    assert_eq!(b_setup.system_resources, None);
    assert_eq!(b_setup.context_used, None);
}

#[test]
fn a_miss_count_without_a_cache_window_is_held_on_its_own() {
    let t0 = Instant::now();
    let mut hold = StatusHold::default();
    let counted = |label: Option<&str>| StatusBarModel {
        prompt_cache_label: label.map(str::to_owned),
        cache_miss: Some(Arc::default()),
        ..StatusBarModel::default()
    };
    hold.reconcile(&input(t0), &mut counted(Some("Cache cold")));
    // The route changed to one that names no window: the old label is gone for good.
    hold.reconcile(&input(t0), &mut counted(None));
    let mut lost = StatusBarModel::default();
    hold.reconcile(&input(t0), &mut lost);
    assert_eq!((lost.prompt_cache_label, lost.cache_live), (None, false));
    assert!(lost.cache_miss.is_some());
}

#[test]
fn running_timer_holds_while_continuing_and_clears_when_turn_ends() {
    let t0 = Instant::now();
    let mut hold = StatusHold::default();
    let s0 = hold.reconcile(&input(t0), &mut full_bar());

    // Continuing/paused between sub-steps keeps running_timer.
    let mut cont = input(t0);
    cont.busy = false;
    cont.continuing = true;
    let mut b = full_bar();
    b.running_timer = None;
    assert_eq!(hold.reconcile(&cont, &mut b), s0);
    assert_eq!(b.running_timer.as_deref(), Some("9:42"));

    // Real turn end clears running_timer and bumps scope.
    let mut done = input(t0);
    done.busy = false;
    done.continuing = false;
    b.running_timer = None;
    assert_ne!(hold.reconcile(&done, &mut b), s0);
    assert_eq!(b.running_timer, None);
}

#[test]
fn per_window_session_timer_anchors_match_desktop_contract() {
    let t0 = Instant::now();
    let s = |n| t0 + Duration::from_secs(n);
    let inp = |now, view, binding, sid: &str, rt: &str, views: &[u64]| HoldInput {
        view_id: view,
        view_binding: binding,
        session_id: sid.into(),
        runtime_id: rt.into(),
        live_views: Some(views.to_vec()),
        busy: false,
        ..input(now)
    };
    let bar_with = |raw: Option<&str>| StatusBarModel {
        session_timer: raw.map(str::to_owned),
        ..full_bar()
    };

    let (mut w1, mut w2) = (StatusHold::default(), StatusHold::default());
    let mut b = bar_with(Some("0:00"));
    w1.reconcile(&inp(s(0), 1, 0, "a", "rt-a", &[1, 2]), &mut b);
    assert_eq!(b.session_timer.as_deref(), Some("0:00"));

    // Warm switch A -> B -> A in window 1 keeps A's original anchor.
    let mut b = bar_with(Some("0:00"));
    w1.reconcile(&inp(s(30), 2, 0, "b", "rt-b", &[1, 2]), &mut b);
    assert_eq!(b.session_timer.as_deref(), Some("0:00"));
    let mut b = bar_with(Some("0:45"));
    w1.reconcile(&inp(s(45), 1, 0, "a", "rt-a", &[1, 2]), &mut b);
    assert_eq!(b.session_timer.as_deref(), Some("0:45"));

    // Second window opens the same shared chat later: independent anchor, neither resets the other.
    let mut b2 = bar_with(Some("1:00"));
    w2.reconcile(&inp(s(60), 1, 0, "a", "rt-a", &[1]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:00"));
    let mut b1 = bar_with(Some("1:00"));
    w1.reconcile(&inp(s(60), 1, 0, "a", "rt-a", &[1, 2]), &mut b1);
    assert_eq!(b1.session_timer.as_deref(), Some("1:00"));

    // Window 1 closes view 1 (moves to tabs_elsewhere) while window 2 keeps it; reopening restarts window 1 only.
    let mut b1 = bar_with(Some("0:40"));
    w1.reconcile(&inp(s(70), 2, 0, "b", "rt-b", &[2]), &mut b1);
    let mut b1 = bar_with(Some("1:30"));
    w1.reconcile(&inp(s(90), 1, 0, "a", "rt-a", &[1, 2]), &mut b1);
    assert_eq!(b1.session_timer.as_deref(), Some("0:00"));
    let mut b2 = bar_with(Some("1:30"));
    w2.reconcile(&inp(s(90), 1, 0, "a", "rt-a", &[1]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:30"));

    // Transient reconnect with same runtime ID keeps window 2's anchor.
    let mut lost = inp(s(100), 1, 0, "a", "rt-a", &[1]);
    lost.phase = Phase::Lost;
    lost.owner_online = false;
    let mut b2 = bar_with(None);
    w2.reconcile(&lost, &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:30"));
    let mut b2 = bar_with(Some("0:00"));
    w2.reconcile(&inp(s(160), 1, 0, "a", "rt-a", &[1]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("1:40"));

    // Reconnect after backend restart (new runtime ID) restarts at 0:00.
    let mut b2 = bar_with(None);
    w2.reconcile(&lost, &mut b2);
    let mut b2 = bar_with(Some("0:00"));
    w2.reconcile(&inp(s(170), 1, 0, "a", "rt-a-2", &[1]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:00"));

    // Binding bump (profile/connection shelf) and in-place replacement (new view_id) restart at 0:00.
    let mut b2 = bar_with(Some("0:10"));
    w2.reconcile(&inp(s(180), 1, 1, "a", "rt-a-2", &[1]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:00"));
    let mut b2 = bar_with(Some("0:10"));
    w2.reconcile(&inp(s(190), 3, 0, "c", "rt-c", &[3]), &mut b2);
    assert_eq!(b2.session_timer.as_deref(), Some("0:00"));
}
