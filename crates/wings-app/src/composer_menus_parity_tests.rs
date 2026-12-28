//! Mounted regression tests for parity13 #18 (Attach menu Simple mode + plugin providers)
//! and #20 (More menu Wake word pending state + problem hint).

use gpui::{
    Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, size,
};
use wings_composer::model::ComposerMenu;
use wings_ui::plugin_marks::{PluginMark, PluginMarks, replace as replace_plugin_marks};
use wings_ui::scale::px;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn open(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: None,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let loaded = LoadedWorkspace::empty(Some("fixture".into()));
    let win = cx.open_window(size(px(1280.0), px(800.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    (win, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    for _ in 0..3 {
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    }
}

fn send_key(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
    draw(vcx);
}

struct ClearMarks;
impl Drop for ClearMarks {
    fn drop(&mut self) {
        replace_plugin_marks(PluginMarks::default());
    }
}

#[gpui::test]
fn attach_menu_hides_folder_in_simple_mode_and_navigates_sanitized_plugin_rows(
    cx: &mut TestAppContext,
) {
    let _clear = ClearMarks;
    let (win, mut vcx) = open(cx);
    replace_plugin_marks(PluginMarks {
        attach: vec![
            PluginMark {
                plugin: "demo".into(),
                id: "empty".into(),
                text: "   \n\t  ".into(),
                ..PluginMark::default()
            },
            PluginMark {
                plugin: "demo".into(),
                id: "one".into(),
                text: "From \x07Notes".into(),
                ..PluginMark::default()
            },
        ],
        ..PluginMarks::default()
    });

    // Advanced mode (default): Folder row and plugin separator/row are shown.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Attach;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-attach-menu").is_some());
    assert!(vcx.debug_bounds("composer-attach-menu-folder").is_some());
    assert!(
        vcx.debug_bounds("composer-attach-plugin-sep").is_some(),
        "plugin rows should be preceded by a separator"
    );
    assert!(
        vcx.debug_bounds("portal-composer-attach-tip").is_some(),
        "attach menu tip row should expose selector"
    );
    assert!(
        vcx.debug_bounds("composer.attachments-demo-empty")
            .is_none()
    );
    assert!(vcx.debug_bounds("composer.attachments-demo-one").is_some());

    // Simple mode: Folder row is hidden; Files and Link and plugin row remain.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.status_ui.simple = true;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(
        vcx.debug_bounds("composer-attach-menu-folder").is_none(),
        "Simple mode must hide the Folder row in the attach menu"
    );
    assert!(vcx.debug_bounds("composer-attach-menu-files").is_some());
    assert!(vcx.debug_bounds("composer-attach-menu-url").is_some());

    // Keyboard navigation walks Files and photos -> Link -> From Notes (skipping Folder and dropped blank row).
    send_key(win, &mut vcx, "down");
    let active = |vcx: &mut VisualTestContext| {
        vcx.update(|w, cx| wings_ui::menu_nav::active_label("composer-attach-menu", w, cx))
    };
    assert_eq!(active(&mut vcx).as_deref(), Some("Files and photos"));
    send_key(win, &mut vcx, "down");
    assert_eq!(active(&mut vcx).as_deref(), Some("Link"));
    send_key(win, &mut vcx, "down");
    assert_eq!(active(&mut vcx).as_deref(), Some("From Notes"));
    send_key(win, &mut vcx, "end");
    assert_eq!(active(&mut vcx).as_deref(), Some("From Notes"));

    // Clicking the plugin row dismisses the menu cleanly without panicking.
    let row = vcx
        .debug_bounds("composer.attachments-demo-one")
        .expect("plugin row");
    vcx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-attach-menu").is_none());

    // When no plugin attachment providers are registered, no plugin separator is drawn.
    replace_plugin_marks(PluginMarks::default());
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Attach;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-attach-plugin-sep").is_none());
}

#[gpui::test]
fn more_menu_shows_wake_problem_hint_when_notice_present(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    // Resting state: no notice -> no hint row.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::More;
        ws.workspace.composer.wake_notice = "   ".into();
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-more-menu").is_some());
    assert!(vcx.debug_bounds("composer-more-wake-hint").is_none());

    // Long problem notice shows hint and keeps menu width capped at MORE_MENU_MAX_WIDTH (300px).
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.wake_notice =
            "The wake word is set to another surface (wake_word.surface) and cannot start here"
                .into();
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    let menu = vcx.debug_bounds("composer-more-menu").expect("more menu");
    let hint = vcx
        .debug_bounds("composer-more-wake-hint")
        .expect("More menu Wake word row should show wake_notice as a problem hint");
    assert!(
        f32::from(menu.size.width) <= 300.5,
        "menu width {:?} should stay within MORE_MENU_MAX_WIDTH",
        menu.size.width
    );
    assert!(hint.size.height > px(0.0));

    // Pending state disables the Wake word row for both mouse click and keyboard navigation.
    let toasts_before = win
        .update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.wake_word_pending = true;
            assert!(
                !ws.workspace
                    .composer
                    .apply_action(wings_composer::model::ComposerAction::ToggleWakeWord)
            );
            cx.notify();
            ws.shell.toasts.len()
        })
        .unwrap();
    draw(&mut vcx);

    let wake_row = vcx
        .debug_bounds("composer-more-wake-word")
        .expect("wake row");
    vcx.simulate_mouse_down(wake_row.center(), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(wake_row.center(), MouseButton::Left, Modifiers::none());
    draw(&mut vcx);
    let (open_menu, enabled, toasts_after) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.workspace.composer.open_menu,
                ws.workspace.composer.wake_word_enabled,
                ws.shell.toasts.len(),
            )
        })
        .unwrap();
    assert_eq!(open_menu, ComposerMenu::More);
    assert!(!enabled);
    assert_eq!(toasts_after, toasts_before);

    // Down highlights Change model, second Down skips disabled Wake word -> Read replies aloud.
    send_key(win, &mut vcx, "down");
    let active = |vcx: &mut VisualTestContext| {
        vcx.update(|w, cx| wings_ui::menu_nav::active_label("composer-more-menu", w, cx))
    };
    assert_eq!(active(&mut vcx).as_deref(), Some("Change model"));
    send_key(win, &mut vcx, "down");
    assert_eq!(active(&mut vcx).as_deref(), Some("Read replies aloud"));

    // Clearing pending re-enables Wake word in keyboard navigation.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.wake_word_pending = false;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    send_key(win, &mut vcx, "up");
    assert_eq!(
        active(&mut vcx).as_deref(),
        Some("Wake word \"hey hermes\"")
    );
}

#[gpui::test]
fn attach_menu_drops_plugin_rows_in_all_windows_when_plugin_stops(cx: &mut TestAppContext) {
    let _clear = ClearMarks;
    let (win1, mut vcx1) = open(cx);
    let (win2, mut vcx2) = open(cx);
    replace_plugin_marks(PluginMarks {
        attach: vec![PluginMark {
            plugin: "demo".into(),
            id: "one".into(),
            text: "From Notes".into(),
            ..PluginMark::default()
        }],
        ..PluginMarks::default()
    });
    for (win, vcx) in [(win1, &mut vcx1), (win2, &mut vcx2)] {
        win.update(vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Attach;
            cx.notify();
        })
        .unwrap();
        draw(vcx);
        assert!(vcx.debug_bounds("composer-attach-plugin-sep").is_some());
    }

    // Plugin stops and clears its host slot marks; refresh_windows must redraw BOTH windows.
    vcx1.update(|_, cx| crate::plugin_host::slots::clear_marks_and_refresh_for_test(cx));
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    assert!(vcx1.debug_bounds("composer-attach-plugin-sep").is_none());
    assert!(vcx2.debug_bounds("composer-attach-plugin-sep").is_none());
    assert!(vcx1.debug_bounds("composer-attach-menu").is_some());
    assert!(vcx2.debug_bounds("composer-attach-menu").is_some());
}
