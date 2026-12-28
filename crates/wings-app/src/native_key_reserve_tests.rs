//! Tests for reserving host shortcuts on embedded `NativeView` surfaces (parity13b #4).
use std::any::TypeId;

use gpui::{AppContext, Focusable, KeyContext, Keystroke, VisualTestContext};
use wings_shell::model::NavDestination;

use super::{
    BROWSER_PANE_CONTEXT, ForwardNativeKey, NATIVE_PAGE_CONTEXT, OpenInBrowser, set_recording,
    set_stored,
};
use crate::bootstrap::{
    CloseWindow, NewWindow, OpenSettings, ToggleCommandPalette, ToggleOverview, ToggleSidebar,
    install_app_menus,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::browser_pane::{hotkey_tests::take_external_opens, open_link};
use crate::{RuntimeOptions, install_test_guards};

fn ctx(names: &[&str]) -> Vec<KeyContext> {
    names
        .iter()
        .map(|n| KeyContext::parse(n).expect("valid key context"))
        .collect()
}

fn first_action_in(spec: &str, contexts: &[&str], cx: &gpui::App) -> Option<TypeId> {
    let ks = Keystroke::parse_with_os(spec, cx.platform_info().os).expect("keystroke");
    let map = cx.key_bindings();
    let stack = ctx(contexts);
    let (hits, _) = map.borrow().bindings_for_input(&[ks], &stack);
    hits.first().map(|b| b.action().as_any().type_id())
}

fn has_global_binding(spec: &str, cx: &gpui::App) -> bool {
    let ks = Keystroke::parse_with_os(spec, cx.platform_info().os).expect("keystroke");
    let map = cx.key_bindings();
    let hits = map.borrow().all_bindings_for_input(&[ks]);
    hits.iter().any(|b| b.predicate().is_none())
}

#[gpui::test]
fn native_view_bindings_scope_to_pages_and_browser_pane_and_clear_on_record(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let fwd = TypeId::of::<ForwardNativeKey>();
    let open_ext = TypeId::of::<OpenInBrowser>();
    let owner = cx.new(|_| ()).entity_id();

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);

        // OpenInBrowser (`⌘⇧O` / `Ctrl+Shift+O`) is bound strictly inside BrowserPane.
        assert_eq!(first_action_in("secondary-shift-o", &[], cx), None);
        assert_eq!(
            first_action_in("secondary-shift-o", &[NATIVE_PAGE_CONTEXT], cx),
            None
        );
        assert_eq!(
            first_action_in("secondary-shift-o", &[BROWSER_PANE_CONTEXT], cx),
            Some(open_ext)
        );
        assert!(!has_global_binding("secondary-shift-o", cx));

        // Works-over-pages chords without menu bindings reserve in both NativePage & BrowserPane.
        for spec in [
            "secondary-w",
            "ctrl-tab",
            "ctrl-shift-tab",
            "ctrl-pagedown",
            "ctrl-pageup",
            "secondary-/",
        ] {
            assert_eq!(first_action_in(spec, &[], cx), None, "root {spec}");
            assert_eq!(
                first_action_in(spec, &[NATIVE_PAGE_CONTEXT], cx),
                Some(fwd),
                "page {spec}"
            );
            assert_eq!(
                first_action_in(spec, &[BROWSER_PANE_CONTEXT], cx),
                Some(fwd),
                "browser {spec}"
            );
            assert!(!has_global_binding(spec, cx), "global {spec}");
        }

        // Chat-panel & status-bar chords reserve only in BrowserPane (not on Secondary pages where
        // `chat_clear(ws)` is false and would silently swallow them).
        for spec in [
            "secondary-shift-t",
            "secondary-shift-s",
            "secondary-alt-t",
            "secondary-g",
            "secondary-shift-l",
            "ctrl-`",
            "secondary-\\",
        ] {
            assert_eq!(first_action_in(spec, &[], cx), None, "root {spec}");
            assert_eq!(
                first_action_in(spec, &[NATIVE_PAGE_CONTEXT], cx),
                None,
                "page {spec}"
            );
            assert_eq!(
                first_action_in(spec, &[BROWSER_PANE_CONTEXT], cx),
                Some(fwd),
                "browser {spec}"
            );
        }

        // Global menu chords keep their single concrete action binding.
        for (spec, expected) in [
            ("secondary-,", TypeId::of::<OpenSettings>()),
            ("secondary-k", TypeId::of::<ToggleCommandPalette>()),
            ("secondary-b", TypeId::of::<ToggleSidebar>()),
            ("secondary-j", TypeId::of::<ToggleOverview>()),
            ("secondary-shift-n", TypeId::of::<NewWindow>()),
        ] {
            assert_eq!(
                first_action_in(spec, &[NATIVE_PAGE_CONTEXT], cx),
                Some(expected),
                "{spec}"
            );
            assert_eq!(
                first_action_in(spec, &[BROWSER_PANE_CONTEXT], cx),
                Some(expected),
                "{spec}"
            );
        }

        // Editing, find, Escape, and shift-only ToggleTheme stay free of ForwardNativeKey/OpenInBrowser.
        for spec in [
            "shift-x",
            "secondary-c",
            "secondary-v",
            "secondary-x",
            "secondary-a",
            "secondary-z",
            "secondary-shift-z",
            "secondary-f",
            "escape",
        ] {
            for scope in [NATIVE_PAGE_CONTEXT, BROWSER_PANE_CONTEXT] {
                let got = first_action_in(spec, &[scope], cx);
                assert!(
                    got != Some(fwd) && got != Some(open_ext),
                    "{spec} in {scope} unexpectedly bound to {got:?}"
                );
            }
        }

        // CloseWindow stays macOS-only (off macOS Ctrl+Shift+W is view.closeTerminal).
        assert_eq!(
            first_action_in("secondary-shift-w", &[], cx) == Some(TypeId::of::<CloseWindow>()),
            cfg!(target_os = "macos")
        );

        // User rebinds: modified chord propagates to NativePage; bare/shift-only does not.
        // (`mod+shift+d` is `composer.dictate` on Linux, so `mod+alt+d` is conflict-free.)
        set_stored(
            Some(r#"{"nav.cron":["mod+m"],"nav.artifacts":["shift+r"],"appearance.toggleMode":["mod+alt+d"]}"#),
            cx,
        );
        assert_eq!(first_action_in("secondary-m", &[NATIVE_PAGE_CONTEXT], cx), Some(fwd));
        assert!(!has_global_binding("secondary-m", cx));
        assert_eq!(first_action_in("shift-r", &[NATIVE_PAGE_CONTEXT], cx), None);
        assert_eq!(
            first_action_in("secondary-alt-d", &[BROWSER_PANE_CONTEXT], cx),
            Some(fwd)
        );
        assert_eq!(
            first_action_in("secondary-alt-d", &[NATIVE_PAGE_CONTEXT], cx),
            None
        );

        // Recording clears every binding so the Settings keybind recorder sees all keys.
        set_recording(owner, true, cx);
        assert_eq!(first_action_in("secondary-w", &[NATIVE_PAGE_CONTEXT], cx), None);
        assert_eq!(
            first_action_in("secondary-shift-o", &[BROWSER_PANE_CONTEXT], cx),
            None
        );
        set_recording(owner, false, cx);
        assert_eq!(first_action_in("secondary-w", &[NATIVE_PAGE_CONTEXT], cx), Some(fwd));
    });
}

#[gpui::test]
fn mounted_browser_pane_shortcuts_dispatch_once_and_respect_context(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let _ = take_external_opens();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        let mut l = LoadedWorkspace::empty(Some("fixture".into()));
        l.create_new_chat(None);
        WingsWorkspace::from_loaded(l, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let url = "https://example.test/reserve-check";
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        open_link(ws, url, Some(w), cx);
        assert!(take_external_opens().is_empty());
    })
    .unwrap();
    let send = |c: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
        c.dispatch_keystroke(win.into(), ks);
        c.run_until_parked();
    };
    send(&mut vcx, "secondary-shift-o");
    assert_eq!(take_external_opens(), vec![url]);
    // Status bar toggles once on `secondary-shift-s` while on Chats.
    let sb0 = win
        .read_with(&vcx, |ws, _| ws.shell.status_bar_open)
        .unwrap();
    send(&mut vcx, "secondary-shift-s");
    assert_ne!(
        win.read_with(&vcx, |ws, _| ws.shell.status_bar_open)
            .unwrap(),
        sb0
    );
    // While on Settings (not native), `secondary-shift-o` must NOT open the browser URL.
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    send(&mut vcx, "secondary-shift-o");
    assert!(take_external_opens().is_empty());
}

#[test]
fn open_in_browser_is_reserved_only_for_browser_pane() {
    let boot = include_str!("bootstrap.rs");
    let (_, after) = boot
        .split_once("pub fn reserve_native_view_actions(view: &NativeView) {")
        .unwrap();
    let (body, _) = after.split_once("\n}").unwrap();
    assert!(!body.contains("OpenInBrowser"));
    let glue = include_str!("keymap_glue.rs");
    assert!(glue.contains("nv.reserve_action::<OpenInBrowser>();"));
}

#[gpui::test]
fn context_scoped_forward_action_falls_through_to_key_down_once(cx: &mut gpui::TestAppContext) {
    use gpui::{
        Context, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render, Window, div,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    struct Host {
        child_focus: FocusHandle,
        hits: Rc<Cell<usize>>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let hits = Rc::clone(&self.hits);
            div()
                .on_key_down(move |_, _, _| hits.set(hits.get() + 1))
                .child(
                    div()
                        .key_context(BROWSER_PANE_CONTEXT)
                        .track_focus(&self.child_focus),
                )
        }
    }

    install_test_guards();
    let hits = Rc::new(Cell::new(0));
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let hits_view = Rc::clone(&hits);
    let win = cx.add_window(|_, cx| Host {
        child_focus: cx.focus_handle(),
        hits: hits_view,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |h, w, cx| {
        w.activate_window();
        w.focus(&h.child_focus, cx);
    })
    .unwrap();
    vcx.refresh().unwrap();
    for spec in [
        "secondary-shift-o",
        "secondary-shift-s",
        "secondary-w",
        "ctrl-tab",
    ] {
        let before = hits.get();
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).unwrap());
        vcx.run_until_parked();
        assert_eq!(
            hits.get(),
            before + 1,
            "{spec} must fall through exactly once"
        );
    }
}
