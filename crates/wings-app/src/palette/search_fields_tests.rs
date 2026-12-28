//! Tests verifying command palette (row 7) and model picker (row 8) search boxes use
//! the shared `ComposerInput` with paste, copy, select all, caret, delete both ways,
//! word delete, undo/redo, IME composition, and list navigation.

use gpui::{
    ClipboardItem, Entity, EntityInputHandler, Focusable, Keystroke, TestAppContext,
    VisualTestContext, WindowHandle,
};
use wings_composer::ComposerInput;
use wings_composer::model::{ComposerAction, ComposerMenu, ModelOption};
use wings_shell::model::PalettePage;

use crate::RuntimeOptions;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};

type Win = WindowHandle<WingsWorkspace>;

fn open_workspace(cx: &mut TestAppContext) -> (Win, VisualTestContext) {
    crate::install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(Some("fixture".into()));
        let mut ws = WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        );
        ws.workspace.composer.available_models = vec![
            ModelOption {
                id: "m1".into(),
                display_name: "Alpha One".into(),
                provider: "Acme".into(),
                context_label: String::new(),
                is_selected: false,
                badge: None,
            },
            ModelOption {
                id: "m2".into(),
                display_name: "Beta Two".into(),
                provider: "Acme".into(),
                context_label: String::new(),
                is_selected: false,
                badge: None,
            },
        ];
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |_, w, _| w.activate_window()).unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

fn key(win: Win, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
}

fn word_backspace(vcx: &mut VisualTestContext) -> &'static str {
    if vcx.update(|_, cx| cx.platform_info().os == gpui::OperatingSystem::Mac) {
        "alt-backspace"
    } else {
        "ctrl-backspace"
    }
}

fn verify_editing(
    win: Win,
    vcx: &mut VisualTestContext,
    input: &Entity<ComposerInput>,
    read_query: impl Fn(&WingsWorkspace) -> String,
) {
    let query = |vcx: &VisualTestContext| win.read_with(vcx, |ws, _| read_query(ws)).unwrap();
    let text = |vcx: &VisualTestContext| vcx.read(|cx| input.read(cx).text().to_owned());

    // Focus + typing.
    vcx.update(|w, cx| assert!(input.focus_handle(cx).is_focused(w)));
    crate::chat_search::input::tests::search_chords(vcx, query);
    vcx.simulate_input("abcd");
    assert_eq!(text(vcx), "abcd");
    assert_eq!(query(vcx), "abcd");

    // Caret left + forward delete.
    key(win, vcx, "left");
    key(win, vcx, "left");
    key(win, vcx, "delete");
    assert_eq!(text(vcx), "abd");
    assert_eq!(query(vcx), "abd");

    // Backward delete.
    key(win, vcx, "backspace");
    assert_eq!(text(vcx), "ad");

    // Home / End + paste.
    key(win, vcx, "end");
    vcx.write_to_clipboard(ClipboardItem::new_string(" xyz".into()));
    key(win, vcx, "secondary-v");
    assert_eq!(text(vcx), "ad xyz");
    assert_eq!(query(vcx), "ad xyz");

    // Undo and redo.
    key(win, vcx, "secondary-z");
    assert_eq!(text(vcx), "ad");
    key(win, vcx, "secondary-shift-z");
    assert_eq!(text(vcx), "ad xyz");

    // Select all + copy.
    key(win, vcx, "secondary-a");
    vcx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
    key(win, vcx, "secondary-c");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("ad xyz")
    );

    // Collapse to end + word delete.
    key(win, vcx, "end");
    let wbs = word_backspace(vcx);
    key(win, vcx, wbs);
    assert_eq!(text(vcx), "ad ");

    // Select all + backspace clears.
    key(win, vcx, "secondary-a");
    key(win, vcx, "backspace");
    assert_eq!(text(vcx), "");
    assert_eq!(query(vcx), "");

    // IME composition (`replace_and_mark_text_in_range` + commit).
    win.update(vcx, |_, w, cx| {
        input.update(cx, |inp, cx| {
            inp.replace_and_mark_text_in_range(None, "ni", None, w, cx);
            assert!(inp.marked_range().is_some());
        });
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(text(vcx), "ni");
    // Escape during IME unmarks without closing the surrounding overlay.
    key(win, vcx, "escape");
    win.update(vcx, |_, _, cx| {
        assert!(input.read(cx).marked_range().is_none());
    })
    .unwrap();
    // Clear back to empty.
    key(win, vcx, "secondary-a");
    key(win, vcx, "backspace");
}

#[gpui::test]
fn command_palette_search_supports_full_editing_and_navigation(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx);
    win.update(&mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx))
        .unwrap();
    vcx.run_until_parked();
    let input = win
        .read_with(&vcx, |ws, _| ws.palette.input().expect("palette input"))
        .unwrap();

    verify_editing(win, &mut vcx, &input, |ws| ws.shell.command_query.clone());
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.command_palette_open)
            .unwrap()
    );

    // Up/Down still moves selection.
    let before = win
        .read_with(&vcx, |ws, _| ws.shell.command_selected_index)
        .unwrap();
    key(win, &mut vcx, "down");
    let after = win
        .read_with(&vcx, |ws, _| ws.shell.command_selected_index)
        .unwrap();
    assert_ne!(before, after);

    // Empty Backspace on a nested page steps back; Escape closes palette.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.open_palette_page(Some(PalettePage::Theme));
        crate::palette::sync_input(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    key(win, &mut vcx, "backspace");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.command_page).unwrap(),
        None
    );
    key(win, &mut vcx, "escape");
    assert!(
        !win.read_with(&vcx, |ws, _| ws.shell.command_palette_open)
            .unwrap()
    );
}

#[gpui::test]
fn model_picker_search_supports_full_editing_and_navigation(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_composer_action_in(ComposerAction::ToggleMenu(ComposerMenu::Model), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let input = win
        .read_with(&vcx, |ws, _| {
            ws.trigger_bounds
                .model_search_input()
                .expect("model search input")
        })
        .unwrap();

    verify_editing(win, &mut vcx, &input, |ws| {
        ws.workspace.composer.model_filter.clone()
    });
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::Model
    );

    // Escape closes the model picker when empty.
    key(win, &mut vcx, "escape");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::None
    );
}
