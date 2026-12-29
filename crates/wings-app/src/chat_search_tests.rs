use super::*;
use serde_json::json;

#[test]
fn a_hit_becomes_a_row_without_markers_and_bot_chats_are_left_out() {
    let hit = json!({
        "session_id": "s1", "lineage_root": "s0", "title": "", "archived": 1,
        "snippet": "we >>>fixed<<< the\n  parser", "last_active": 1_000.0, "source": "cli"
    });
    let (row, snippet) = row_from_hit(&hit, "ops", "local", 1_060).unwrap();
    assert_eq!(snippet, "we fixed the parser");
    assert_eq!(
        (row.title.as_str(), row.relative_time.as_str()),
        ("we fixed the parser", "1m")
    );
    assert_eq!(row.profile.as_deref(), Some("ops"));
    assert_eq!(row.lineage_root_id.as_deref(), Some("s0"));
    assert_eq!(row.status_label.as_deref(), Some(strings::DESKTOP_ARCHIVED));
    // The server's own word for the agent wins over the one that was asked.
    let aliased = json!({"session_id": "s2", "title": "T", "profile": "real"});
    let (row, _) = row_from_hit(&aliased, "alias", "local", 0).unwrap();
    assert_eq!(row.profile.as_deref(), Some("real"));
    let bot = json!({"session_id": "s3", "title": "Bot Chat"});
    assert!(row_from_hit(&bot, "ops", "local", 0).is_none());
    assert!(row_from_hit(&json!({"title": "No id"}), "ops", "local", 0).is_none());
}

#[test]
fn a_new_query_raises_the_flag_of_the_old_one() {
    let mut field = SearchBox::default();
    assert!(!field.turn_to(""));
    assert!(field.turn_to("a"));
    let first = Arc::clone(&field.cancel);
    assert!(!field.turn_to("a"));
    assert!(!first.load(Ordering::Relaxed));
    assert!(field.turn_to("ab"));
    assert!(first.load(Ordering::Relaxed) && !field.cancel.load(Ordering::Relaxed));
}

#[test]
fn answers_are_remembered_unless_they_failed() {
    let mut s = ChatSearches::default();
    let row = ChatRowModel {
        id: "a".into(),
        ..ChatRowModel::default()
    };
    let answer = Answer {
        rows: vec![(row, "one".into())],
        failed: false,
    };
    s.remember("q".into(), &answer);
    let bad = Answer {
        failed: true,
        ..Answer::default()
    };
    s.remember("bad".into(), &bad);
    assert!(s.recall("bad").is_none() && s.recall("other").is_none());
    assert_eq!(s.recall("q").unwrap().rows[0].1, "one");
    for n in 0..40 {
        s.remember(format!("q{n}"), &answer);
    }
    assert_eq!(s.answers.len(), MAX_ANSWERS);
}

#[test]
fn only_whole_chat_ids_offer_to_go_there() {
    assert!(is_chat_id("20261222_153000_a1b2c3"));
    for no in [
        "",
        "20261222_153000",
        "20261222_153000_a1b2c",
        "cron_153000_a1b2c3",
    ] {
        assert!(!is_chat_id(no), "{no}");
    }
}

type Commands = tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>;

fn agents_window(cx: &mut gpui::TestAppContext) -> (gpui::WindowHandle<WingsWorkspace>, Commands) {
    use crate::live_client::refetch_tests::harness::drain_rpcs;
    use wings_protocol::api::{Connection, Event};
    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = wings_protocol::core::Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18643".into(),
        profile: "alpha".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let roster = drain_rpcs(&mut rx)
        .into_iter()
        .find(|r| r.1 == "profiles.list")
        .unwrap();
    let profiles = ["alpha", "beta"].map(|name| json!({"name":name,"last_session":null,"worker_session":null,"canonical_session":null}));
    client.event(Event::Result {
        id: roster.0,
        result: Ok(json!({"profiles":profiles})),
    });
    cx.update(|cx| {
        crate::globals::register_globals(cx, Default::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            crate::fixture_loader::LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            Default::default(),
            cx,
        )
    });
    (win, rx)
}

fn with_agents(
    cx: &mut gpui::TestAppContext,
    check: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>),
) {
    let (win, _rx) = agents_window(cx);
    win.update(cx, |ws, w, cx| {
        ws.project_client_now(cx);
        assert_eq!(ws.workspace.active_profile, "alpha");
        assert_eq!(ws.workspace.sidebar.visible_agents().len(), 2);
        ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
        ws.workspace
            .sidebar
            .apply(SidebarAction::SetSearch("quartz".into()));
        check(ws, w, cx);
    })
    .unwrap();
}

fn answer(profiles: &[&str]) -> Answer {
    Answer {
        rows: profiles
            .iter()
            .map(|p| {
                row_from_hit(
                    &json!({"session_id":"tip", "title":"quartz", "profile":p}),
                    "alias",
                    "local",
                    0,
                )
                .unwrap()
            })
            .collect(),
        failed: false,
    }
}

fn press(
    ws: &mut WingsWorkspace,
    key: &'static str,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    assert!(handle_key(ws, &Keystroke::parse(key).unwrap(), w, cx));
}

#[gpui::test]
fn quartz_enter_opens_the_pin_on_its_agent_before_the_reply(cx: &mut gpui::TestAppContext) {
    with_agents(cx, |ws, w, cx| {
        pin_and_branch(ws);
        press(ws, "down", w, cx);
        press(ws, "enter", w, cx);
        assert_open(cx, "beta");
    });
}

fn pin_and_branch(ws: &mut WingsWorkspace) {
    let s = &mut ws.workspace.sidebar;
    let mut pin = answer(&["beta"]).rows.remove(0).0;
    pin.pinned = true;
    s.pinned.push(pin);
    let mut root = answer(&["alpha"]).rows.remove(0).0;
    root.id = "root".into();
    let mut cluster = wings_sidebar::model::BranchClusterModel::leaf(root);
    let mut child = answer(&["alpha"]).rows.remove(0).0;
    child.title = "Other".into();
    child.is_branch_child = true;
    child.parent_session_id = Some("root".into());
    cluster.children.push(child);
    s.clusters.push(cluster);
    s.chat_list.search.pending = true;
    assert_eq!(s.search_results(), ["tip", "root"]);
}

fn assert_open(cx: &App, profile: &str) {
    let c = &cx.global::<Pcg>().0;
    let tab = &c.tabs[c.selected];
    assert_eq!(
        (tab.profile.as_str(), tab.chat.stored.as_str()),
        (profile, "tip")
    );
}

#[gpui::test]
fn quartz_late_answer_does_not_steal_the_pin_cursor(cx: &mut gpui::TestAppContext) {
    with_agents(cx, |ws, w, cx| {
        pin_and_branch(ws);
        press(ws, "down", w, cx);
        show(ws, Place::Sidebar, "quartz", answer(&["alpha", "beta"]), cx);
        assert_eq!(
            ws.workspace.sidebar.search_results(),
            ["tip", "root", "tip"]
        );
        press(ws, "enter", w, cx);
        assert_open(cx, "beta");
        assert!(ws.live.chat_searches.opening.is_none());
    });
}

#[gpui::test]
fn quartz_branch_opens_on_its_agent_even_when_the_pin_answer_is_first(
    cx: &mut gpui::TestAppContext,
) {
    with_agents(cx, |ws, w, cx| {
        pin_and_branch(ws);
        show(ws, Place::Sidebar, "quartz", answer(&["beta", "alpha"]), cx);
        for key in ["down", "down", "down", "enter"] {
            press(ws, key, w, cx);
        }
        assert_open(cx, "alpha");
    });
}

#[gpui::test]
fn quartz_search_only_hits_mark_and_open_distinct_owners(cx: &mut gpui::TestAppContext) {
    with_agents(cx, |ws, w, cx| {
        ws.workspace.active_session_id = Some("tip".into());
        show(ws, Place::Sidebar, "quartz", answer(&["alpha", "beta"]), cx);
        let rows = &ws.workspace.sidebar.chat_list.search.rows;
        assert_eq!(
            rows.iter().map(|r| r.selected).collect::<Vec<_>>(),
            [true, false]
        );
        press(ws, "down", w, cx);
        press(ws, "down", w, cx);
        press(ws, "enter", w, cx);
        assert_open(cx, "beta");
    });
}

#[gpui::test]
fn quartz_cache_and_pending_replies_do_not_cross_connections(cx: &mut gpui::TestAppContext) {
    with_agents(cx, |ws, _, cx| {
        sync_with_http(ws, None, cx);
        ws.live
            .chat_searches
            .remember("quartz".into(), &answer(&["beta"]));
        show(ws, Place::Sidebar, "quartz", answer(&["beta"]), cx);
        assert!(ws.workspace.sidebar.move_search_cursor(true));
        let first = Arc::clone(&ws.live.chat_searches.sidebar.cancel);
        ws.workspace.connection_id = "away".into();
        ws.workspace.sidebar.connection_id = Some("away".into());
        sync_for_render(ws, cx);
        assert!(first.load(Ordering::Relaxed));
        assert!(ws.workspace.sidebar.chat_list.search.rows.is_empty());
        assert!(ws.workspace.sidebar.chat_list.search.cursor.is_none());
        assert!(ws.live.chat_searches.recall("quartz").is_none());
        let second = Arc::clone(&ws.live.chat_searches.sidebar.cancel);
        ws.live.connection_generation += 1;
        sync_for_render(ws, cx);
        assert!(second.load(Ordering::Relaxed));
    });
}

// Keep each gesture in its own mounted workspace and record every command, including
// the child stream allocated for an agent other than the foreground one.
fn recorded(rx: &mut Commands) -> Vec<String> {
    use wings_protocol::api::Command;
    let mut sent = Vec::new();
    while let Ok(command) = rx.try_recv() {
        match command {
            Command::Fork { mut commands, .. } => {
                sent.push("fork".into());
                sent.extend(recorded(&mut commands));
            }
            Command::Connect(c) => sent.push(format!("connect:{}", c.profile)),
            Command::Rpc { method, params, .. } => sent.push(format!(
                "{}:{}",
                method,
                params["session_id"].as_str().unwrap_or_default()
            )),
            Command::Disconnect => sent.push("disconnect".into()),
            Command::ProbeLiveness => sent.push("probe".into()),
            Command::Notify { method, .. } => sent.push(format!("notify:{method}")),
            Command::Reply { .. } => sent.push("reply".into()),
        }
    }
    sent
}

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Pin,
    Refresh,
    SearchOnly,
    Branch,
    Keys,
    Reassigned,
    Redrawn,
    Reconnected,
    OtherMachine,
}

fn exercise(cx: &mut gpui::TestAppContext, profiles: &[&str], gesture: Gesture) {
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    let (win, mut rx) = agents_window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, window, cx| {
        ws.sync_from_client(window, cx);
        ws.live.connection_generation += 1;
        ws.workspace
            .sidebar
            .apply(SidebarAction::SetSearch("quartz".into()));
        sync_with_http(ws, None, cx);
        pin_and_branch(ws);
        if matches!(gesture, Gesture::SearchOnly) {
            // Invert the collision: the foreground agent owns the pin. Only the
            // server knows about beta's matching chat under its agent card.
            ws.workspace.sidebar.pinned[0].profile = Some("alpha".into());
        }
        if !profiles.is_empty() {
            show(ws, Place::Sidebar, "quartz", answer(profiles), cx);
        }
        if matches!(gesture, Gesture::Keys) {
            ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
        }
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let pin = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
    let root = vcx.debug_bounds("sidebar-chat-row-root").unwrap();
    let before = vcx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        (
            c.selected,
            c.tabs[c.selected].view_id,
            c.tabs[c.selected].chat.stored.clone(),
        )
    });
    assert_eq!(
        recorded(&mut rx),
        // The Inbox button counts both agents.
        [
            "subagent.roster:",
            "projects.tree:",
            "inbox.list:",
            "inbox.list:"
        ]
    );
    let mouse = MouseButton::Left;
    let mods = Modifiers::none();
    match gesture {
        Gesture::Keys => {
            for key in ["down", "enter"] {
                win.update(&mut vcx, |ws, w, cx| {
                    ws.handle_key_down(
                        &gpui::KeyDownEvent {
                            keystroke: Keystroke::parse(key).unwrap(),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        w,
                        cx,
                    )
                })
                .unwrap();
                vcx.run_until_parked();
            }
        }
        Gesture::SearchOnly => {
            let hit = vcx.debug_bounds("sidebar-cluster-tip").unwrap();
            assert!(!pin.contains(&hit.center()));
            vcx.simulate_click(hit.center(), mods);
        }
        Gesture::Branch => {
            // Both debug row selectors use the same id. Only the lower one is in the branch.
            let cluster = vcx.debug_bounds("sidebar-cluster-root").unwrap();
            let point = gpui::point(root.center().x, cluster.bottom() - pin.size.height / 2.0);
            assert!(point.y > root.bottom() && !pin.contains(&point));
            vcx.simulate_click(point, mods);
        }
        _ => {
            vcx.simulate_mouse_down(pin.center(), mouse, mods);
            win.update(&mut vcx, |ws, _, cx| match gesture {
                Gesture::Refresh => {
                    ws.workspace.sidebar.pinned[0].title = "Quartz revised".into();
                    cx.notify();
                }
                Gesture::Reassigned | Gesture::Redrawn => {
                    ws.workspace.sidebar.pinned[0].profile = Some("alpha".into());
                    if matches!(gesture, Gesture::Redrawn) {
                        cx.notify();
                    }
                }
                Gesture::Reconnected => {
                    ws.live.connection_generation += 1;
                    sync_for_render(ws, cx);
                }
                Gesture::OtherMachine => {
                    ws.workspace.connection_id = "away".into();
                    crate::workspace_mutations::agent_order_glue::sync_connection_id(ws);
                }
                _ => {}
            })
            .unwrap();
            if matches!(gesture, Gesture::Redrawn | Gesture::Refresh) {
                vcx.run_until_parked();
            }
            assert_eq!(vcx.debug_bounds("sidebar-pinned-scroll"), Some(pin));
            vcx.simulate_mouse_up(pin.center(), mouse, mods);
        }
    }
    vcx.run_until_parked();
    if matches!(
        gesture,
        Gesture::Pin | Gesture::Keys | Gesture::Refresh | Gesture::SearchOnly
    ) {
        use wings_protocol::api::{Command, Event};
        let Ok(Command::Fork { slot, mut commands }) = rx.try_recv() else {
            panic!("expected a dedicated connection for beta");
        };
        assert_eq!(recorded(&mut commands), ["connect:beta"]);
        win.update(&mut vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                for event in [Event::Connecting(String::new()), Event::Connected] {
                    g.0.event(Event::Agent {
                        slot,
                        event: Box::new(event),
                    });
                }
            })
        })
        .unwrap();
        // One resume on beta's socket, plus only its usual connection bootstrap.
        let calls = recorded(&mut commands);
        println!("{gesture:?} {profiles:?} beta={calls:?}");
        assert_eq!(
            calls,
            [
                "session.resume:tip",
                "session.list:",
                "session.list:",
                "model.options:",
                "config.get:",
                "inbox.list:",
                "provider.auth.status:",
                "config.get:"
            ]
        );
    }
    let sent = recorded(&mut rx);
    println!("{gesture:?} {profiles:?} alpha={sent:?}");
    vcx.read(|cx| match gesture {
        Gesture::Pin | Gesture::Keys | Gesture::Refresh | Gesture::SearchOnly => {
            assert_open(cx, "beta");
            assert!(sent.is_empty());
        }
        Gesture::Branch => {
            assert_open(cx, "alpha");
            assert_eq!(sent, ["session.resume:tip"]);
        }
        _ => {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.profile(), "alpha");
            assert_eq!(
                (
                    c.selected,
                    c.tabs[c.selected].view_id,
                    c.tabs[c.selected].chat.stored.clone()
                ),
                before
            );
            assert!(sent.is_empty(), "{sent:?}");
        }
    });
    if matches!(gesture, Gesture::Reassigned | Gesture::Redrawn) {
        // A stale release must not disable a fresh press on the replacement.
        win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
        vcx.run_until_parked();
        let current = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
        vcx.simulate_click(current.center(), mods);
        vcx.run_until_parked();
        vcx.read(|cx| assert_open(cx, "alpha"));
        assert_eq!(recorded(&mut rx), ["session.resume:tip"]);
    }
}

macro_rules! mounted {
    ($name:ident, $gesture:ident $(, $p:literal)*) => {
        #[gpui::test]
        fn $name(cx: &mut gpui::TestAppContext) {
            exercise(cx, &[$($p),*], Gesture::$gesture);
        }
    };
}
mounted!(quartz_click_pending, Pin);
mounted!(
    quartz_click_after_same_owner_redraw,
    Refresh,
    "alpha",
    "beta"
);
mounted!(quartz_click_search_only, SearchOnly, "beta");
mounted!(quartz_click_pin_only, Pin, "beta");
mounted!(quartz_click_alpha_first, Pin, "alpha", "beta");
mounted!(quartz_click_beta_first, Pin, "beta", "alpha");
mounted!(quartz_click_branch_alpha_first, Branch, "alpha", "beta");
mounted!(quartz_click_branch_beta_first, Branch, "beta", "alpha");
mounted!(quartz_click_stale_profile, Reassigned, "alpha", "beta");
mounted!(quartz_click_redrawn_profile, Redrawn, "alpha", "beta");
mounted!(quartz_click_stale_generation, Reconnected, "alpha", "beta");
mounted!(quartz_click_stale_connection, OtherMachine, "alpha", "beta");
mounted!(quartz_keys_pending, Keys);
mounted!(quartz_keys_pin_only, Keys, "beta");
mounted!(quartz_keys_alpha_first, Keys, "alpha", "beta");
mounted!(quartz_keys_beta_first, Keys, "beta", "alpha");
