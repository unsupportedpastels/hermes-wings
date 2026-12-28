use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::subagents::{LiveWorkEntry, SubagentProgress, SubagentStatus};
use wings_protocol::core::{Client, Phase, Session, Tab};
use wings_protocol::quit_guard::{QUIT_CANCEL_LABEL, QUIT_CONFIRM_LABEL, REMOTE_QUIT_BODY};
use wings_shell::model::{TabActivity, TabItem};
use wings_transcript::model::TranscriptMessage;

use super::*;
use crate::RuntimeOptions;
use crate::bootstrap::{CloseWindow, Quit, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, register_globals};
use crate::install_test_guards;
use crate::runtime::RuntimeHandle;
use crate::window_bounds;
use crate::workspace::{ConnectionMode, WingsWorkspace};

fn open_fixture_window(
    cx: &mut gpui::TestAppContext,
    base: LoadedWorkspace,
) -> gpui::WindowHandle<WingsWorkspace> {
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.add_window(|window, cx| {
        let mut ws = WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx);
        window_bounds::attach(&mut ws, None, window, cx);
        ws
    })
}

#[test]
fn bypass_predicate_covers_isolation_presets_exit_timer_headless_and_confirmed() {
    install_test_guards();
    let plain = RuntimeOptions::default();
    assert!(!should_bypass_with(false, Some(&plain), false));
    assert!(!should_bypass_with(false, None, false));
    assert!(should_bypass_with(true, Some(&plain), false));
    assert!(should_bypass_with(false, Some(&plain), true));

    for opts in [
        RuntimeOptions {
            state_preset: Some("ready".into()),
            ..RuntimeOptions::default()
        },
        RuntimeOptions {
            exit_after_ms: Some(100),
            ..RuntimeOptions::default()
        },
        RuntimeOptions {
            headless_smoke: true,
            ..RuntimeOptions::default()
        },
    ] {
        assert!(should_bypass_with(false, Some(&opts), false), "{opts:?}");
    }
}

#[gpui::test]
fn collects_and_deduplicates_live_client_and_fixture_active_work(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.tabs[0].chat.busy = true;
    client.tabs[0].chat.id = "s-1".into();
    client.tabs[0].chat.stored = "s-1".into();
    client.tabs[0].chat.title = "Deploy fix".into();
    client.sessions.push(Session {
        id: "s-1".into(),
        title: "Deploy fix".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: true,
    });
    client.sessions.push(Session {
        id: "s-2".into(),
        title: "Audit logs".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: true,
    });
    let mut sub_tab = Tab::new(2);
    sub_tab.chat.id = "s-3".into();
    sub_tab.chat.title = "Subagent run".into();
    sub_tab.chat.subagents.push(SubagentProgress {
        id: "sub-1".into(),
        parent_id: None,
        goal: "Inspect".into(),
        session_id: None,
        delegation_id: None,
        model: None,
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: 0,
        started_at_ms: 0,
        updated_at_ms: 0,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    });
    client.tabs.push(sub_tab);
    client.live_work_roster.insert(
        "s-4".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: Vec::new(),
        },
    );

    // Offline (Phase::Setup) reports zero active work.
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(client));
        assert_eq!(collect_active_work(None, cx), (0, Vec::new()));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Online);
        let (count, titles) = collect_active_work(None, cx);
        assert_eq!(count, 4);
        assert_eq!(titles, vec!["Deploy fix", "Subagent run", "Audit logs"]);
    });

    // Fixture streaming message and working tab are detected without double-counting.
    let mut base = LoadedWorkspace::empty(None);
    let sid = base.create_new_chat(None);
    base.select_session(Some(&sid), None);
    let msg = TranscriptMessage {
        streaming: true,
        ..Default::default()
    };
    base.transcript.session_title = "Streaming chat".into();
    base.transcript.messages.push(msg);
    let win = cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            base,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        );
        let mut tab = TabItem::new(sid.clone(), "Streaming chat");
        tab.status = TabActivity::Working;
        ws.shell.open_tab(tab);
        ws
    });
    cx.update(|cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Setup);
        let (count, titles) = collect_active_work(None, cx);
        assert_eq!(count, 1);
        assert_eq!(titles, vec!["Streaming chat"]);
    });
    let _ = win.update(cx, |_, w, _| w.remove_window());
}

#[gpui::test]
fn quit_and_close_last_window_prompt_cancel_confirm_and_bypass_isolated(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let runtime = RuntimeHandle::start();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), Some(runtime));
        install_app_menus(cx);
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.phase = Phase::Online;
            g.0.tabs[0].chat.busy = true;
            g.0.tabs[0].chat.id = "s-busy".into();
            g.0.tabs[0].chat.title = "Build release".into();
        });
    });

    let mut base = LoadedWorkspace::empty(None);
    base.create_new_chat(None);
    let w1 = open_fixture_window(cx, base.clone());
    let w2 = open_fixture_window(cx, base);

    // Enable TestPlatform-backed prompt (never spawns a real OS dialog).
    cx.update(|cx| set_allow_test_prompt(true, cx));

    // Closing a non-last window bypasses the quit guard and closes immediately.
    gpui::AppContext::update_window(cx, w2.into(), |_, window, cx| {
        assert!(should_close_window(window, cx));
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);

    // Closing the last window prompts; duplicate close does not stack a second prompt.
    w1.update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.update(|cx| cx.dispatch_action(&CloseWindow));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    let (msg, detail) = cx.pending_prompt().expect("pending close prompt");
    assert_eq!(msg, "Hermes is still working on 1 chat.");
    assert!(detail.contains("Build release"));
    assert!(detail.contains(REMOTE_QUIT_BODY));

    // Second CloseWindow / Quit while prompt is in flight is ignored.
    cx.update(|cx| {
        cx.dispatch_action(&CloseWindow);
        cx.dispatch_action(&Quit);
    });
    cx.run_until_parked();

    // Cancel keeps window open and runtime alive.
    cx.simulate_prompt_answer(QUIT_CANCEL_LABEL);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    assert!(cx.update(|cx| cx.global::<RuntimeGlobal>().handle().is_some()));

    // Dispatching Quit prompts again; Cancel keeps runtime alive, Quit anyway shuts down.
    cx.update(|cx| cx.dispatch_action(&Quit));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(QUIT_CANCEL_LABEL);
    cx.run_until_parked();
    assert!(cx.update(|cx| cx.global::<RuntimeGlobal>().handle().is_some()));

    cx.update(|cx| cx.dispatch_action(&Quit));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(QUIT_CONFIRM_LABEL);
    cx.run_until_parked();
    assert!(cx.update(|cx| is_confirmed(cx)));
    assert!(cx.update(|cx| cx.global::<RuntimeGlobal>().handle().is_none()));
}

#[gpui::test]
fn close_last_window_confirm_removes_window_and_isolated_bypasses(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    cli.tabs[0].chat.busy = true;
    cli.tabs[0].chat.title = "Active job".into();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.set_global(ProtocolClientGlobal(cli));
    });

    // Default isolated mode closes immediately with zero prompt.
    let w_iso = open_fixture_window(cx, LoadedWorkspace::empty(None));
    w_iso
        .update(cx, |_, window, cx| {
            assert!(should_close_window(window, cx));
            window.remove_window();
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(cx.update(|cx| cx.windows().is_empty()));

    // With state_preset set, prompt is still bypassed even when test prompt is enabled.
    cx.update(|cx| {
        register_globals(
            cx,
            RuntimeOptions {
                state_preset: Some("ready".into()),
                ..RuntimeOptions::default()
            },
            None,
        );
        set_allow_test_prompt(true, cx);
    });
    let w_preset = open_fixture_window(cx, LoadedWorkspace::empty(None));
    w_preset
        .update(cx, |_, window, cx| {
            assert!(should_close_window(window, cx));
            window.remove_window();
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());

    // Confirming close on last window removes it cleanly.
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        let (tx2, _rx2) = unbounded_channel();
        let mut cli2 = Client::new(tx2);
        cli2.phase = Phase::Online;
        cli2.tabs[0].chat.busy = true;
        cx.set_global(ProtocolClientGlobal(cli2));
        set_allow_test_prompt(true, cx);
    });
    let w_last = open_fixture_window(cx, LoadedWorkspace::empty(None));
    w_last
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.update(|cx| cx.dispatch_action(&CloseWindow));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(QUIT_CONFIRM_LABEL);
    cx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui::test]
fn counts_parked_online_slot_profile_rosters_bg_processes_and_dedups_per_owner(
    cx: &mut gpui::TestAppContext,
) {
    use serde_json::json;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::SessionExtras;
    use wings_protocol::core::status_stack::{BackgroundProcess, BackgroundState, ProfileRoster};

    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.connect(Connection {
        url: "https://host.example.test".into(),
        token: "tok-syn".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    cli.event(Event::Connecting(String::new()));
    cli.event(Event::Connected);
    let roster_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .expect("profiles.list rpc");
    cli.event(Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "canonical_session": null, "worker_session": null, "last_session": null},
                {"name": "beta", "canonical_session": null, "worker_session": null, "last_session": null}
            ]
        })),
    });

    // Populate default (slot 0, Online) with an active busy tab, an idle tab with a
    // running background process, and a done background process (ignored).
    cli.tabs[0].chat.stored = "s-stored".into();
    cli.tabs[0].chat.id = "s-run".into();
    cli.tabs[0].chat.title = "Default job".into();
    cli.tabs[0].chat.busy = true;
    cli.session_extras.insert(
        "s-stored".into(),
        SessionExtras {
            lineage_ids: vec!["s-anc".into()],
            ..Default::default()
        },
    );
    let mut bg_tab = Tab::new(99);
    bg_tab.profile = "default".into();
    bg_tab.chat.stored = "s-bg".into();
    bg_tab.chat.title = "Watcher".into();
    bg_tab.chat.status_stack.background.push(BackgroundProcess {
        id: "p-1".into(),
        title: "cargo watch".into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    });
    let mut done_tab = Tab::new(100);
    done_tab.profile = "default".into();
    done_tab.chat.stored = "s-done".into();
    done_tab
        .chat
        .status_stack
        .background
        .push(BackgroundProcess {
            id: "p-2".into(),
            title: "done".into(),
            state: BackgroundState::Done,
            exit_code: Some(0),
            output: None,
        });
    cli.tabs.push(bg_tab);
    cli.tabs.push(done_tab);

    // Online roster-only background work + duplicate alias for s-stored/s-run.
    let mut def_roster = ProfileRoster::default();
    def_roster.entries.insert(
        "s-run".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: Vec::new(),
        },
    );
    def_roster.entries.insert(
        "s-anc".into(),
        LiveWorkEntry {
            subagents: 0,
            background: 1,
            tasks: Vec::new(),
        },
    );
    def_roster.entries.insert(
        "s-roster-only".into(),
        LiveWorkEntry {
            subagents: 0,
            background: 1,
            tasks: Vec::new(),
        },
    );
    cli.profile_rosters.insert("default".into(), def_roster);

    // Fork and switch to beta while beta stays Connecting (parking online default slot 0).
    assert!(cli.new_agent_tab("beta"));
    let (beta_slot, _beta_rx) = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("fork beta");
    cli.event(Event::Agent {
        slot: beta_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    assert_eq!(cli.phase, Phase::Connecting);
    // Mark beta's tab busy while Connecting and insert a stale beta roster: both ignored.
    let beta_idx = cli.tabs.iter().position(|t| t.profile == "beta").unwrap();
    cli.tabs[beta_idx].chat.stored = "s-stored".into();
    cli.tabs[beta_idx].chat.title = "Beta job".into();
    cli.tabs[beta_idx].chat.busy = true;
    let mut beta_roster = ProfileRoster::default();
    beta_roster.entries.insert(
        "s-beta-only".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: Vec::new(),
        },
    );
    cli.profile_rosters.insert("beta".into(), beta_roster);

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(cli));
        // Selected slot (beta) is Connecting, yet parked online default has 3 distinct items:
        // s-stored/s-run/s-anc (deduped via parked lineage_ids), s-bg (running process),
        // and s-roster-only -> 3 items; beta is excluded while Connecting.
        let (count, titles) = collect_active_work(None, cx);
        assert_eq!(
            count, 3,
            "expected parked online work deduped to 3, got {count}"
        );
        assert!(titles.contains(&"Default job".to_owned()));
        assert!(titles.contains(&"Watcher".to_owned()));
        assert!(!titles.contains(&"Beta job".to_owned()));

        // Once beta comes Online, its identically named "s-stored" counts separately from default's.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.event(Event::Agent {
                slot: beta_slot,
                event: Box::new(Event::Connected),
            });
        });
        let (count_both, titles_both) = collect_active_work(None, cx);
        assert_eq!(count_both, count + 2);
        assert!(titles_both.contains(&"Beta job".to_owned()));

        // Switching back to default (now active and Online) deduplicates s-anc via lineage_ids.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let def_idx =
                g.0.tabs
                    .iter()
                    .position(|t| t.profile == "default")
                    .unwrap();
            g.0.select(def_idx);
        });
        let (count_dedup, _) = collect_active_work(None, cx);
        // default: s-stored (with s-run + s-anc deduped), s-bg, s-roster-only = 3;
        // beta: s-stored, s-beta-only = 2 -> total 5.
        assert_eq!(count_dedup, 5);
    });
}

#[gpui::test]
fn counts_parked_tabless_running_session_and_dedups_parked_lineage(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::SessionExtras;
    use wings_protocol::core::status_stack::ProfileRoster;

    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.connect(Connection {
        url: "https://host.example.test".into(),
        token: "tok-syn".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    cli.event(Event::Connecting(String::new()));
    cli.event(Event::Connected);
    let roster_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .expect("profiles.list rpc");
    cli.event(Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "canonical_session": null, "worker_session": null, "last_session": null},
                {"name": "beta", "canonical_session": null, "worker_session": null, "last_session": null}
            ]
        })),
    });

    // Tabless running session on default (no open tab, no roster entry).
    cli.sessions.push(Session {
        id: "s-list-only".into(),
        title: "Parked background run".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: true,
    });
    // Busy tab whose lineage ancestor also appears in profile_rosters.
    cli.tabs[0].chat.stored = "s-tip".into();
    cli.tabs[0].chat.title = "Active lineage".into();
    cli.tabs[0].chat.busy = true;
    cli.session_extras.insert(
        "s-tip".into(),
        SessionExtras {
            lineage_ids: vec!["s-ancestor".into()],
            ..Default::default()
        },
    );
    let mut def_roster = ProfileRoster::default();
    def_roster.entries.insert(
        "s-ancestor".into(),
        LiveWorkEntry {
            subagents: 0,
            background: 1,
            tasks: Vec::new(),
        },
    );
    cli.profile_rosters.insert("default".into(), def_roster);

    // Park default by switching to beta while beta stays Connecting.
    assert!(cli.new_agent_tab("beta"));
    let beta_slot = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Fork { slot, .. } => Some(slot),
            _ => None,
        })
        .expect("fork beta");
    cli.event(Event::Agent {
        slot: beta_slot,
        event: Box::new(Event::Connecting(String::new())),
    });

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(cli));
        let (count, titles) = collect_active_work(None, cx);
        assert_eq!(count, 2, "expected list-only + deduped tip, got {count}");
        assert!(titles.contains(&"Parked background run".to_owned()));
        assert!(titles.contains(&"Active lineage".to_owned()));
    });
}
