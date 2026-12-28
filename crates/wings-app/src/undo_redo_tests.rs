//! End-to-end Undo/Redo tests covering the real keystroke dispatch path, Edit-menu
//! action dispatch, `ComposerInput`, `CodeEditor`, archive undo isolation, and webview undo.

use gpui::{
    Action, BorrowAppContext, Entity, Focusable, Keystroke, TestAppContext, VisualTestContext,
    WindowHandle,
};
use wings_composer::code_editor::CodeEditor;
use wings_composer::input::ComposerInput;
use wings_shell::model::NavDestination;
use wings_sidebar::model::SidebarAction;
use wings_ui::Theme;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use crate::RuntimeOptions;
use crate::bootstrap::{Redo, Undo, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};

fn open(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    crate::install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        let _ = (loaded.create_new_chat(None), loaded.create_new_chat(None));
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |_, w, _| w.activate_window()).unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

fn press(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
}

fn available(vcx: &mut VisualTestContext, action: &dyn Action) -> bool {
    vcx.update(|w, cx| w.is_action_available(action, cx))
}

fn read_input(vcx: &VisualTestContext, input: &Entity<ComposerInput>) -> String {
    vcx.read(|cx| input.read(cx).text().to_owned())
}

fn verify_input_undo_redo(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    input: &Entity<ComposerInput>,
) {
    win.update(vcx, |_, w, cx| {
        w.focus(&input.focus_handle(cx), cx);
        input.update(cx, |i, cx| {
            i.clear(cx);
            assert!(i.insert_undoable("alpha", Some(w), cx));
            assert!(i.insert_undoable(" beta", Some(w), cx));
        });
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(read_input(vcx, input), "alpha beta");
    assert!(available(vcx, &Undo) && available(vcx, &Redo));

    // Real key path (with app menus installed).
    press(win, vcx, "secondary-z");
    assert_eq!(read_input(vcx, input), "alpha");
    press(win, vcx, "secondary-z");
    assert_eq!(read_input(vcx, input), "");
    press(win, vcx, "secondary-shift-z");
    assert_eq!(read_input(vcx, input), "alpha");
    press(win, vcx, "secondary-shift-z");
    assert_eq!(read_input(vcx, input), "alpha beta");

    // Edit menu path (`dispatch_action`).
    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    assert_eq!(read_input(vcx, input), "alpha");
    vcx.dispatch_action(Redo);
    vcx.run_until_parked();
    assert_eq!(read_input(vcx, input), "alpha beta");

    // Windows/Linux Ctrl+Y redo path.
    #[cfg(not(target_os = "macos"))]
    {
        press(win, vcx, "secondary-z");
        assert_eq!(read_input(vcx, input), "alpha");
        press(win, vcx, "ctrl-y");
        assert_eq!(read_input(vcx, input), "alpha beta");
    }
}

#[gpui::test]
fn composer_find_and_rename_inputs_undo_and_redo_by_key_and_menu(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);

    let composer = win
        .read_with(&vcx, |ws, _| ws.composer_input.clone())
        .unwrap();
    verify_input_undo_redo(win, &mut vcx, &composer);

    let find_input = win
        .update(&mut vcx, |ws, w, cx| {
            crate::keymap_run::run_menu(ws, "view.findInPage", w, cx);
            ws.find.input.clone()
        })
        .unwrap();
    vcx.run_until_parked();
    verify_input_undo_redo(win, &mut vcx, &find_input);

    let rename_input = win
        .update(&mut vcx, |ws, w, cx| {
            ws.find.input.update(cx, |i, cx| i.clear(cx));
            ws.workspace.transcript.find.open = false;
            ws.rename = Some(crate::rename_modal::RenameSessionState::new(
                "s1".into(),
                "Old".into(),
            ));
            w.focus(&ws.rename_input.focus_handle(cx), cx);
            ws.rename_input.clone()
        })
        .unwrap();
    vcx.run_until_parked();
    verify_input_undo_redo(win, &mut vcx, &rename_input);
}

#[gpui::test]
fn code_editor_undoes_and_redoes_by_key_and_menu(cx: &mut TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let win = cx.add_window(|w, cx| CodeEditor::new("one", Theme::light(), w, cx));
    let editor = win.root(cx).expect("editor");
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.update(|w, cx| {
        w.activate_window();
        w.focus(&editor.focus_handle(cx), cx);
    });
    vcx.run_until_parked();
    assert!(available(&mut vcx, &Undo) && available(&mut vcx, &Redo));

    vcx.simulate_input(" two");
    vcx.run_until_parked();
    let text = |vcx: &VisualTestContext| vcx.read(|cx| editor.read(cx).text());
    assert_eq!(text(&vcx), " twoone");

    let os = vcx.update(|_, cx| cx.platform_info().os);
    let undo_ks = Keystroke::parse_with_os("secondary-z", os).unwrap();
    let redo_ks = Keystroke::parse_with_os("secondary-shift-z", os).unwrap();
    vcx.dispatch_keystroke(win.into(), undo_ks);
    vcx.run_until_parked();
    assert_eq!(text(&vcx), "one");
    vcx.dispatch_keystroke(win.into(), redo_ks);
    vcx.run_until_parked();
    assert_eq!(text(&vcx), " twoone");

    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    assert_eq!(text(&vcx), "one");
    vcx.dispatch_action(Redo);
    vcx.run_until_parked();
    assert_eq!(text(&vcx), " twoone");
}

#[gpui::test]
fn archive_undo_and_secondary_webview_undo_stay_isolated(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let (sid_a, sid_b) = win
        .update(&mut vcx, |ws, w, cx| {
            let mut ids: Vec<String> = ws.workspace.sessions.keys().cloned().collect();
            ids.sort();
            let (a, b) = (ids[0].clone(), ids[1].clone());
            ws.handle_sidebar_action(SidebarAction::ArchiveSession(a.clone()), w, cx);
            ws.handle_sidebar_action(SidebarAction::ArchiveSession(b.clone()), w, cx);
            w.focus(&ws.composer_input.focus_handle(cx), cx);
            ws.composer_input.update(cx, |i, cx| {
                i.clear(cx);
                let _ = i.insert_undoable("draft", Some(w), cx);
            });
            (a, b)
        })
        .unwrap();
    vcx.run_until_parked();

    // Focused input undoes text (not archives), even after its undo stack empties.
    press(win, &mut vcx, "secondary-z");
    press(win, &mut vcx, "secondary-z");
    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "");
        assert!(!ws.workspace.sessions.contains_key(&sid_a));
        assert!(!ws.workspace.sessions.contains_key(&sid_b));
    })
    .unwrap();

    // Root focus: keystroke restores exactly one chat; menu action restores the second.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(!available(&mut vcx, &Redo));
    press(win, &mut vcx, "secondary-z");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.sessions.contains_key(&sid_b));
        assert!(!ws.workspace.sessions.contains_key(&sid_a));
    })
    .unwrap();
    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.sessions.contains_key(&sid_a));
    })
    .unwrap();

    // Secondary webview: Edit menu Undo forwards once; keystroke Undo does not duplicate it.
    let rec = win
        .update(&mut vcx, |ws, w, cx| {
            let bh = BrowserHost::recording(Default::default(), Default::default(), None);
            let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
            let handle = cx
                .update_global::<WebViewHostGlobal, _>(|g, _| {
                    g.test_host_mut()
                        .ensure_surface_with(SecondarySurface::Settings, || {
                            Ok((Box::new(rec.clone()), None))
                        })
                })
                .unwrap();
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_active(true));
            ws.secondary.slot_handle = Some(handle);
            ws.shell.active_nav = NavDestination::Settings;
            w.focus(&ws.focus.clone(), cx);
            rec
        })
        .unwrap();
    vcx.run_until_parked();
    let undo_calls = || {
        rec.calls()
            .iter()
            .filter(|c| c.as_str() == "edit_command undo")
            .count()
    };
    press(win, &mut vcx, "secondary-z");
    assert_eq!(undo_calls(), 0);
    vcx.dispatch_action(Undo);
    vcx.run_until_parked();
    assert_eq!(undo_calls(), 1);
}
