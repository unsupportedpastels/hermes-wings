use gpui::{Keystroke, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use wings_sidebar::project_model::ProjectRowModel;

use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;

pub(super) fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(Some("fixture".into()));
        let mode = ConnectionMode::Fixture;
        WingsWorkspace::from_loaded(loaded, mode, RuntimeOptions::default(), cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(cx, |ws, w, cx| {
        w.activate_window();
        ws.toggle_command_palette(w, cx);
    })
    .unwrap();
    (win, vcx)
}

pub(super) fn shown(ws: &Ws) -> Vec<&CommandItem> {
    let sh = &ws.shell;
    rank_commands(&sh.commands, &sh.command_query, sh.command_page)
}

fn press(vcx: &mut VisualTestContext, win: WindowHandle<Ws>, keys: &'static str) {
    for key in keys.split(' ') {
        vcx.dispatch_keystroke(win.into(), Keystroke::parse(key).expect("a key"));
    }
    vcx.run_until_parked();
}

/// Highlights the shown row labelled `label` and presses Enter.
fn enter(vcx: &mut VisualTestContext, win: WindowHandle<Ws>, label: &str) {
    win.update(vcx, |ws, _, cx| {
        let at = shown(ws).iter().position(|c| c.label == label);
        ws.shell.command_selected_index = at.unwrap_or_else(|| panic!("no row {label}"));
        follow_highlight(ws, cx);
    })
    .unwrap();
    press(vcx, win, "enter");
}

#[gpui::test]
fn the_first_list_opens_as_desktops(cx: &mut TestAppContext) {
    let (win, vcx) = open(cx);
    win.read_with(&vcx, |ws, _| {
        let rows = shown(ws);
        let mut groups: Vec<&str> = rows.iter().filter_map(|r| r.category.as_deref()).collect();
        groups.dedup();
        let want = [
            "Go to",
            "Commands",
            "Command Center",
            "Appearance",
            "Settings",
        ];
        assert_eq!(groups, want);
        let in_group = |group: &str| {
            let rows = rows.iter().filter(|r| r.category.as_deref() == Some(group));
            rows.map(|r| r.label.as_str()).collect::<Vec<_>>()
        };
        let want = "New chat|New window|Settings|Connections|Hermes Market|Messaging|Library|\
                    Routines|Agents|Spawn tree|Memory Graph";
        assert_eq!(in_group("Go to").join("|"), want);
        let settings = in_group("Settings");
        assert_eq!(settings.len(), 23);
        assert_eq!(
            (settings[0], settings[22]),
            ("Models", "Transfer to Hermes Cloud")
        );
        assert_eq!(
            in_group("Appearance"),
            ["Change theme", "Change color mode…"]
        );
    })
    .unwrap();
}

#[gpui::test]
fn every_row_has_its_own_id_and_a_handler(cx: &mut TestAppContext) {
    let (win, vcx) = open(cx);
    win.read_with(&vcx, |ws, _| {
        let commands = &ws.shell.commands;
        let ids: std::collections::HashSet<&str> = commands.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), commands.len());
        for item in commands {
            let own = parse(&item.id).is_some() || item.id.starts_with("cmd:");
            assert!(own, "nothing runs {}", item.id);
        }
    })
    .unwrap();
    let project = Row::Project(ProjectTarget {
        owner: Some(wings_sidebar::model::ProjectOwner {
            connection_id: None,
            profile: "ops".into(),
        }),
        id: "p:1".into(),
    });
    assert_eq!(parse(&project.id()), Some(project));
}

#[gpui::test]
fn design_system_opens_from_the_commands_group(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    enter(&mut vcx, win, "Design system");
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.shell.command_palette_open);
        assert_eq!(ws.secondary.active_route.as_deref(), Some("/design-system"));
    })
    .unwrap();
}

#[gpui::test]
fn a_page_row_opens_that_page(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    enter(&mut vcx, win, "Library");
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.shell.command_palette_open);
        assert_eq!(ws.shell.active_nav, NavDestination::Library);
    })
    .unwrap();
    win.update(&mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx))
        .unwrap();
    press(&mut vcx, win, "t e x t space s i z e");
    enter(&mut vcx, win, "Text size");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        let route = ws.secondary.active_route.as_deref().unwrap_or_default();
        assert!(
            route.contains("setting=appearance.chat-text-scale"),
            "{route}"
        );
    })
    .unwrap();
}

#[gpui::test]
fn a_theme_shows_while_highlighted_and_stays_only_when_chosen(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    enter(&mut vcx, win, "Change theme");
    let look = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| (ws.theme, ws.skin.clone()))
            .unwrap()
    };
    let before = look(&vcx);
    let highlight = |vcx: &mut VisualTestContext, label: &str| {
        win.update(vcx, |ws, w, cx| {
            let at = shown(ws).iter().position(|c| c.label == label).unwrap();
            ws.handle_shell_action(ShellAction::HighlightCommand(at), w, cx);
        })
        .unwrap();
    };
    highlight(&mut vcx, "Ember");
    assert_eq!(look(&vcx).1, "ember");
    assert_ne!(look(&vcx).0, before.0);
    press(&mut vcx, win, "escape");
    assert_eq!(look(&vcx), before, "Back gives the look back");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.shell.command_palette_open && ws.shell.command_page.is_none());
    })
    .unwrap();

    enter(&mut vcx, win, "Change theme");
    enter(&mut vcx, win, "Midnight");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.shell.command_palette_open, "stays open for another");
        let row = shown(ws).into_iter().find(|c| c.label == "Midnight");
        assert!(row.is_some_and(|c| c.active));
    })
    .unwrap();
    press(&mut vcx, win, "escape escape");
    assert_eq!(look(&vcx).1, "midnight");
}

#[gpui::test]
fn switches_say_their_state_and_change_it(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let state = |vcx: &VisualTestContext, label: &str| {
        win.read_with(vcx, |ws, _| {
            let row = shown(ws).into_iter().find(|c| c.label == label);
            row.and_then(|c| c.detail.clone())
        })
        .unwrap()
    };
    for label in ["Toggle status bar", "Toggle Chats tab", "Toggle tabs"] {
        let before = state(&vcx, label).unwrap();
        enter(&mut vcx, win, label);
        let after = state(&vcx, label).unwrap();
        assert!(
            before != after && ["on", "off"].contains(&after.as_str()),
            "{label}"
        );
    }
    enter(&mut vcx, win, "Switch to Simple mode");
    let now = state(&vcx, "Switch to Advanced mode");
    assert_eq!(now.as_deref(), Some("Currently Simple"));
    assert!(vcx.update(|_, cx| interface_mode::is_simple(cx)));
}

#[gpui::test]
fn an_empty_search_steps_back_on_backspace(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    enter(&mut vcx, win, "Change color mode…");
    press(&mut vcx, win, "d backspace");
    let page = |vcx: &VisualTestContext| win.read_with(vcx, |ws, _| ws.shell.command_page).unwrap();
    assert_eq!(page(&vcx), Some(PalettePage::ColorMode));
    press(&mut vcx, win, "backspace");
    assert_eq!(page(&vcx), None);
}

#[gpui::test]
fn projects_start_a_chat_and_preview_it_while_a_modifier_is_held(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.projects = vec![ProjectRowModel {
            id: "p1".into(),
            name: "Garden".into(),
            path: Some("/work/garden".into()),
            ..ProjectRowModel::default()
        }];
        rebuild(ws, cx);
        let row = shown(ws).into_iter().find(|c| c.label == "Garden").unwrap();
        assert_eq!(row.category.as_deref(), Some("Projects"));
        assert_eq!(row.mod_label.as_deref(), Some("New chat in Garden"));
        assert!(matches!(parse(&row.id), Some(Row::Project(t)) if t.id == "p1"));
        ws.shell.command_query = "/work/gar".into();
        assert_eq!(shown(ws)[0].label, "Garden");
        follow_modifiers(ws, true, cx);
        assert!(ws.shell.command_mod_held);
    })
    .unwrap();
}

#[gpui::test]
fn installed_themes_are_listed_and_bring_the_mode_they_can_show(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let dark = json!({"background": "#101018", "foreground": "#f0f0f0", "primary": "#7aa2f7"});
    let theme =
        json!({"name": "vsc-night", "label": "Night Drive", "colors": dark, "darkColors": dark});
    let record = json!({ "vsc-night": theme }).to_string();
    win.update(&mut vcx, |ws, w, cx| {
        let mut values = serde_json::Map::new();
        values.insert(
            crate::theme_glue::USER_THEMES_PREF_KEY.to_owned(),
            record.into(),
        );
        crate::theme_glue::apply_prefs(ws, &values, None, cx);
        themes::pick(ws, Some("mono"), Some(ThemeModePick::Light), cx);
        rebuild(ws, cx);
        ws.shell.command_query = "night drive".into();
        let id = shown(ws)[0].id.clone();
        ws.handle_shell_action(ShellAction::RunCommand(id), w, cx);
        assert_eq!(ws.skin, "vsc-night");
        assert!(ws.theme.is_dark());
        assert_eq!(crate::theme_glue::mode_pref(&ws.theme), "dark");
    })
    .unwrap();
}
