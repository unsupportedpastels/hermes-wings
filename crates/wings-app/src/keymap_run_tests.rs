use gpui::{Keystroke, VisualTestContext as Vcx, WindowHandle};
use serde_json::{Map, Value, json};
use wings_composer::model::EffortLevel as L;

use super::*;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::keymap_glue::{register_test_hook, set_recording, set_stored};
use crate::prefs::prefs_aux::prefs_shared::apply_guest_shared_and_status_prefs_at;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

const FIXTURE: &str = r#"{"agents":[{"name":"ada"},{"name":"default","is_default":true},{"name":"other"}],
"sessions":[{"id":"s1","title":"One","profile":"default","source":"desktop"},
{"id":"s2","title":"Two","profile":"default","source":"desktop"}]}"#;

fn setup(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
}

fn open(cx: &mut gpui::TestAppContext) -> (Win, Vcx) {
    let win = cx.add_window(|_, cx| {
        let raw = serde_json::from_str(FIXTURE).expect("fixture json");
        let loaded = LoadedWorkspace::from_value(&raw).expect("fixture");
        let opts = RuntimeOptions::default();
        let ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx);
        crate::nav_history::attach(&ws, cx);
        ws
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

fn send(win: &Win, vcx: &mut Vcx, spec: &str) {
    act(win, vcx, |_, w, _| w.activate_window());
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    vcx.dispatch_keystroke((*win).into(), ks);
    vcx.run_until_parked();
}

fn sidebar(win: &Win, vcx: &mut Vcx) -> bool {
    act(win, vcx, |ws, _, _| ws.shell.sidebar_open)
}

fn profile(win: &Win, vcx: &mut Vcx) -> String {
    act(win, vcx, |ws, _, _| ws.workspace.active_profile.clone())
}

/// Writes the preference the way the settings page does.
fn write_setting(win: &Win, vcx: &mut Vcx, value: Value) {
    let name = format!("wings-keymap-run-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("ui_prefs.json");
    let values = Map::from_iter([(crate::keymap::KEYBINDS_PREF.to_owned(), value)]);
    act(win, vcx, |ws, _, cx| {
        apply_guest_shared_and_status_prefs_at(ws, &values, Some(&path), cx);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn change_clear_and_reset_apply_at_once_in_every_window(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (one, mut v1) = open(cx);
    let (two, mut v2) = open(cx);
    assert!(sidebar(&one, &mut v1) && sidebar(&two, &mut v2));

    let changed = json!({"view.toggleSidebar": ["mod+alt+s"]}).to_string();
    write_setting(&one, &mut v1, json!(changed));
    for (win, vcx) in [(&one, &mut v1), (&two, &mut v2)] {
        send(win, vcx, "secondary-b");
        assert!(sidebar(win, vcx), "the old keys no longer work");
        send(win, vcx, "secondary-alt-s");
        assert!(!sidebar(win, vcx), "the new keys do");
    }
    let shown = || wings_ui::shortcuts::tokens("view.toggleSidebar").expect("published");
    assert_eq!(shown().last().map(String::as_str), Some("S"));

    write_setting(&one, &mut v1, json!(r#"{"view.toggleSidebar":[]}"#));
    for spec in ["secondary-b", "secondary-alt-s"] {
        send(&two, &mut v2, spec);
        assert!(!sidebar(&two, &mut v2), "cleared: {spec}");
    }
    assert!(shown().is_empty());

    write_setting(&one, &mut v1, Value::Null);
    send(&two, &mut v2, "secondary-b");
    assert!(sidebar(&two, &mut v2), "reset");
    assert_eq!(shown().last().map(String::as_str), Some("B"));
}

#[gpui::test]
fn a_conflict_runs_the_first_action_in_the_table(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    cx.update(|cx| {
        set_stored(
            Some(r#"{"nav.cron":["mod+j"],"nav.artifacts":["mod+j"]}"#),
            cx,
        )
    });
    let overview = act(&win, &mut vcx, |ws, _, _| ws.shell.overview_open);
    send(&win, &mut vcx, "secondary-j");
    let (nav, after) = act(&win, &mut vcx, |ws, _, _| {
        (ws.shell.active_nav, ws.shell.overview_open)
    });
    assert_eq!((nav, after), (NavDestination::Library, overview));
}

#[gpui::test]
fn actions_without_default_keys_can_be_assigned(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    use NavDestination as D;
    for (id, want) in [
        ("nav.profiles", D::Agents),
        ("nav.capabilities", D::Market),
        ("nav.messaging", D::Connections),
        ("nav.artifacts", D::Library),
        ("nav.cron", D::Routines),
        ("nav.agents", D::Agents),
        ("profile.create", D::Agents),
    ] {
        cx.update(|cx| set_stored(Some(&json!({ id: ["mod+y"] }).to_string()), cx));
        act(&win, &mut vcx, |ws, w, cx| {
            ws.navigate_to(D::Chats, Instant::now(), w, cx);
        });
        send(&win, &mut vcx, "secondary-y");
        let nav = act(&win, &mut vcx, |ws, _, _| ws.shell.active_nav);
        assert_eq!(nav, want, "{id}");
    }
    let route = act(&win, &mut vcx, |ws, w, cx| {
        run(ws, "nav.messaging", "", w, cx);
        ws.secondary.active_route.clone()
    });
    assert_eq!(route.as_deref(), Some("/messaging"));

    act(&win, &mut vcx, |ws, w, cx| {
        ws.navigate_to(D::Chats, Instant::now(), w, cx);
        ws.handle_sidebar_action(SidebarAction::SelectSession("s1".into()), w, cx);
        w.focus(&ws.focus.clone(), cx);
    });
    let raw = r#"{"session.togglePin":["mod+y"],"view.toggleProfileRail":["mod+u"]}"#;
    cx.update(|cx| set_stored(Some(raw), cx));
    let state = |win: &Win, vcx: &mut Vcx| {
        act(win, vcx, |ws, _, _| {
            let pinned = ws.workspace.sidebar.visible_pinned();
            (pinned.iter().any(|r| r.id == "s1"), ws.shell.rail_collapsed)
        })
    };
    let before = state(&win, &mut vcx);
    send(&win, &mut vcx, "secondary-y");
    send(&win, &mut vcx, "secondary-u");
    assert_eq!(state(&win, &mut vcx), (!before.0, !before.1));
}

#[gpui::test]
fn an_action_without_its_feature_leaves_the_keys_alone_until_hooked(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    let resolve = |win: &Win, vcx: &mut Vcx, spec: &'static str| {
        let event = KeyDownEvent {
            keystroke: Keystroke::parse(spec).expect("keystroke"),
            is_held: false,
            prefer_character_input: false,
        };
        act(win, vcx, |ws, w, cx| try_key(ws, &event, w, cx))
    };
    let hud = if IS_MACOS {
        "cmd-shift-h"
    } else {
        "ctrl-shift-h"
    };
    assert!(!resolve(&win, &mut vcx, hud));
    assert_eq!(wings_ui::shortcuts::tokens("view.toggleHud"), Some(vec![]));
    cx.update(|cx| {
        register_test_hook(
            "view.toggleHud",
            |ws, _, _| {
                ws.shell.rail_collapsed = !ws.shell.rail_collapsed;
                true
            },
            cx,
        );
    });
    let before = act(&win, &mut vcx, |ws, _, _| ws.shell.rail_collapsed);
    assert!(resolve(&win, &mut vcx, hud));
    assert_ne!(
        act(&win, &mut vcx, |ws, _, _| ws.shell.rail_collapsed),
        before
    );
}

#[gpui::test]
fn hud_chord_opens_one_window_and_escape_does_not_close_it(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    cx.update(|cx| register_test_hook("view.toggleHud", crate::hud::toggle, cx));
    send(&win, &mut vcx, "secondary-shift-h");
    let panel = cx.update(|cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(crate::window_tabs::handles(cx).len(), 1);
        cx.windows()
            .into_iter()
            .find(|h| h.window_id() != win.window_id())
            .unwrap()
    });
    let mut floating = Vcx::from_window(panel, cx);
    floating.update(|w, _| w.activate_window());
    floating.run_until_parked();
    assert!(floating.debug_bounds("hud-exit").is_some());
    floating.simulate_keystrokes("escape");
    floating.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    let os = floating.update(|_, cx| cx.platform_info().os);
    floating.dispatch_keystroke(
        panel,
        Keystroke::parse_with_os("secondary-shift-h", os).unwrap(),
    );
    floating.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::ToggleTabMenu, w, cx)
    });
    let p = vcx.debug_bounds("portal-view-hud").unwrap().center();
    vcx.simulate_click(p, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
}

#[gpui::test]
fn right_sidebar_shortcut_hides_and_restores_the_front_tool(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    act(&win, &mut vcx, |ws, w, cx| {
        w.resize(gpui::size(gpui::px(1500.0), gpui::px(900.0)));
        ws.shell.overview_open = false;
        run_menu(ws, "view.showTerminal", w, cx);
        w.focus(&ws.focus.clone(), cx);
    });
    let front = |vcx: &mut Vcx| act(&win, vcx, |ws, _, _| ws.browser_pane.tools.front());
    let terminal = Some(crate::right_panel::Tool::Terminal);
    assert_eq!(front(&mut vcx), terminal);
    send(&win, &mut vcx, "secondary-j");
    assert_eq!(front(&mut vcx), None);
    send(&win, &mut vcx, "secondary-j");
    assert_eq!(front(&mut vcx), terminal);
}

#[gpui::test]
fn the_right_panel_answers_its_shortcuts(cx: &mut gpui::TestAppContext) {
    use crate::right_panel::Tool;
    setup(cx);
    let (win, mut vcx) = open(cx);
    let run =
        |vcx: &mut Vcx, id: &'static str| act(&win, vcx, |ws, w, cx| super::run(ws, id, "", w, cx));
    let front = |vcx: &mut Vcx| act(&win, vcx, |ws, _, _| ws.browser_pane.tools.front());
    for id in [
        "view.nextTerminal",
        "view.prevTerminal",
        "view.closeTerminal",
    ] {
        assert_eq!(run(&mut vcx, id), Declined, "{id} needs a terminal");
    }
    assert_eq!(run(&mut vcx, "view.showFiles"), Ran);
    assert_eq!(front(&mut vcx), Some(Tool::Files));
    assert_eq!(run(&mut vcx, "view.toggleReview"), Ran);
    assert_eq!(front(&mut vcx), Some(Tool::Review));
    assert_eq!(run(&mut vcx, "view.toggleReview"), Ran);
    assert_ne!(front(&mut vcx), Some(Tool::Review));
    assert_eq!(run(&mut vcx, "view.showTerminal"), Ran);
    assert_eq!(front(&mut vcx), Some(Tool::Terminal));
    assert_eq!(run(&mut vcx, "view.closeTerminal"), Ran);
}

#[gpui::test]
fn agents_switch_in_order_and_numbers_fall_through_from_tabs(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.shell.tabs.truncate(1);
        w.focus(&ws.focus.clone(), cx);
    });
    let start = profile(&win, &mut vcx);
    assert_eq!(norm_profile(&start), "default");
    let mut seen = Vec::new();
    for _ in 0..3 {
        send(&win, &mut vcx, "secondary-shift-]");
        seen.push(profile(&win, &mut vcx));
    }
    assert_eq!(seen[..2], ["ada", "other"]);
    assert_eq!(norm_profile(&seen[2]), "default");
    send(&win, &mut vcx, "secondary-shift-[");
    assert_eq!(profile(&win, &mut vcx), "other");

    act(&win, &mut vcx, |ws, _, _| ws.shell.tabs.truncate(1));
    send(&win, &mut vcx, "secondary-1");
    assert_eq!(
        profile(&win, &mut vcx),
        "ada",
        "one tab: the number picks an agent"
    );
}

#[gpui::test]
fn control_tab_walks_chats_when_there_is_one_tab(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("s1".into()), w, cx);
        w.focus(&ws.focus.clone(), cx);
    });
    let mut step = |spec| {
        act(&win, &mut vcx, |ws, w, cx| {
            ws.shell.tabs.retain(|t| t.active);
            w.focus(&ws.focus.clone(), cx);
        });
        send(&win, &mut vcx, spec);
        vcx.simulate_modifiers_change(gpui::Modifiers::none());
        act(&win, &mut vcx, |ws, _, _| {
            ws.workspace.active_session_id.clone()
        })
    };
    assert_eq!(step("ctrl-tab").as_deref(), Some("s2"));
    assert_eq!(step("ctrl-shift-tab").as_deref(), Some("s1"));
}

#[gpui::test]
fn typing_keeps_its_keys(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    cx.update(|cx| {
        set_stored(
            Some(r#"{"nav.cron":["alt+s"],"nav.artifacts":["shift+q"]}"#),
            cx,
        )
    });
    act(&win, &mut vcx, |ws, w, cx| {
        ws.focus_composer_opt(Some(w), cx)
    });
    let dark = act(&win, &mut vcx, |ws, _, _| ws.theme.is_dark());
    for spec in ["shift-x", "shift-q", "alt-s", "/"] {
        send(&win, &mut vcx, spec);
    }
    let after = act(&win, &mut vcx, |ws, _, _| {
        (ws.shell.active_nav, ws.theme.is_dark())
    });
    assert_eq!(after, (NavDestination::Chats, dark));
    send(&win, &mut vcx, "secondary-b");
    assert!(!sidebar(&win, &mut vcx), "a primary chord still works");
}

#[gpui::test]
fn an_input_method_owns_every_key_while_composing(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler;
    setup(cx);
    let (win, mut vcx) = open(cx);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.focus_composer_opt(Some(w), cx);
        ws.composer_input.clone().update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "ni", None, w, cx);
        });
    });
    let before = act(&win, &mut vcx, |ws, _, _| ws.shell.status_bar_open);
    send(&win, &mut vcx, "secondary-shift-s");
    send(&win, &mut vcx, "secondary-,");
    let after = act(&win, &mut vcx, |ws, _, _| {
        (ws.shell.active_nav, ws.shell.status_bar_open)
    });
    assert_eq!(after, (NavDestination::Chats, before));
}

#[gpui::test]
fn nothing_fires_while_the_page_records_a_shortcut(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    act(&win, &mut vcx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Settings
    });
    act(&win, &mut vcx, |_, _, cx| {
        set_recording(cx.entity_id(), true, cx)
    });
    let bound = cx.update(|cx| cx.key_bindings().borrow().bindings().count());
    assert_eq!(bound, 0);
    for spec in ["secondary-b", "secondary-k", "secondary-,"] {
        send(&win, &mut vcx, spec);
    }
    let state = act(&win, &mut vcx, |ws, _, _| {
        (
            ws.shell.sidebar_open,
            ws.shell.command_palette_open,
            ws.shell.active_nav,
        )
    });
    assert_eq!(state, (true, false, NavDestination::Settings));

    act(&win, &mut vcx, |_, _, cx| {
        set_recording(cx.entity_id(), false, cx)
    });
    send(&win, &mut vcx, "secondary-b");
    assert!(!sidebar(&win, &mut vcx));

    // Leaving the page while it records must not leave shortcuts off.
    act(&win, &mut vcx, |ws, _, cx| {
        set_recording(cx.entity_id(), true, cx);
        ws.shell.active_nav = NavDestination::Chats;
    });
    send(&win, &mut vcx, "secondary-b");
    assert!(sidebar(&win, &mut vcx));
}

#[gpui::test]
fn closing_the_recording_window_turns_shortcuts_back_on(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (one, mut v1) = open(cx);
    let (two, mut v2) = open(cx);
    act(&one, &mut v1, |_, w, cx| {
        set_recording(cx.entity_id(), true, cx);
        w.remove_window();
    });
    cx.run_until_parked();
    send(&two, &mut v2, "secondary-b");
    assert!(!sidebar(&two, &mut v2));
}

#[gpui::test]
fn the_first_launch_screen_and_dialogs_block_shortcuts(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    let windows = cx.windows().len();
    act(&win, &mut vcx, |ws, _, _| {
        ws.first_run.open = true;
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.gateway_url = None;
        assert!(layer_blocks(ws));
    });
    let chords = [
        "secondary-b",
        "secondary-shift-n",
        "secondary-,",
        "secondary-shift-s",
    ];
    for on_input in [false, true] {
        if on_input {
            act(&win, &mut vcx, |ws, w, cx| {
                w.focus(&ws.first_run.url_input.focus_handle(cx), cx);
            });
        }
        let before = act(&win, &mut vcx, |ws, _, _| ws.shell.status_bar_open);
        chords.iter().for_each(|spec| send(&win, &mut vcx, spec));
        let after = act(&win, &mut vcx, |ws, _, _| {
            (
                ws.shell.sidebar_open,
                ws.shell.active_nav,
                ws.shell.status_bar_open,
            )
        });
        assert_eq!(
            after,
            (true, NavDestination::Chats, before),
            "input={on_input}"
        );
        assert_eq!(cx.windows().len(), windows);
    }
}

#[gpui::test]
fn back_and_forward_walk_chats_and_pages(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    let (back, forward) = if IS_MACOS {
        ("cmd-[", "cmd-]")
    } else {
        ("alt-left", "alt-right")
    };
    for id in ["s1", "s2"] {
        act(&win, &mut vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectSession(id.into()), w, cx);
        });
    }
    act(&win, &mut vcx, |ws, w, cx| {
        ws.navigate_to(NavDestination::Library, Instant::now(), w, cx);
        w.focus(&ws.focus.clone(), cx);
    });
    let here = |win: &Win, vcx: &mut Vcx| {
        act(win, vcx, |ws, w, cx| {
            w.focus(&ws.focus.clone(), cx);
            (ws.shell.active_nav, ws.workspace.active_session_id.clone())
        })
    };
    let chat = |id: &str| (NavDestination::Chats, Some(id.to_owned()));
    send(&win, &mut vcx, back);
    assert_eq!(here(&win, &mut vcx), chat("s2"));
    send(&win, &mut vcx, back);
    assert_eq!(here(&win, &mut vcx), chat("s1"));
    send(&win, &mut vcx, forward);
    assert_eq!(here(&win, &mut vcx), chat("s2"));
    send(&win, &mut vcx, forward);
    assert_eq!(here(&win, &mut vcx).0, NavDestination::Library);
}

#[gpui::test]
fn slash_focuses_the_composer_and_types_itself(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    let composer = |win: &Win, vcx: &mut Vcx| {
        act(win, vcx, |ws, w, cx| {
            let focused = ws.composer_input.focus_handle(cx).is_focused(w);
            (focused, ws.composer_input.read(cx).text().to_owned())
        })
    };
    assert!(!composer(&win, &mut vcx).0);
    send(&win, &mut vcx, "/");
    assert_eq!(composer(&win, &mut vcx), (true, "/".to_owned()));
}

#[test]
fn reasoning_steps_stop_at_both_ends_and_never_enter_costly_levels() {
    let all = L::ALL;
    let up = |from| step_effort(from, &all, true);
    let down = |from| step_effort(from, &all, false);
    assert_eq!(up(None), Some(Some(L::Minimal)));
    assert_eq!(up(Some(L::High)), Some(Some(L::ExtraHigh)));
    assert_eq!(up(Some(L::ExtraHigh)), None);
    assert_eq!(up(Some(L::Ultra)), None);
    assert_eq!(down(Some(L::Max)), Some(Some(L::ExtraHigh)));
    assert_eq!(down(Some(L::Minimal)), Some(None));
    assert_eq!(down(None), None);
    let some = [L::Low, L::High];
    assert_eq!(step_effort(Some(L::Low), &some, true), Some(Some(L::High)));
    assert_eq!(
        step_effort(Some(L::Medium), &some, false),
        Some(Some(L::Low))
    );
}

#[test]
fn the_new_agent_chord_is_replayed_as_the_user_bound_it() {
    let script = page_key_script("mod+shift+n").expect("letter chord");
    assert!(script.contains("key:'n',code:'KeyN'") && script.contains("shiftKey:true"));
    assert_eq!(page_key_script("mod+'"), None);
}

#[gpui::test]
fn the_bracket_key_folds_the_rail_except_where_it_is_text(cx: &mut gpui::TestAppContext) {
    setup(cx);
    let (win, mut vcx) = open(cx);
    let folded = |vcx: &mut Vcx| act(&win, vcx, |ws, _, _| ws.shell.rail_collapsed);
    let before = folded(&mut vcx);
    send(&win, &mut vcx, "[");
    assert_eq!(folded(&mut vcx), !before);
    let text = act(&win, &mut vcx, |ws, _, _| {
        ws.workspace.composer.text.clone()
    });
    assert_eq!(text, "", "it is not typed into the composer");
    send(&win, &mut vcx, "[");
    assert_eq!(folded(&mut vcx), before);

    act(&win, &mut vcx, |ws, w, cx| ws.focus_composer(w, cx));
    send(&win, &mut vcx, "[");
    assert_eq!(folded(&mut vcx), before, "a text field keeps it");
    act(&win, &mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
        ws.shell.notifications_open = true;
    });
    send(&win, &mut vcx, "[");
    assert_eq!(folded(&mut vcx), before, "an open popover keeps it");
}
