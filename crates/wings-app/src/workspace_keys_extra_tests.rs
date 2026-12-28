use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Keystroke, VisualTestContext as Vcx, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::sidebar_model::SidebarSession;
use wings_shell::model::{NavDestination, ShellState};
use wings_sidebar::model::{AgentCardModel, BranchClusterModel, ChatRowModel, SidebarSection};

use super::*;
use crate::bootstrap::{Undo, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_project::project_client_at;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

const SESSIONS: &str = r#"{"agents":[{"name":"default","is_default":true},{"name":"other"}],
"sessions":[{"id":"s1","title":"One","profile":"default","source":"desktop"},
{"id":"s2","title":"Two","profile":"default","source":"desktop"},
{"id":"s3","title":"Three","profile":"other","source":"desktop"}]}"#;

fn open(cx: &mut gpui::TestAppContext) -> (Win, Vcx) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let win = cx.add_window(|_, cx| {
        let raw = serde_json::from_str(SESSIONS).expect("fixture json");
        let loaded = LoadedWorkspace::from_value(&raw).expect("fixture");
        let opts = RuntimeOptions::default();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = Vcx::from_window(win.into(), cx);
    act(&win, &mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
    });
    (win, vcx)
}

fn act<R>(
    win: &Win,
    vcx: &mut Vcx,
    f: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Cx<'_>) -> R,
) -> R {
    let out = win.update(vcx, f).expect("window update");
    vcx.run_until_parked();
    out
}

fn stroke(spec: &str, vcx: &mut Vcx) -> Keystroke {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    Keystroke::parse_with_os(spec, os).expect("valid keystroke")
}

fn send(win: &Win, vcx: &mut Vcx, spec: &str) {
    let ks = stroke(spec, vcx);
    vcx.dispatch_keystroke((*win).into(), ks);
    vcx.run_until_parked();
}

fn hold(win: &Win, vcx: &mut Vcx, spec: &str) {
    let event = KeyDownEvent {
        keystroke: stroke(spec, vcx),
        is_held: true,
        prefer_character_input: false,
    };
    act(win, vcx, |ws, w, cx| ws.handle_key_down(&event, w, cx));
}

/// Everything the chords can change, for before/after comparison.
fn snapshot(win: &Win, vcx: &mut Vcx) -> (bool, Option<bool>, bool, String, bool, usize, String) {
    act(win, vcx, |ws, _, _| {
        (
            ws.shell.status_bar_open,
            ws.shell.tab_bar_hidden,
            ws.browser_pane.is_active(),
            ws.workspace.active_profile.clone(),
            ws.theme.is_dark(),
            ws.workspace.sidebar.collapsed_agents.len(),
            format!("{:?}/{}", ws.shell.active_nav, ws.shell.toasts.len()),
        )
    })
}

const CHORDS: [&str; 7] = [
    "secondary-shift-s",
    "secondary-alt-t",
    "secondary-shift-l",
    "ctrl-shift-d",
    "secondary-d",
    "secondary-shift-0",
    "shift-x",
];

#[gpui::test]
fn chords_fire_once_and_respect_blockers(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    act(&win, vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("other".into()), w, cx);
        w.focus(&ws.focus.clone(), cx);
    });
    let base = snapshot(&win, vcx);
    assert_eq!(base.3, "other");

    for spec in CHORDS {
        hold(&win, vcx, spec);
        assert_eq!(snapshot(&win, vcx), base, "{spec} held");
        for block in 0..4 {
            act(&win, vcx, |ws, _, _| match block {
                0 => ws.shell.command_palette_open = true,
                1 => ws.shell.active_nav = NavDestination::Library,
                2 => ws.workspace.sidebar.project_menu = Some("p".into()),
                _ => ws.shell.status_bar_menu = Some((1.0, 1.0)),
            });
            let before = snapshot(&win, vcx);
            send(&win, vcx, spec);
            assert_eq!(snapshot(&win, vcx), before, "{spec} block={block}");
            act(&win, vcx, |ws, _, _| {
                ws.shell.command_palette_open = false;
                ws.shell.command_query.clear();
                ws.shell.active_nav = NavDestination::Chats;
                ws.workspace.sidebar.project_menu = None;
                ws.shell.status_bar_menu = None;
            });
        }
    }

    send(&win, vcx, "secondary-shift-s");
    assert_eq!(snapshot(&win, vcx).0, !base.0);
    send(&win, vcx, "secondary-alt-t");
    assert_eq!(snapshot(&win, vcx).1, Some(true));
    send(&win, vcx, "shift-x");
    assert_eq!(snapshot(&win, vcx).4, !base.4);
    send(&win, vcx, "secondary-shift-0");
    assert_eq!(snapshot(&win, vcx).5, 1);
    send(&win, vcx, "secondary-shift-0");
    assert_eq!(snapshot(&win, vcx).5, 0);
    send(&win, vcx, "secondary-d");
    assert_eq!(snapshot(&win, vcx).3, "default");
    // Fixture mode has no gateway to create a project on.
    let before = snapshot(&win, vcx);
    send(&win, vcx, "secondary-o");
    assert_eq!(snapshot(&win, vcx), before);
    send(&win, vcx, "secondary-/");
    act(&win, vcx, |ws, _, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
    });
}

#[gpui::test]
fn shift_x_never_steals_typing_and_dictate_works_from_composer(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let dark = act(&win, vcx, |ws, _, _| ws.theme.is_dark());
    let inputs = act(&win, vcx, |ws, _, _| {
        [
            ws.composer_input.clone(),
            ws.find.input.clone(),
            ws.clarify_input.clone(),
            ws.gateway_input.clone(),
            ws.browser_pane.url_input.clone(),
        ]
    });
    for (i, input) in inputs.iter().enumerate() {
        act(&win, vcx, |_, w, cx| w.focus(&input.focus_handle(cx), cx));
        send(&win, vcx, "shift-x");
        assert_eq!(
            act(&win, vcx, |ws, _, _| ws.theme.is_dark()),
            dark,
            "input={i}"
        );
    }
    act(&win, vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
        ws.shell.sidebar_open = true;
        ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
    });
    let mut ks = stroke("shift-x", vcx);
    ks.key_char = Some("X".into());
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
    act(&win, vcx, |ws, _, _| {
        assert_eq!(ws.theme.is_dark(), dark);
        assert_eq!(ws.workspace.sidebar.search_query, "X");
        ws.workspace.sidebar.apply(SidebarAction::BlurSearch);
        ws.shell.toasts.clear();
    });

    act(&win, vcx, |ws, w, cx| ws.focus_composer(w, cx));
    send(&win, vcx, "ctrl-shift-d");
    let toasts = act(&win, vcx, |ws, _, cx| {
        // Only the `X` typed above; the chord itself adds no text.
        assert_eq!(ws.composer_input.read(cx).text(), "X");
        ws.shell.toasts.len()
    });
    assert_eq!(toasts, 1, "fixture dictation explains itself exactly once");
}

#[gpui::test]
fn tab_bar_preference_persists_and_survives_navigation(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    act(&win, vcx, |ws, _, cx| {
        attach_tab_bar_pref_with(ws, false, cx, move |hidden| log.borrow_mut().push(hidden));
        assert!(ws.shell.show_tab_bar);
    });
    send(&win, vcx, "secondary-alt-t");
    assert_eq!(*saved.borrow(), [true]);
    for dest in [NavDestination::Library, NavDestination::Chats] {
        act(&win, vcx, |ws, w, cx| {
            ws.navigate_to(dest, std::time::Instant::now(), w, cx);
        });
        assert!(
            !act(&win, vcx, |ws, _, _| ws.shell.show_tab_bar),
            "{dest:?}"
        );
    }
    // Replacing the shell wholesale neither loses nor overwrites the choice.
    act(&win, vcx, |ws, _, cx| {
        ws.shell = ShellState::default();
        cx.notify();
    });
    assert!(!act(&win, vcx, |ws, _, _| ws.shell.show_tab_bar));
    assert_eq!(*saved.borrow(), [true]);
    send(&win, vcx, "secondary-alt-t");
    assert_eq!(*saved.borrow(), [true, false]);
    assert!(act(&win, vcx, |ws, _, _| ws.shell.show_tab_bar));
}

#[test]
fn tab_bar_and_all_profiles_prefs_round_trip_beside_ui_prefs() {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-keys-extra-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join(prefs::PREFS_FILE_NAME);
    let load = prefs::tab_bar::load_tab_bar_hidden_from;
    assert!(!load(&path) && !prefs::tab_bar::load_tab_bar_hidden());
    assert!(!prefs::tab_bar::save_tab_bar_hidden(true));
    prefs::tab_bar::save_tab_bar_hidden_to(&path, true).expect("save");
    assert!(persist_all_profiles(&path, true).expect("persist"));
    prefs::save_to(&path, &prefs::UiPrefs::default()).expect("ui save");
    assert!(load(&path));
    let shared = prefs::load_shared_ui_prefs_from(&path);
    assert_eq!(
        shared.get(SHOW_ALL_PROFILES_KEY).map(String::as_str),
        Some("true")
    );
    prefs::tab_bar::save_tab_bar_hidden_to(&path, false).expect("save");
    assert!(!load(&path));
    std::fs::write(&path, br#"{"tab_bar_hidden":"yes"}"#).expect("write");
    assert!(!load(&path));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn browser_chord_opens_prompt_then_restores_last_page(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    send(&win, vcx, "secondary-shift-l");
    act(&win, vcx, |ws, w, cx| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert!(ws.browser_pane.url_input.focus_handle(cx).is_focused(w));
    });
    send(&win, vcx, "secondary-shift-l");
    act(&win, vcx, |ws, w, _| {
        assert!(!ws.browser_pane.is_active() && ws.focus.is_focused(w));
    });
    let url = "https://example.com/page";
    act(&win, vcx, |ws, w, cx| {
        browser_pane::submit_address(ws, url, Some(w), cx);
    });
    send(&win, vcx, "secondary-shift-l");
    assert!(!act(&win, vcx, |ws, _, _| ws.browser_pane.is_active()));
    send(&win, vcx, "secondary-shift-l");
    act(&win, vcx, |ws, _, _| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.active_url(), url);
    });
}

fn row(id: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: id.into(),
        ..ChatRowModel::default()
    }
}

#[gpui::test]
fn session_slots_follow_visible_order(cx: &mut gpui::TestAppContext) {
    let sidebar = SidebarState {
        pinned: vec![row("p1")],
        clusters: vec![
            BranchClusterModel {
                parent: row("c1"),
                children: vec![row("c1a")],
                ..BranchClusterModel::default()
            },
            BranchClusterModel {
                parent: row("c2"),
                ..BranchClusterModel::default()
            },
        ],
        ..SidebarState::default()
    };
    let got: Vec<_> = (0..=5).map(|n| session_slot_id(&sidebar, n)).collect();
    let want = [None, Some("p1"), Some("c1"), Some("c1a"), Some("c2"), None];
    assert_eq!(got, want.map(|id| id.map(str::to_owned)));

    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let id = act(&win, vcx, |ws, w, cx| {
        let id = session_slot_id(&ws.workspace.sidebar, 2).expect("second chat");
        select_session_slot(ws, 2, w, cx);
        select_session_slot(ws, 9, w, cx);
        id
    });
    act(&win, vcx, |ws, _, _| {
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some(id.as_str()));
    });
}

#[test]
fn all_profiles_folds_everything_but_the_active_agent() {
    let card = |p: &str| AgentCardModel {
        profile: p.into(),
        ..AgentCardModel::default()
    };
    let mut sidebar = SidebarState {
        agents: vec![card("default")],
        ..SidebarState::default()
    };
    assert_eq!(flip_all_profiles(&mut sidebar, "default"), None);
    sidebar.agents.extend([card("a"), card("b")]);
    assert_eq!(flip_all_profiles(&mut sidebar, "a"), Some(false));
    assert!(!sidebar.is_agent_collapsed("a") && sidebar.is_agent_collapsed("b"));
    assert_eq!(flip_all_profiles(&mut sidebar, "a"), Some(true));
    assert!(sidebar.collapsed_agents.is_empty());
}

#[gpui::test]
fn undo_restores_one_archive_per_press_and_yields_to_text(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let count = |vcx: &mut Vcx| act(&win, vcx, |ws, _, _| ws.workspace.sessions.len());
    let archive = |vcx: &mut Vcx| {
        act(&win, vcx, |ws, w, cx| {
            for id in ["s1", "s2"] {
                let action = SidebarAction::ArchiveSession(id.into());
                ws.handle_sidebar_action(action, w, cx);
            }
            w.focus(&ws.focus.clone(), cx);
            ws.workspace.composer.focused = false;
        });
    };
    let total = count(vcx);
    archive(vcx);
    assert_eq!(count(vcx), total - 2);

    // The bound action and the key-down fallback both see this press.
    send(&win, vcx, "secondary-z");
    assert_eq!(count(vcx), total - 1);
    hold(&win, vcx, "secondary-z");
    assert_eq!(count(vcx), total - 1);

    // Focused text fields keep undo for both the chord and the menu item.
    let inputs = act(&win, vcx, |ws, _, _| {
        [
            ws.composer_input.clone(),
            ws.clarify_input.clone(),
            ws.find.input.clone(),
            ws.browser_pane.url_input.clone(),
        ]
    });
    for input in inputs {
        act(&win, vcx, |_, w, cx| w.focus(&input.focus_handle(cx), cx));
        send(&win, vcx, "secondary-z");
        vcx.dispatch_action(Undo);
        vcx.run_until_parked();
        assert_eq!(count(vcx), total - 1);
    }

    // The menu item alone restores exactly one chat.
    act(&win, vcx, |ws, w, cx| {
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
    });
    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    assert_eq!(count(vcx), total);
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn picked_folder_becomes_a_project(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    let folder = std::env::temp_dir().join("atlas");
    act(&win, vcx, |ws, w, cx| {
        cx.set_global(ProtocolClientGlobal(client));
        ws.connection_mode = ConnectionMode::Connected;
        create_picked_project(ws, async { None }, w, cx);
        let picked = folder.clone();
        create_picked_project(ws, async move { Some(picked) }, w, cx);
    });
    let creates: Vec<_> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, method, _)| method == project_crud::METHOD_CREATE)
        .collect();
    let [(id, _, params)] = creates.as_slice() else {
        panic!("expected one create, got {creates:?}");
    };
    let path = folder.to_str().expect("utf-8 temp dir");
    let want = json!({
        "profile": "default", "name": "atlas", "folders": [path],
        "primary_path": path, "use": true,
    });
    assert_eq!(*params, want);
    let id = *id;
    vcx.update(|_, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(json!({"project": {"id": "p"}})),
            });
        });
    });
    vcx.run_until_parked();
    let after = drain_rpcs(&mut rx);
    assert!(after.iter().any(|(_, method, _)| method == "projects.tree"));
    assert_eq!(
        folder_project_params("default", Path::new("relative")),
        None
    );
}

fn pinned_meta(id: &str, profile: &str, active_at: f64) -> SidebarSession {
    SidebarSession {
        id: id.into(),
        profile: Some(profile.into()),
        title: Some(id.into()),
        source: "desktop".into(),
        started_at: active_at - 60.0,
        last_active: Some(active_at),
        message_count: 1,
        pinned: true,
        ..SidebarSession::default()
    }
}

#[gpui::test]
fn macos_session_slot_routes_cross_profile_pin_to_owner(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18643".into(),
        token: "tok".into(),
        profile: "default".into(),
        ..Default::default()
    });
    client.event(Event::Connecting("dialing".into()));
    client.event(Event::Connected);
    let roster_id = drain_rpcs(&mut rx)
        .into_iter()
        .find_map(|(id, method, _)| (method == "profiles.list").then_some(id));
    let Some(roster_id) = roster_id else {
        panic!("missing profiles.list rpc");
    };
    client.event(Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "ops", "display_name": "Ops", "last_session": null, "canonical_session": null, "worker_session": null}
            ]
        })),
    });
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.is_online = true;
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = Vcx::from_window(win.into(), cx);
    let now_s = 1_800_000_000_i64;
    act(&win, &mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        let t = now_s as f64;
        ws.live
            .dirty_refresh
            .session_meta
            .replace("ops", vec![pinned_meta("ops-pin", "ops", t - 10.0)]);
        ws.live
            .dirty_refresh
            .session_meta
            .replace("default", vec![pinned_meta("def-pin", "default", t - 60.0)]);
        let c = &cx.global::<ProtocolClientGlobal>().0;
        project_client_at(c, &mut ws.live, &mut ws.workspace, &mut ws.shell, now_s);
        assert_eq!(ws.workspace.active_profile, "default");
        assert_eq!(
            session_slot_id(&ws.workspace.sidebar, 1).as_deref(),
            Some("ops-pin")
        );
        select_session_slot(ws, 1, w, cx);
    });
    act(&win, &mut vcx, |ws, _, cx| {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        assert_eq!(ws.workspace.active_profile, "ops");
        assert_eq!(c.profile(), "ops");
        assert!(c.tabs.iter().any(|t| t.profile == "ops"));
    });
}

#[test]
fn session_slots_skip_collapsed_sections_and_match_pinned_branch_order() {
    let mut child = row("p1a");
    child.is_branch_child = true;
    child.parent_session_id = Some("p1".into());
    child.profile = Some("default".into());
    let mut foreign_child = row("ops-child");
    foreign_child.is_branch_child = true;
    foreign_child.parent_session_id = Some("p1".into());
    foreign_child.profile = Some("ops".into());
    let mut parent = row("p1");
    parent.profile = Some("default".into());
    let mut sidebar = SidebarState {
        pinned: vec![row("p2"), child, parent, foreign_child],
        agents: vec![AgentCardModel {
            profile: "default".into(),
            selected: true,
            ..AgentCardModel::default()
        }],
        clusters: vec![BranchClusterModel {
            parent: row("c1"),
            ..BranchClusterModel::default()
        }],
        ..SidebarState::default()
    };
    let slots = |sb: &SidebarState| -> Vec<Option<String>> {
        (1..=6).map(|n| session_slot_id(sb, n)).collect()
    };
    assert_eq!(
        slots(&sidebar),
        [
            Some("p2"),
            Some("p1"),
            Some("p1a"),
            Some("ops-child"),
            Some("c1"),
            None,
        ]
        .map(|id| id.map(str::to_owned))
    );

    // Collapsed pins do not consume slot numbers.
    sidebar.collapsed_sections.insert(SidebarSection::Pinned);
    assert_eq!(session_slot_id(&sidebar, 1).as_deref(), Some("c1"));
    assert_eq!(session_slot_id(&sidebar, 2), None);

    // Active search auto-expands pinned rows just like the renderer.
    sidebar.search_query = "p2".into();
    assert_eq!(session_slot_id(&sidebar, 1).as_deref(), Some("p2"));
    sidebar.search_query.clear();

    // Collapsed agents section, gateway host card, or active agent hides clusters.
    sidebar.collapsed_sections.remove(&SidebarSection::Pinned);
    sidebar.collapsed_sections.insert(SidebarSection::Agents);
    assert_eq!(session_slot_id(&sidebar, 5), None);
    sidebar.collapsed_sections.remove(&SidebarSection::Agents);

    sidebar.gateway_collapsed = true;
    assert_eq!(session_slot_id(&sidebar, 5).as_deref(), Some("c1"));
    sidebar.host_label = Some("local".into());
    assert_eq!(session_slot_id(&sidebar, 5), None);
    sidebar.gateway_collapsed = false;

    sidebar.collapsed_agents.insert("default".into());
    assert_eq!(session_slot_id(&sidebar, 5), None);
}

#[test]
fn all_profiles_expands_active_agent_when_only_active_was_folded() {
    let card = |p: &str| AgentCardModel {
        profile: p.into(),
        ..AgentCardModel::default()
    };
    let mut sidebar = SidebarState {
        agents: vec![card("default"), card("a"), card("b")],
        ..SidebarState::default()
    };
    sidebar.collapsed_agents.insert("a".into());
    assert_eq!(flip_all_profiles(&mut sidebar, "a"), Some(false));
    assert!(!sidebar.is_agent_collapsed("a"));
    assert!(sidebar.is_agent_collapsed("default"));
    assert!(sidebar.is_agent_collapsed("b"));

    // All-agents branch clears the whole collapsed set (including active).
    sidebar.collapsed_agents.insert("a".into());
    assert_eq!(flip_all_profiles(&mut sidebar, "a"), Some(true));
    assert!(sidebar.collapsed_agents.is_empty());

    // Blank/untrimmed active aliases match normalized collapsed entries.
    sidebar.collapsed_agents.insert("default".into());
    assert_eq!(flip_all_profiles(&mut sidebar, "  "), Some(false));
    assert!(!sidebar.is_agent_collapsed("default"));
}

#[gpui::test]
fn state_preset_keeps_tab_bar_and_all_profiles_toggles_in_memory(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let vcx = &mut vcx;
    let tab_saves = Rc::new(RefCell::new(Vec::new()));
    let tab_log = Rc::clone(&tab_saves);
    let dir = std::env::temp_dir().join(format!("wings-keys-preset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join(prefs::PREFS_FILE_NAME);

    act(&win, vcx, |ws, _, cx| {
        ws.options.state_preset = Some("01-empty".into());
        attach_tab_bar_pref_with(ws, false, cx, move |hidden| {
            tab_log.borrow_mut().push(hidden);
        });
    });

    // Preset window toggles tab bar in memory without saving or leaking on clear.
    send(&win, vcx, "secondary-alt-t");
    assert!(!act(&win, vcx, |ws, _, _| ws.shell.show_tab_bar));
    assert!(tab_saves.borrow().is_empty());

    // Preset window toggles all-agents in memory without touching disk.
    let collapsed = act(&win, vcx, |ws, _, cx| {
        toggle_all_profiles_with(ws, cx, |show_all| {
            let _ = persist_all_profiles(&path, show_all);
        });
        ws.workspace.sidebar.collapsed_agents.len()
    });
    assert_eq!(collapsed, 1);
    assert!(!path.exists());

    // Clearing the preset does not retroactively flush the preset toggle.
    act(&win, vcx, |ws, _, cx| {
        ws.options.state_preset = None;
        cx.notify();
    });
    assert!(tab_saves.borrow().is_empty());

    // Normal window persists both toggles.
    send(&win, vcx, "secondary-alt-t");
    assert!(act(&win, vcx, |ws, _, _| ws.shell.show_tab_bar));
    assert_eq!(*tab_saves.borrow(), [false]);

    let collapsed = act(&win, vcx, |ws, _, cx| {
        toggle_all_profiles_with(ws, cx, |show_all| {
            let _ = persist_all_profiles(&path, show_all);
        });
        ws.workspace.sidebar.collapsed_agents.len()
    });
    assert_eq!(collapsed, 0);
    let shared = prefs::load_shared_ui_prefs_from(&path);
    assert_eq!(
        shared.get(SHOW_ALL_PROFILES_KEY).map(String::as_str),
        Some("true")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
