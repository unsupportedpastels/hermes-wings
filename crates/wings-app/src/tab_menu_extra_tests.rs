//! Mounted GPUI tests for parity13 findings #14 (Remove from project in tab submenu).
use gpui::TestAppContext;
use serde_json::Value;
use wings_protocol::sidebar_model::PortalProject;
use wings_sidebar::model::SidebarAction;

use super::actions_tests::{active_tab_id, click_sel, right_click_tab, two_agent_rig, wait_for};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::shell_links::run_tab_command;
use crate::tab_menu_glue;

#[gpui::test]
fn tab_menu_remove_from_project_shown_only_when_in_project_and_targets_alpha(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    // Negative control: neither chat is in a project -> `portal-tab-project-none` is absent.
    right_click_tab(&mut vcx, &alpha_tab);
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(
            tab_menu_glue::action(ws, "project-none", "shared"),
            Some(SidebarAction::MoveSessionToProject {
                session_id: "shared".into(),
                project_id: None,
            })
        );
        assert!(run_tab_command(
            ws,
            &format!("tab:menu-project:{alpha_tab}"),
            w,
            cx
        ));
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-tab-project-0").is_some());
    assert!(
        vcx.debug_bounds("portal-tab-project-none").is_none(),
        "Remove from project must be hidden when chat is not in a project"
    );

    // Dismiss the first menu before reopening.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    // Put both colliding `shared` chats into their respective agents' projects.
    win.update(&mut vcx, |ws, w, cx| {
        ws.live.set_cached_projects(
            "default".into(),
            vec![PortalProject {
                id: "proj-def".into(),
                name: "DefProj".into(),
                session_ids: vec!["shared".into()],
                ..Default::default()
            }],
        );
        ws.live.set_cached_projects(
            "alpha".into(),
            vec![PortalProject {
                id: "proj-alpha".into(),
                name: "AlphaProj".into(),
                session_ids: vec!["shared".into()],
                ..Default::default()
            }],
        );
        ws.live.last_projection_key = None;
        ws.sync_live_after(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Open alpha/shared's Move to project submenu while default/shared stays active.
    right_click_tab(&mut vcx, &alpha_tab);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(run_tab_command(
            ws,
            &format!("tab:menu-project:{alpha_tab}"),
            w,
            cx
        ));
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("portal-tab-project-none").is_some(),
        "Remove from project must appear when chat is in a project"
    );
    click_sel(&mut vcx, "portal-tab-project-none");
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    wait_for(&mut vcx, |_| {
        http.snapshot()
            .iter()
            .any(|r| r.line.starts_with("PATCH /api/sessions/shared "))
    });
    let patch = http
        .snapshot()
        .into_iter()
        .find(|r| r.line.starts_with("PATCH /api/sessions/shared "))
        .unwrap();
    let body: Value = serde_json::from_str(&patch.body).expect("json");
    assert_eq!(
        body["profile"], "alpha",
        "must detach alpha, not active default"
    );
    assert!(
        body.get("project_id").is_some_and(Value::is_null)
            || body["project_membership"]["state"] == "detached",
        "expected detach payload, got {body}"
    );
    assert_eq!(
        win.read_with(&vcx, |_, cx| cx.global::<Pcg>().0.selected)
            .unwrap(),
        0
    );

    // Keyboard activation (Down + Enter) in the Move to project submenu also emits project-none.
    win.update(&mut vcx, |ws, w, cx| {
        ws.live.set_cached_projects(
            "alpha".into(),
            vec![PortalProject {
                id: "proj-alpha".into(),
                name: "AlphaProj".into(),
                session_ids: vec!["shared".into()],
                ..Default::default()
            }],
        );
        ws.live.last_projection_key = None;
        ws.sync_live_after(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let patches_before = http
        .snapshot()
        .iter()
        .filter(|r| r.line.starts_with("PATCH /api/sessions/shared "))
        .count();
    right_click_tab(&mut vcx, &alpha_tab);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(run_tab_command(
            ws,
            &format!("tab:menu-project:{alpha_tab}"),
            w,
            cx
        ));
    })
    .unwrap();
    vcx.run_until_parked();
    // `AlphaProj` is disabled (current), so Down lands directly on `Remove from project`.
    vcx.simulate_keystrokes("down");
    vcx.simulate_keystrokes("enter");
    wait_for(&mut vcx, |_| {
        http.snapshot()
            .iter()
            .filter(|r| r.line.starts_with("PATCH /api/sessions/shared "))
            .count()
            > patches_before
    });
    assert_eq!(active_tab_id(win, &vcx), def_tab);
}

#[gpui::test]
fn tab_menu_canonical_bot_omits_rename_toggles_agent_name_and_opens_via_shift_f10(
    cx: &mut TestAppContext,
) {
    use gpui::BorrowAppContext;

    let (win, mut vcx, _http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    // Mark alpha's tab as its canonical Bot Chat; leave default's tab as a regular chat.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[1].bot_root = Some("root-alpha".into());
        });
        ws.live.last_projection_key = None;
        ws.sync_live_after(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Non-canonical chat tab in Advanced mode: keeps Rename, omits Hide/Show agent name.
    right_click_tab(&mut vcx, &def_tab);
    assert!(vcx.debug_bounds("portal-tab-ctx-rename").is_some());
    assert!(vcx.debug_bounds("portal-tab-ctx-agent-name").is_none());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    // Canonical bot chat tab in Advanced mode: omits Rename, shows Hide/Show agent name.
    assert!(!vcx.read(crate::workspace::stage_pill::menu::is_compact));
    right_click_tab(&mut vcx, &alpha_tab);
    assert!(
        vcx.debug_bounds("portal-tab-ctx-rename").is_none(),
        "canonical bot chat tab must omit Rename"
    );
    let close_all = vcx
        .debug_bounds("portal-tab-ctx-close-all")
        .expect("close-all");
    let agent_name = vcx
        .debug_bounds("portal-tab-ctx-agent-name")
        .expect("canonical bot chat tab in Advanced mode must show Hide/Show agent name");
    let archive = vcx.debug_bounds("portal-tab-ctx-archive").expect("archive");
    assert!(
        close_all.bottom() <= agent_name.top() && agent_name.bottom() <= archive.top(),
        "Hide/Show agent name must sit between Close all and Archive"
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.tab_chat.agent_name_compact)
            .unwrap(),
        Some(false)
    );
    click_sel(&mut vcx, "portal-tab-ctx-agent-name");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "toggle must not switch active tab"
    );
    assert!(vcx.read(crate::workspace::stage_pill::menu::is_compact));

    // Re-open shows Show agent name (`Some(true)`) and toggles back to false.
    right_click_tab(&mut vcx, &alpha_tab);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.tab_chat.agent_name_compact)
            .unwrap(),
        Some(true)
    );
    click_sel(&mut vcx, "portal-tab-ctx-agent-name");
    assert!(!vcx.read(crate::workspace::stage_pill::menu::is_compact));

    // Direct rename command on a canonical bot chat tab must be refused.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(run_tab_command(
            ws,
            &format!("tab:rename:{alpha_tab}"),
            w,
            cx
        ));
        assert!(
            ws.rename.is_none(),
            "direct rename on canonical bot tab must not open"
        );
    })
    .unwrap();

    // Simple mode: canonical bot chat tab still omits Rename AND omits Hide/Show agent name.
    win.update(&mut vcx, |ws, _, cx| crate::interface_mode::toggle(ws, cx))
        .unwrap();
    vcx.run_until_parked();
    assert!(vcx.read(crate::interface_mode::is_simple));
    right_click_tab(&mut vcx, &alpha_tab);
    assert!(vcx.debug_bounds("portal-tab-ctx-rename").is_none());
    assert!(
        vcx.debug_bounds("portal-tab-ctx-agent-name").is_none(),
        "Simple mode must omit Hide/Show agent name per chat-agent-tab.tsx:69"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    // Sub-claim 22c: walk keyboard focus to the tab strip and press Shift+F10 and `menu`.
    // (Clicking a tab calls `prevent_default()` so the composer keeps focus.)
    win.update(&mut vcx, |ws, _, cx| crate::interface_mode::toggle(ws, cx))
        .unwrap();
    vcx.run_until_parked();
    let mut opened_shift_f10 = false;
    for _ in 0..80 {
        vcx.update(|w, cx| w.focus_next(cx));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("shift-f10");
        vcx.run_until_parked();
        if vcx.debug_bounds("portal-tab-context-menu").is_some() {
            opened_shift_f10 = true;
            break;
        }
        if win
            .read_with(&vcx, |ws, _| {
                ws.shell.tab_context_menu.is_some() || ws.shell.empty_menu.is_some()
            })
            .unwrap()
        {
            vcx.simulate_keystrokes("escape");
            vcx.run_until_parked();
        }
    }
    assert!(
        opened_shift_f10,
        "Shift+F10 on a keyboard-focused tab must open its context menu"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("menu");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("portal-tab-context-menu").is_some(),
        "ContextMenu (`menu`) key on a keyboard-focused tab must open its context menu"
    );
}

#[gpui::test]
fn empty_chrome_menu_shows_toggle_tabs_only_on_native_views(cx: &mut TestAppContext) {
    use wings_shell::model::{EmptyPlace, NavDestination, ShellAction};

    let (win, mut vcx, _http, _hrx, _arx, _def_tab, _alpha_tab) = two_agent_rig(cx);
    // Hide tab bar via the same action as the tab context menu's "Hide tab bar".
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::ToggleTabBar, w, cx);
        assert!(!ws.shell.show_tab_bar);
        ws.handle_shell_action(
            ShellAction::OpenEmptyMenu(EmptyPlace::Chrome, 40.0, 200.0),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();

    let toggle = vcx
        .debug_bounds("portal-empty-menu-toggle-tabs")
        .expect("EmptyPlace::Chrome on native Chats must show Toggle tabs");
    let settings = vcx
        .debug_bounds("portal-empty-menu-settings")
        .expect("settings");
    assert!(
        toggle.bottom() <= settings.top(),
        "Toggle tabs must precede Settings"
    );
    click_sel(&mut vcx, "portal-empty-menu-toggle-tabs");
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.show_tab_bar).unwrap(),
        "clicking Toggle tabs must restore the hidden tab bar"
    );

    // Keyboard activation (Down to Toggle tabs + Enter) hides it again.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(
            ShellAction::OpenEmptyMenu(EmptyPlace::Chrome, 40.0, 200.0),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    // Items: New chat (1), New window (2), Command palette (3), Toggle tabs (4), Settings (5).
    vcx.simulate_keystrokes("down down down down enter");
    vcx.run_until_parked();
    assert!(
        !win.read_with(&vcx, |ws, _| ws.shell.show_tab_bar).unwrap(),
        "keyboard activation of Toggle tabs must toggle the tab bar"
    );

    // Negative controls: omitted in Chat / ChatList pane body menus (`primaryOnly` in Desktop).
    for place in [EmptyPlace::Chat, EmptyPlace::ChatList] {
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::OpenEmptyMenu(place, 200.0, 200.0), w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("portal-empty-menu-toggle-tabs").is_none());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
    }

    // Negative control: omitted on non-native / secondary pages (Desktop omits on workspace pages).
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        ws.handle_shell_action(
            ShellAction::OpenEmptyMenu(EmptyPlace::Chrome, 40.0, 200.0),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-empty-menu-toggle-tabs").is_none());
}
