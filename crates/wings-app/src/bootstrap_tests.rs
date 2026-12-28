use std::any::TypeId;

use gpui::{Focusable, Keystroke, VisualTestContext};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

#[gpui::test]
fn secondary_p_binds_and_toggles_command_palette(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let pal_bindings: Vec<&str> = keymap
            .bindings_for_action(&ToggleCommandPalette)
            .map(|b| {
                assert_eq!(b.keystrokes().len(), 1);
                b.keystrokes()[0].key()
            })
            .collect();
        // `p` precedes `k` so both reserve ToggleCommandPalette while `k` remains
        // the displayed menu key equivalent (last binding wins display precedence).
        assert_eq!(pal_bindings, vec!["p", "k"]);

        for spec in ["secondary-p", "secondary-k"] {
            let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
            let hits = keymap.all_bindings_for_input(&[ks]);
            assert_eq!(hits.len(), 1, "{spec} should have one binding");
            assert_eq!(
                hits[0].action().as_any().type_id(),
                TypeId::of::<ToggleCommandPalette>(),
                "{spec} should resolve to ToggleCommandPalette"
            );
        }
        for spec in ["secondary-shift-p", "secondary-alt-p"] {
            let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
            assert!(
                keymap.all_bindings_for_input(&[ks]).is_empty(),
                "{spec} must not bind globally"
            );
        }
    });

    let win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws.toggle_settings(w, cx);
    })
    .expect("activate settings window");
    vcx.run_until_parked();

    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let open = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| ws.shell.command_palette_open)
            .expect("read palette state")
    };
    assert!(!open(&vcx));
    send(&mut vcx, "secondary-p");
    assert!(open(&vcx));
    send(&mut vcx, "secondary-p");
    assert!(!open(&vcx));
    send(&mut vcx, "secondary-p");
    assert!(open(&vcx));
    send(&mut vcx, "secondary-k");
    assert!(!open(&vcx));
}

struct TempWebappTree(std::path::PathBuf);

impl TempWebappTree {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "wings-boot-webapp-{label}-{}-{ns}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("mkdir temp webapp tree");
        Self(root)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempWebappTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_webapp_bundle(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).expect("mkdir dist-webapp");
    std::fs::write(dir.join("index.html"), b"<!doctype html>").expect("write index.html");
}

#[test]
fn resolve_webapp_dir_prefers_explicit_over_bundle_and_sibling() {
    install_test_guards();
    let tree = TempWebappTree::new("explicit");
    let exe_dir = tree.path().join("Contents").join("MacOS");
    let bundled = tree
        .path()
        .join("Contents")
        .join("Resources")
        .join("dist-webapp");
    let sibling = exe_dir.join("dist-webapp");
    let explicit = tree.path().join("custom-webapp");
    let explicit_empty = tree.path().join("empty-explicit");
    let missing = tree.path().join("does-not-exist");
    write_webapp_bundle(&bundled);
    write_webapp_bundle(&sibling);
    write_webapp_bundle(&explicit);
    std::fs::create_dir_all(&explicit_empty).expect("mkdir empty explicit");

    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(Some(&explicit), Some(&exe_dir)),
        Some(explicit.clone())
    );
    assert_eq!(resolve_webapp_dir(Some(&explicit)), Some(explicit));
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(Some(&explicit_empty), Some(&exe_dir)),
        Some(explicit_empty)
    );
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(Some(&missing), Some(&exe_dir)),
        None
    );
}

#[test]
fn resolve_webapp_dir_prefers_bundle_over_sibling_and_falls_back_to_sibling() {
    install_test_guards();
    let tree = TempWebappTree::new("precedence");
    let exe_dir = tree.path().join("Contents").join("MacOS");
    let bundled = tree
        .path()
        .join("Contents")
        .join("Resources")
        .join("dist-webapp");
    let sibling = exe_dir.join("dist-webapp");
    write_webapp_bundle(&bundled);
    write_webapp_bundle(&sibling);

    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        Some(bundled.clone())
    );

    // Bundle dir without index.html does not shadow a valid sibling dir.
    std::fs::remove_file(bundled.join("index.html")).expect("rm bundle index.html");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        Some(sibling.clone())
    );

    // Sibling resolves when bundle dir is absent (Windows/portable layout).
    std::fs::remove_dir_all(&bundled).expect("rm bundle dir");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        Some(sibling)
    );
}

#[test]
fn resolve_webapp_dir_skips_incomplete_sibling_and_returns_none_when_absent() {
    install_test_guards();
    let tree = TempWebappTree::new("missing");
    let exe_dir = tree.path().join("wings-win");
    let sibling = exe_dir.join("dist-webapp");
    std::fs::create_dir_all(&sibling).expect("mkdir empty sibling");

    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        None
    );

    // A directory named index.html is not a file and must be skipped.
    std::fs::create_dir(sibling.join("index.html")).expect("mkdir index.html");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        None
    );

    std::fs::remove_dir_all(&sibling).expect("rm sibling");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        None
    );
    assert_eq!(bootstrap_paths::resolve_webapp_dir_in(None, None), None);
}

#[cfg(unix)]
#[test]
fn resolve_webapp_dir_rejects_symlinked_dir_and_index() {
    use std::os::unix::fs::symlink;

    install_test_guards();
    let tree = TempWebappTree::new("symlinks");
    let exe_dir = tree.path().join("Contents").join("MacOS");
    let bundled = tree
        .path()
        .join("Contents")
        .join("Resources")
        .join("dist-webapp");
    let sibling = exe_dir.join("dist-webapp");
    let external = tree.path().join("external-webapp");
    write_webapp_bundle(&external);
    write_webapp_bundle(&sibling);
    std::fs::create_dir_all(&bundled).expect("mkdir bundled");

    // Symlinked bundled index.html is skipped and falls back to the real sibling.
    symlink(external.join("index.html"), bundled.join("index.html")).expect("symlink bundle index");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        Some(sibling.clone())
    );

    // Symlinked sibling index.html returns None.
    std::fs::remove_dir_all(&bundled).expect("rm bundled");
    std::fs::remove_file(sibling.join("index.html")).expect("rm sibling index");
    symlink(external.join("index.html"), sibling.join("index.html"))
        .expect("symlink sibling index");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        None
    );

    // Symlinked sibling dist-webapp directory pointing to a valid dir returns None.
    std::fs::remove_dir_all(&sibling).expect("rm sibling");
    symlink(&external, &sibling).expect("symlink sibling dir");
    assert_eq!(
        bootstrap_paths::resolve_webapp_dir_in(None, Some(&exe_dir)),
        None
    );
}

#[gpui::test]
fn aligned_menu_shortcut_chords_and_action_dispatches(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        assert_eq!(keymap.bindings_for_action(&ToggleTheme).count(), 0);
        assert_eq!(keymap.bindings_for_action(&CycleSkin).count(), 0);
        for spec in [
            "secondary-shift-t",
            "secondary-shift-s",
            "shift-x",
            "secondary-shift-o",
            "secondary-shift-j",
            "secondary-alt-j",
        ] {
            let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
            let hits = keymap.all_bindings_for_input(&[ks]);
            assert!(hits.iter().all(|b| b.predicate().is_some()), "{spec}");
            if matches!(spec, "shift-x" | "secondary-shift-j" | "secondary-alt-j") {
                assert!(hits.is_empty(), "{spec}");
            }
        }

        let ov_keys: Vec<&str> = keymap
            .bindings_for_action(&ToggleOverview)
            .map(|b| {
                assert_eq!(b.keystrokes().len(), 1);
                b.keystrokes()[0].key()
            })
            .collect();
        assert_eq!(ov_keys, vec!["j"]);
        let ov_ks = Keystroke::parse_with_os("secondary-j", os).expect("valid keystroke");
        let ov_hits = keymap.all_bindings_for_input(&[ov_ks]);
        assert_eq!(ov_hits.len(), 1);
        assert_eq!(
            ov_hits[0].action().as_any().type_id(),
            TypeId::of::<ToggleOverview>()
        );

        #[cfg(target_os = "macos")]
        {
            let close_keys: Vec<&str> = keymap
                .bindings_for_action(&CloseWindow)
                .map(|b| {
                    assert_eq!(b.keystrokes().len(), 1);
                    b.keystrokes()[0].key()
                })
                .collect();
            assert_eq!(close_keys, vec!["w"]);
            for spec in ["secondary-shift-w", "cmd-shift-w"] {
                let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
                let hits = keymap.all_bindings_for_input(&[ks]);
                assert_eq!(hits.len(), 1, "{spec} should bind CloseWindow on macOS");
                assert_eq!(
                    hits[0].action().as_any().type_id(),
                    TypeId::of::<CloseWindow>()
                );
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(keymap.bindings_for_action(&CloseWindow).count(), 0);
            for spec in ["secondary-shift-w", "ctrl-shift-w"] {
                let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
                assert!(
                    keymap.all_bindings_for_input(&[ks]).is_empty(),
                    "{spec} must stay unbound off macOS for view.closeTerminal"
                );
            }
        }
        drop(keymap);

        let menus = cx.get_menus().expect("test platform stores menus");
        let has_item = |menu: usize, title: &str| {
            menus[menu].items.iter().any(|item| {
                matches!(item, gpui::OwnedMenuItem::Action { name, .. } if name.as_str() == title)
            })
        };
        assert!(has_item(1, "Close Window"));
        assert!(has_item(3, "Toggle Overview"));
    });

    let win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("activate window");
    vcx.run_until_parked();

    let (ov0, dark0, skin0) = win
        .read_with(&vcx, |ws, _| {
            (ws.shell.overview_open, ws.theme.is_dark(), ws.skin.clone())
        })
        .expect("read initial state");
    let send_j = |vcx: &mut VisualTestContext| {
        let ks = Keystroke::parse_with_os("secondary-j", os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    send_j(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.overview_open)
            .expect("overview"),
        !ov0
    );
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
    })
    .expect("focus composer");
    vcx.run_until_parked();
    send_j(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.overview_open)
            .expect("overview"),
        ov0
    );
    assert!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().is_empty())
            .expect("composer untouched")
    );

    win.update(&mut vcx, |ws, _, _| ws.shell.command_palette_open = true)
        .expect("open palette");
    send_j(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.overview_open)
            .expect("overview blocked"),
        ov0
    );
    win.update(&mut vcx, |ws, _, _| ws.shell.command_palette_open = false)
        .expect("close palette");

    vcx.dispatch_action(ToggleTheme);
    vcx.dispatch_action(CycleSkin);
    vcx.run_until_parked();
    let (dark1, skin1) = win
        .read_with(&vcx, |ws, _| (ws.theme.is_dark(), ws.skin.clone()))
        .expect("read theme/skin");
    assert_eq!(dark1, !dark0);
    assert_ne!(skin1, skin0);

    vcx.dispatch_action(CloseWindow);
    vcx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn native_view_reservations_and_macos_close_window_gate() {
    install_test_guards();
    let src = include_str!("bootstrap.rs");
    let (_, after_reserve) = src
        .split_once("pub fn reserve_native_view_actions(view: &NativeView) {")
        .unwrap();
    let (reserve_body, _) = after_reserve.split_once("\n}").unwrap();
    let reserved: Vec<&str> = reserve_body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .collect();
    assert_eq!(
        reserved,
        vec![
            "view.reserve_action::<OpenSettings>();",
            "view.reserve_action::<NewChat>();",
            "view.reserve_action::<NewTab>();",
            "view.reserve_action::<NewWindow>();",
            "view.reserve_action::<ToggleCommandPalette>();",
            "view.reserve_action::<ToggleSidebar>();",
            "view.reserve_action::<ToggleOverview>();",
            "view.reserve_action::<ZoomReset>();",
            "view.reserve_action::<ZoomIn>();",
            "view.reserve_action::<ZoomOut>();",
            "view.reserve_action::<Quit>();",
            "view.reserve_action::<Hide>();",
            "view.reserve_action::<Minimize>();",
            "view.reserve_action::<crate::keymap_glue::ForwardNativeKey>();",
            "#[cfg(target_os = \"macos\")]",
            "view.reserve_action::<crate::menu_bar::HideOthers>();",
            "#[cfg(target_os = \"macos\")]",
            "view.reserve_action::<crate::menu_bar::ToggleFullScreen>();",
            "#[cfg(target_os = \"macos\")]",
            "view.reserve_action::<CloseWindow>();",
        ]
    );

    let (_, after_bindings) = src
        .split_once("let bindings: Vec<KeyBinding> = [")
        .expect("bindings array present");
    let (bindings_body, _) = after_bindings
        .split_once("\n    ]")
        .expect("bindings array closing bracket");
    let binding_lines: Vec<&str> = bindings_body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .collect();
    let close_idx = binding_lines
        .iter()
        .position(|&l| l == "bind_secondary(cx, \"shift-w\", CloseWindow),")
        .expect("CloseWindow binding present");
    assert_eq!(
        binding_lines.get(close_idx.wrapping_sub(1)).copied(),
        Some("#[cfg(target_os = \"macos\")]")
    );
}

#[test]
fn resolve_default_fixture_falls_back_to_exe_dir_and_preserves_order() {
    install_test_guards();
    let tree = TempWebappTree::new("fixture-fallback");
    let contents = tree.path().join("Contents");
    let exe_dir = contents.join("MacOS");
    let bundled = contents.join("Resources").join("golden-state.json");
    let local = tree
        .path()
        .join("cwd")
        .join("fixtures")
        .join("golden-state.json");
    let sibling = exe_dir.join("fixtures").join("golden-state.json");

    assert_eq!(resolve_default_fixture_path_from(None, local.clone()), None);
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        None
    );

    // Falls back to <exe_dir>/fixtures/golden-state.json when bundled and local are absent.
    std::fs::create_dir_all(sibling.parent().expect("sibling parent")).expect("mkdir sibling");
    std::fs::write(&sibling, "{}").expect("write sibling");
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        Some(sibling.clone())
    );

    // Local ./fixtures/golden-state.json still takes precedence over <exe_dir>.
    std::fs::create_dir_all(local.parent().expect("local parent")).expect("mkdir local");
    std::fs::write(&local, "{}").expect("write local");
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        Some(local.clone())
    );
    assert_eq!(
        resolve_default_fixture_path_from(None, local.clone()),
        Some(local.clone())
    );

    // Bundled <exe_dir>/../Resources/golden-state.json still takes precedence over both.
    std::fs::create_dir_all(bundled.parent().expect("bundled parent")).expect("mkdir bundled");
    std::fs::write(&bundled, "{}").expect("write bundled");
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        Some(bundled.clone())
    );

    // Removing bundled and local returns the sibling fallback again.
    std::fs::remove_file(&bundled).expect("rm bundled");
    std::fs::remove_file(&local).expect("rm local");
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        Some(sibling.clone())
    );

    // Non-regular sibling (directory) is ignored.
    std::fs::remove_file(&sibling).expect("rm sibling");
    std::fs::create_dir(&sibling).expect("mkdir sibling as dir");
    assert_eq!(
        resolve_default_fixture_path_from(Some(&exe_dir), local.clone()),
        None
    );
    std::fs::remove_dir(&sibling).expect("rm sibling dir");

    // Symlinked sibling fixture is rejected matching bundled/local checks.
    #[cfg(unix)]
    {
        let target = tree.path().join("outside.json");
        std::fs::write(&target, "{}").expect("write target");
        std::os::unix::fs::symlink(&target, &sibling).expect("symlink sibling");
        assert_eq!(
            resolve_default_fixture_path_from(Some(&exe_dir), local),
            None
        );
    }
}

#[gpui::test]
fn install_app_menus_registers_expected_menus_and_os_actions(cx: &mut gpui::TestAppContext) {
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    b! {
        install_test_guards();
        let runtime = crate::runtime::RuntimeHandle::start();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), Some(runtime));
            install_app_menus(cx);
            let menus = cx.get_menus().expect("test platform stores menus");
            let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
            assert_eq!(names, ["Hermes Wings", "File", "Edit", "View", "Window", "Help"]);
            let titles = |idx: usize| -> Vec<&str> { menus[idx].items.iter().map(|item| match item { gpui::OwnedMenuItem::Action { name, .. } => name.as_str(), gpui::OwnedMenuItem::Separator => "---", gpui::OwnedMenuItem::SystemMenu(m) => m.name.as_ref(), _ => "?" }).collect() };
            let (t0, t1) = (["About Hermes Wings", "Check for Updates…", "---", "Settings…", "---", "Services", "---", "Hide Hermes Wings", "Hide Others", "Show All", "---", "Quit Hermes Wings"], ["New Chat", "New Tab", "New Window", "Open Folder…", "---", "Reopen Closed Tab", "Close", "Close Window"]);
            let (t2, t3, t4) = (["Undo", "Redo", "---", "Cut", "Copy", "Paste", "Paste and Match Style", "Delete", "Select All"], ["Command Palette…", "Toggle Sidebar", "Toggle Overview", "---", "Reload", "---", "Actual Size", "Zoom In", "Zoom Out", "---", "Toggle Full Screen"], ["Minimize", "Zoom", "Bring All to Front", "---", "Previous Tab", "Next Tab"]);
            assert!(titles(0) == t0 && titles(1) == t1 && titles(2) == t2 && titles(3) == t3 && titles(4) == t4 && titles(5) == ["Check for Updates…"]);
            let edit_os: Vec<(&str, Option<gpui::OsAction>)> = menus[2].items.iter().filter_map(|i| match i {
                gpui::OwnedMenuItem::Action { name, os_action: Some(os), .. } => Some((name.as_str(), Some(*os))),
                _ => None,
            }).collect();
            let want_os = [("Undo", gpui::OsAction::Undo), ("Redo", gpui::OsAction::Redo), ("Cut", gpui::OsAction::Cut), ("Copy", gpui::OsAction::Copy), ("Paste", gpui::OsAction::Paste), ("Select All", gpui::OsAction::SelectAll)];
            assert!(edit_os.iter().copied().eq(want_os.map(|(n, o)| (n, Some(o)))));
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let bound: &[&dyn Action] = &[
                &Quit, &Minimize,
                #[cfg(target_os = "macos")]
                &Hide,
                #[cfg(target_os = "macos")]
                &CloseWindow,
                &OpenSettings, &NewChat, &NewTab, &NewWindow, &ToggleSidebar, &ToggleOverview, &ZoomOut, &ZoomReset, &Undo, &Redo, &Cut, &Copy, &Paste, &SelectAll,
            ];
            for &action in bound { assert_eq!(keymap.bindings_for_action(action).count(), 1); }
            assert_eq!(keymap.bindings_for_action(&ZoomIn).count(), 2);
            for a in [&ReopenClosedTab as &dyn Action, &NextTab, &PreviousTab] { assert_eq!(keymap.bindings_for_action(a).count(), 0); }
            drop(keymap);
            let opts = window_options(cx);
            let title = opts.titlebar.as_ref().and_then(|t| t.title.as_deref());
            assert!(title == Some("Hermes Wings") && opts.focus && opts.show && opts.is_movable);
            assert_eq!(opts.app_owns_titlebar_drag, cfg!(target_os = "macos"));
            assert!(opts.inactive_frame_interval.is_none() && opts.low_power_frame_interval.is_some());
            assert!(opts.thermal_frame_interval.is_some() && opts.window_min_size == Some(size(px(400.0), px(620.0))));
            cx.dispatch_action(&Quit);
            assert!(cx.global::<crate::RuntimeGlobal>().handle().is_none());
        });
        let win = cx.add_window(|_, cx| {
            let mut l = LoadedWorkspace::empty(None);
            l.create_new_chat(None);
            WingsWorkspace::from_loaded(l, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
        });
        let (a, b_id) = win.update(cx, |ws, w, cx| {
            w.activate_window();
            w.focus(&ws.focus.clone(), cx);
            ws.shell.open_tab(wings_shell::model::TabItem::new("tab-a", "Alpha")); ws.shell.open_tab(wings_shell::model::TabItem::new("tab-b", "Beta"));
            assert_eq!(ws.shell.tabs.len(), 2);
            (ws.shell.tabs[0].id.clone(), ws.shell.tabs[1].id.clone())
        }).expect("init tabs");
        let act = |cx: &mut gpui::TestAppContext| win.read_with(cx, |ws, _| ws.shell.active_tab().unwrap().id.clone()).unwrap();
        let cur0 = act(cx);
        cx.update(|cx| cx.dispatch_action(&NextTab)); cx.run_until_parked();
        assert_eq!(act(cx), if cur0 == a { b_id } else { a });
        cx.update(|cx| cx.dispatch_action(&PreviousTab)); cx.run_until_parked();
        assert_eq!(act(cx), cur0);
        win.update(cx, |ws, w, cx| ws.handle_shell_action(wings_shell::model::ShellAction::CloseTab(cur0), w, cx)).unwrap();
        assert_eq!(win.read_with(cx, |ws, _| ws.shell.tabs.len()).unwrap(), 1);
        cx.update(|cx| cx.dispatch_action(&ReopenClosedTab)); cx.run_until_parked();
        assert!(win.read_with(cx, |ws, _| ws.shell.tabs.len() == 2 && ws.shell.closed_tabs.is_empty()).unwrap());
    }
}

#[gpui::test]
fn open_main_window_keeps_gateway_focus_when_disconnected(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        open_main_window(cx);
    });
    cx.run_until_parked();
    let win = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .find_map(|w| w.downcast::<WingsWorkspace>())
            .expect("main window opened")
    });
    win.read_with(cx, |ws, cx| {
        assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
        let _ = ws.gateway_input.focus_handle(cx);
    })
    .expect("read workspace");
    win.update(cx, |ws, window, cx| {
        assert!(ws.first_run.is_open());
        assert_eq!(window.focused(cx).as_ref(), Some(&ws.first_run.focus));
        assert_ne!(window.focused(cx).as_ref(), Some(&ws.focus));
    })
    .expect("check focus");
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    cx.add_window(|window, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), window, cx);
        let fr = ws.first_run.focus.clone();
        assert_eq!(window.focused(cx).as_ref(), Some(&fr));
        apply_initial_window_focus(&ws, window, cx);
        assert_eq!(window.focused(cx).as_ref(), Some(&fr));
        ws.first_run.open = false;
        let gw = ws.gateway_input.focus_handle(cx);
        window.focus(&gw, cx);
        apply_initial_window_focus(&ws, window, cx);
        assert_eq!(window.focused(cx).as_ref(), Some(&gw));
        ws
    });
    let fixture_opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("sidebar-default-dark".into()),
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, fixture_opts, None);
        open_main_window(cx);
    });
    cx.run_until_parked();
    let fixture_win = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<WingsWorkspace>())
            .next_back()
            .expect("fixture window opened")
    });
    fixture_win
        .update(cx, |ws, window, cx| {
            assert!(!ws.workspace.composer.focused);
            assert_eq!(window.focused(cx).as_ref(), Some(&ws.focus));
        })
        .expect("check fixture focus");
    let _: fn(&NativeView) = reserve_native_view_actions;
}

#[test]
fn resolve_default_fixture_rejects_symlinks_and_dirs() {
    install_test_guards();
    let tree = TempWebappTree::new("fx-reject");
    let (contents, fixtures) = (tree.path().join("Contents"), tree.path().join("fixtures"));
    let (exe_dir, res) = (contents.join("MacOS"), contents.join("Resources"));
    std::fs::create_dir_all(&res).unwrap();
    std::fs::create_dir_all(&fixtures).unwrap();
    let target = tree.path().join("real.json");
    std::fs::write(&target, "{}").unwrap();
    let (bundled, local) = (
        res.join("golden-state.json"),
        fixtures.join("golden-state.json"),
    );
    let pick = |p: &Path| resolve_default_fixture_path_from(Some(&exe_dir), p.to_path_buf());
    assert_eq!(pick(&local), None);
    let bad = |p: &Path, t| !is_regular_file(&PathBuf::from(format!("{}{t}", p.display())));
    assert!(!is_regular_file(&res) && !is_regular_file(&target.with_file_name("missing.json")));
    assert!(bad(&target, "/") && bad(&target, "/."));
    std::fs::write(&local, "{}").unwrap();
    assert_eq!(pick(&local), Some(local.clone()));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, &bundled).unwrap();
        assert_eq!(pick(&local), Some(local.clone()));
        assert!(bad(&bundled, "/") && bad(&bundled, "/."));
        let via = tree.path().join("via");
        std::os::unix::fs::symlink(&fixtures, &via).unwrap();
        assert!(is_regular_file(&via.join("golden-state.json")));
        let local_link = tree.path().join("local-link.json");
        std::os::unix::fs::symlink(&target, &local_link).unwrap();
        assert_eq!(pick(&local_link), None);
        std::fs::remove_file(&bundled).unwrap();
    }
    std::fs::write(&bundled, "{}").unwrap();
    assert_eq!(pick(&local), Some(bundled));
}

#[gpui::test]
fn new_window_shortcut_and_open_session_in_new_window(cx: &mut gpui::TestAppContext) {
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::Client;
    use wings_sidebar::model::SidebarAction;
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        let km = cx.key_bindings();
        let km = km.borrow();
        let ks = Keystroke::parse_with_os("secondary-shift-n", cx.platform_info().os).unwrap();
        let hits = km.all_bindings_for_input(&[ks]);
        assert!(
            hits.len() == 1 && hits[0].action().as_any().type_id() == TypeId::of::<NewWindow>()
        );
        cx.platform_info().os
    });
    let open_def = |ws: &mut WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>| {
        open_session_from_workspace(ws, id.into(), "default".into(), cx)
    };
    let mut base = LoadedWorkspace::empty(None);
    let (a, b_id) = (base.create_new_chat(None), base.create_new_chat(None));
    base.select_session(Some(&a), None);
    let w1 = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    w1.update(cx, |ws, w, cx| {
        assert!(!open_def(ws, "   ", cx));
        ws.workspace.sidebar.filter.menu_open = true;
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewWindow(b_id.clone()), w, cx);
        let toast = ws.shell.toasts.last().map(|t| t.title.as_str());
        assert!(!ws.workspace.sidebar.filter.menu_open && toast == Some("Opened in new window"));
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some(a.as_str()));
    })
    .unwrap();
    cx.run_until_parked();
    let ws_wins = |cx: &App| -> Vec<_> {
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<WingsWorkspace>())
            .collect()
    };
    let wins = cx.update(|cx| ws_wins(cx));
    assert_eq!(wins.len(), 2);
    let active2 = wins[1].read_with(cx, |ws, _| ws.workspace.active_session_id.clone());
    assert_eq!(active2.unwrap().as_deref(), Some(b_id.as_str()));
    let mut vcx = VisualTestContext::from_window(w1.into(), cx);
    let ks = Keystroke::parse_with_os("secondary-shift-n", os).unwrap();
    vcx.dispatch_keystroke(w1.into(), ks);
    vcx.run_until_parked();
    drop(vcx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 3);
    // Live mode attaches to existing online ProtocolClientGlobal without redialing.
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(cli)));
    w1.update(cx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        assert!(!open_def(ws, "s-live", cx));
        ws.connection_mode = ConnectionMode::Connected;
        assert!(open_def(ws, "s-live", cx));
    })
    .unwrap();
    cx.run_until_parked();
    let disconnected = std::iter::from_fn(|| rx.try_recv().ok())
        .any(|c| matches!(c, wings_protocol::api::Command::Disconnect));
    assert!(cx.update(|cx| cx.windows().len()) == 4 && !disconnected);
}
