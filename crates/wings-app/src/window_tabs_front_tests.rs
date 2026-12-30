use super::*;
use crate::prefs::{PREFS_FILE_NAME, last_chat};
use wings_protocol::core::Session;
use wings_sidebar::model::SidebarAction;

struct SlowRig {
    main: WindowHandle<Ws>,
    prefs: PathBuf,
    roster_id: Option<u64>,
    wire: UnboundedReceiver<Command>,
    dir: PathBuf,
}

impl Drop for SlowRig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn tab(agent: &str, chat: &str) -> SavedTab {
    SavedTab {
        agent: agent.into(),
        chat: chat.into(),
        title: format!("Title {agent}/{chat}"),
        draft: String::new(),
    }
}

fn reset_globals(cx: &mut TestAppContext) {
    cx.update(|cx| handles(cx)).into_iter().for_each(|w| {
        let _ = w.update(cx, |_, w, _| w.remove_window());
    });
    cx.run_until_parked();
    cx.update(|cx| {
        cx.set_global(WindowTabs::default());
        crate::resume_last::reset_for_test(cx);
    });
}

fn start_connecting(
    cx: &mut TestAppContext,
    name: &str,
    windows: Vec<SavedWindow>,
    remembered_default: Option<&str>,
) -> SlowRig {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-front-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tabs_path = dir.join("tabs.json");
    let prefs = dir.join(PREFS_FILE_NAME);
    let mut all = Gateways::new();
    all.insert(GATEWAY.into(), windows);
    tabs_file::save(&tabs_path, &tabs_file::serialize(&all)).unwrap();
    if let Some(chat) = remembered_default {
        assert!(last_chat::save(
            Some(&prefs),
            &format!("{GATEWAY} default"),
            chat
        ));
    }
    let options = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, wire) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: GATEWAY.into(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting(String::new()));
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client));
        use_file(&tabs_path, cx);
    });
    let main = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        Ws::from_loaded(empty, ConnectionMode::Connected, options, cx)
    });
    let rig = SlowRig {
        main,
        prefs,
        roster_id: None,
        wire,
        dir,
    };
    pump(&rig, cx);
    rig
}

fn pump(rig: &SlowRig, cx: &mut TestAppContext) {
    let prefs = rig.prefs.clone();
    rig.main
        .update(cx, |ws, w, cx| {
            crate::resume_last::on_sync_at(ws, Some(&prefs), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn connect_without_roster(rig: &mut SlowRig, cx: &mut TestAppContext) -> Option<u64> {
    cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connected));
    let mut resume_id = None;
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd {
            if method == "profiles.list" {
                rig.roster_id = Some(id);
            } else if method == "session.resume" {
                resume_id = Some(id);
            }
        }
    }
    assert!(rig.roster_id.is_some(), "expected profiles.list request");
    resume_id
}

fn deliver_roster(rig: &mut SlowRig, names: &[&str], cx: &mut TestAppContext) {
    let id = rig.roster_id.take().expect("roster id");
    let profiles: Vec<_> = names
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "last_session": null,
                "canonical_session": null,
                "worker_session": null,
            })
        })
        .collect();
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.event(Event::Result {
            id,
            result: Ok(json!({ "profiles": profiles })),
        });
    });
}

fn front_pair(cx: &TestAppContext) -> (String, String) {
    cx.read_global::<Pcg, _>(|g, _| (g.0.profile().to_owned(), g.0.chat.stored.clone()))
}

fn tab_pairs(cx: &TestAppContext) -> Vec<(String, String)> {
    cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .map(|t| (t.profile.clone(), t.chat.stored.clone()))
            .collect()
    })
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, c)| ((*a).to_owned(), (*c).to_owned()))
        .collect()
}

#[gpui::test]
fn multi_agent_restart_keeps_saved_front_after_early_default_open(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(2),
        tabs: vec![
            tab("default", "d1"),
            tab("ops", "o1"),
            tab("research", "r1"),
        ],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "early-multi", vec![saved], Some("d1"));
    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));

    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "ops", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    assert_eq!(
        tab_pairs(cx),
        pairs(&[("default", "d1"), ("ops", "o1"), ("research", "r1")])
    );
    reset_globals(cx);
}

#[gpui::test]
fn multi_agent_restart_distinguishes_same_chat_id_across_agents(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "same"), tab("ops", "same")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "early-twin", vec![saved], Some("same"));
    assert_eq!(front_pair(cx), ("default".into(), "same".into()));

    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "ops"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("ops".into(), "same".into()));
    assert_eq!(
        tab_pairs(cx),
        pairs(&[("default", "same"), ("ops", "same")])
    );
    reset_globals(cx);
}

#[gpui::test]
fn multi_agent_restart_drops_unsaved_speculative_early_chat_only(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("ops", "o1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "early-unsaved", vec![saved], Some("d1"));
    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));

    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "ops", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    assert_eq!(tab_pairs(cx), pairs(&[("ops", "o1"), ("research", "r1")]));
    reset_globals(cx);

    // When the early chat belongs to a second saved window, keep it for that window.
    let main = SavedWindow {
        front: Some(0),
        tabs: vec![tab("research", "r1")],
        ..Default::default()
    };
    let second = SavedWindow {
        front: Some(0),
        tabs: vec![tab("default", "d1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "early-stray", vec![main, second], Some("d1"));
    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    assert_eq!(others(cx, rig.main).len(), 1);
    assert!(
        tab_pairs(cx).contains(&("default".into(), "d1".into())),
        "second window's chat must survive restore"
    );
    reset_globals(cx);
}

#[gpui::test]
fn slow_roster_after_resume_last_settled_still_restores_saved_front(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "slow-roster", vec![saved], Some("d1"));
    let mut resume_id = connect_without_roster(&mut rig, cx);
    // Complete the early session.resume so `client.opening()` clears and resume_last settles.
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.resume_last_session = Some(true);
        g.0.list_settled = true;
        g.0.sessions.push(Session {
            id: "d1".into(),
            title: String::new(),
            detail: String::new(),
            active_at: 0.0,
            busy: false,
        });
    });
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.resume"
        {
            resume_id = Some(id);
        }
    }
    if let Some(id) = resume_id {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(json!({ "session_id": "d1", "messages": [] })),
            });
        });
    }
    // Settle resume_last while profiles.list is still in flight.
    pump(&rig, cx);
    assert!(cx.update(|cx| crate::resume_last::is_settled(cx)));
    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));

    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    reset_globals(cx);

    // Also when resume_last opened via Restore::Open (online before profiles.list arrived).
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "slow-roster-open", vec![saved], None);
    assert!(last_chat::save(
        Some(&rig.prefs),
        &format!("{GATEWAY} default"),
        "d1"
    ));
    cx.update(|cx| crate::resume_last::reset_for_test(cx));
    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.resume_last_session = Some(true);
        g.0.list_settled = true;
        g.0.sessions.push(Session {
            id: "d1".into(),
            title: String::new(),
            detail: String::new(),
            active_at: 0.0,
            busy: false,
        });
    });
    pump(&rig, cx);
    assert!(cx.update(|cx| crate::resume_last::is_settled(cx)));
    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));

    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    reset_globals(cx);
}

#[gpui::test]
fn user_choice_during_connect_wins_over_saved_front(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "user-click", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    // User switches to a different chat before the roster returns.
    rig.main
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectSession("d2".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.open_session_in_place("d2");
        g.0.resume_last_session = Some(true);
    });
    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("default".into(), "d2".into()));
    reset_globals(cx);

    // Typing a draft into the early-opened chat also keeps it in front.
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "user-draft", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    rig.main
        .update(cx, |ws, _, cx| {
            ws.workspace.composer.text = "keep me here".into();
            ws.composer_input
                .update(cx, |input, cx| input.set_text("keep me here", cx));
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));
    reset_globals(cx);

    // Explicitly clicking the early-opened chat also counts as a user choice.
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "user-same-click", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    rig.main
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectSession("d1".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));
    reset_globals(cx);
}

#[gpui::test]
fn missing_front_agent_falls_back_cleanly(cx: &mut TestAppContext) {
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("gone", "g1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "gone-agent", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));
    assert_eq!(tab_pairs(cx), pairs(&[("default", "d1")]));
    reset_globals(cx);

    // Even when every saved tab belonged to a deleted agent, the early chat survives.
    let saved = SavedWindow {
        front: Some(0),
        tabs: vec![tab("gone", "g1")],
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "gone-only", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("default".into(), "d1".into()));
    reset_globals(cx);
}

#[gpui::test]
fn multi_agent_split_restart_focuses_saved_front_pane(cx: &mut TestAppContext) {
    let mut tree = wings_shell::split_layout::SplitLayout::new(Some("default/d1".into()));
    tree.open(
        "research/r1",
        None,
        wings_shell::split_layout::Place::Edge(wings_shell::split_layout::Edge::Right),
    );
    let saved = SavedWindow {
        front: Some(1),
        tabs: vec![tab("default", "d1"), tab("research", "r1")],
        splits: Some(tree.save()),
        ..Default::default()
    };
    let mut rig = start_connecting(cx, "early-split", vec![saved], Some("d1"));
    connect_without_roster(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.resume_last_session = Some(true));
    deliver_roster(&mut rig, &["default", "research"], cx);
    pump(&rig, cx);

    assert_eq!(front_pair(cx), ("research".into(), "r1".into()));
    let focused_view = rig
        .main
        .read_with(cx, |ws, _| {
            let tree = &ws.live.splits.as_ref().expect("splits").tree;
            tree.chat_of(tree.focused_tab())
                .and_then(|s| s.parse::<u64>().ok())
        })
        .unwrap();
    let r1_view = cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.profile == "research" && t.chat.stored == "r1")
            .map(|t| t.view_id)
    });
    assert_eq!(focused_view, r1_view);
    reset_globals(cx);
}
