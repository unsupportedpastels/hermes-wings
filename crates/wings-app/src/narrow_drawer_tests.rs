//! The right sheet in a real compact chat. Drive the controls, not the state reducer.
use super::*;
use gpui::{Bounds, KeyUpEvent, Keystroke, MouseButton, Pixels};
use wings_i18n::generated::strings;

const TRIGGER: &str = "portal-overview-toggle";

fn mounted(cx: &mut TestAppContext, preset: &str) -> (Win, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        fixture_path: Some(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/golden-state.json"
            )
            .into(),
        ),
        state_preset: Some(preset.to_owned()),
        single_instance_enabled: false,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        crate::globals::register_globals(cx, opts.clone(), None);
        crate::bootstrap::install_app_menus(cx);
    });
    let win = cx.open_window(size(px(560.), px(820.)), |w, cx| {
        let mut ws = Ws::new_for_options(opts, w, cx);
        w.activate_window();
        ws.shell.is_macos = false;
        ws.focus_composer(w, cx);
        ws
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.simulate_accessibility_activation();
    v.run_until_parked();
    (win, v)
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    let at = v.debug_bounds(id).expect(id).center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

#[gpui::test]
fn compact_chat_uses_the_whole_stage_below_the_drag_strip(cx: &mut TestAppContext) {
    let (win, mut v) = mounted(cx, "narrow-width-chat");
    let controls = win.read_with(&v, |ws, _| ws.shell.window_controls).unwrap();
    let end = if controls { 6. } else { 0. };
    let (buttons, band) = if controls {
        use wings_shell::window_controls::{WINDOW_CONTROLS_HEIGHT, WINDOW_CONTROLS_WIDTH};
        (WINDOW_CONTROLS_WIDTH, WINDOW_CONTROLS_HEIGHT)
    } else {
        (0., 0.)
    };
    let chat = rect(0., 54., 560. - end, 766.);
    assert_eq!(v.debug_bounds("portal-main-content"), Some(chat));
    assert_eq!(
        v.debug_bounds(TRIGGER),
        Some(rect(492. - end - buttons, 16., 28., 28.))
    );
    assert_eq!(
        v.debug_bounds("compact-nav-toggle"),
        Some(rect(8., 8., 44., 44.))
    );
    click(&mut v, TRIGGER);
    assert_eq!(v.debug_bounds("portal-main-content"), Some(chat));
    assert_eq!(
        v.debug_bounds("side-sheet"),
        Some(rect(180., 0., 380., 820.))
    );
    assert_eq!(
        v.debug_bounds("sheet-scrim"),
        Some(rect(0., 0., 560., 820.))
    );
    assert!(v.debug_bounds("portal-overview").is_some());
    resize(&mut v, 640.);
    assert!(v.debug_bounds("portal-nav-rail").is_some());
    assert_eq!(v.debug_bounds("portal-tab-bar").unwrap().top(), px(7.));
    assert_eq!(
        v.debug_bounds("side-sheet"),
        Some(rect(260., 0., 380., 800.))
    );
    let owner = v.update(|w, cx| w.focused(cx)).unwrap();
    resize(&mut v, 1280.);
    v.update(|w, cx| {
        assert!(!owner.is_rendered(w));
        assert!(w.focused(cx).unwrap().is_rendered(w));
    });
    assert!(v.debug_bounds("side-sheet").is_none());
    assert!(v.debug_bounds("sheet-scrim").is_none());
    assert!(v.debug_bounds("portal-overview-slot").is_some());
    assert_eq!(
        v.debug_bounds("portal-overview-orb").unwrap().top(),
        px(83. + band)
    );
    resize(&mut v, 400.);
    assert!(v.debug_bounds("side-sheet").is_none());
    click(&mut v, TRIGGER);
    assert_eq!(
        v.debug_bounds("side-sheet"),
        Some(rect(60., 0., 340., 800.))
    );
}

#[gpui::test]
fn only_a_tap_on_the_scrim_dismisses_the_sheet(cx: &mut TestAppContext) {
    let (_, mut v) = mounted(cx, "light-mode-full-chat");
    click(&mut v, TRIGGER);
    let start = point(px(42.), px(270.));
    let left = MouseButton::Left;
    let none = Modifiers::none();
    v.simulate_click(point(px(181.), px(720.)), none);
    assert!(v.debug_bounds("side-sheet").is_some());
    v.simulate_mouse_down(start, left, none);
    v.simulate_mouse_move(start + point(px(7.), px(7.)), Some(left), none);
    v.simulate_mouse_move(start, Some(left), none);
    v.simulate_mouse_up(start, left, none);
    assert!(v.debug_bounds("side-sheet").is_some(), "a drag came back");
    v.simulate_mouse_down(start, left, none);
    v.simulate_mouse_move(start + point(px(8.), px(0.)), Some(left), none);
    v.simulate_mouse_up(start + point(px(8.), px(0.)), left, none);
    assert!(v.debug_bounds("side-sheet").is_none());
}

fn focused(v: &mut VisualTestContext) -> Option<String> {
    let json = v.update(|w, _| w.debug_a11y_tree_json()).unwrap();
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let node = &tree["nodes"][tree["gpui_focus"].as_str()?];
    node["aria"]["label"].as_str().map(str::to_owned)
}

#[gpui::test]
fn keyboard_reopens_overview_without_a_recovery_click(cx: &mut TestAppContext) {
    let (win, mut v) = mounted(cx, "transcript-scroll-bottom-pill");
    v.simulate_input("unsent");
    win.update(&mut v, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.), px(-128.)));
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let pos = win
        .read_with(&v, |ws, _| ws.transcript_scroll.offset())
        .unwrap();
    assert!(pos.y < px(0.));
    click(&mut v, TRIGGER);
    let opened = v.update(|w, cx| w.focused(cx)).unwrap();
    assert_eq!(
        focused(&mut v).as_deref(),
        Some(strings::REDESIGN_AGENT_SETTINGS_OVERVIEW)
    );
    assert_ne!(opened, win.read_with(&v, |ws, _| ws.focus.clone()).unwrap());
    v.simulate_keystrokes("escape");
    assert!(v.debug_bounds("side-sheet").is_none());
    assert_eq!(
        focused(&mut v).as_deref(),
        Some(strings::TITLEBAR_SHOW_RIGHT_SIDEBAR)
    );
    v.simulate_keystrokes("enter");
    v.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    assert!(v.debug_bounds("side-sheet").is_some());
    v.simulate_click(point(px(45.), px(770.)), Modifiers::none());
    assert!(v.debug_bounds("side-sheet").is_none());
    assert_ne!(
        focused(&mut v).as_deref(),
        Some(strings::TITLEBAR_SHOW_RIGHT_SIDEBAR)
    );
    v.update(|w, cx| assert!(w.focused(cx).unwrap().is_rendered(w)));
    win.read_with(&v, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "unsent");
        assert_eq!(ws.workspace.composer.text, "unsent");
        assert_eq!(ws.transcript_scroll.offset(), pos);
    })
    .unwrap();
    v.simulate_keystrokes("secondary-f");
    v.simulate_input("filter");
    win.read_with(&v, |ws, cx| {
        assert_eq!(ws.find.input.read(cx).text(), "filter");
        assert_eq!(ws.composer_input.read(cx).text(), "unsent");
    })
    .unwrap();
}

#[gpui::test]
fn an_open_tool_keeps_the_right_sheet_across_a_dismissal(cx: &mut TestAppContext) {
    let (win, mut v) = mounted(cx, "light-mode-full-chat");
    win.update(&mut v, |ws, w, cx| {
        right_panel::preview_draft(ws, "note.txt".into(), b"hello", w, cx);
    })
    .unwrap();
    v.run_until_parked();
    assert!(v.debug_bounds("tool-tab-files").is_some());
    v.simulate_keystrokes("escape");
    assert!(v.debug_bounds("side-sheet").is_none());
    click(&mut v, TRIGGER);
    assert!(v.debug_bounds("files-pane").is_some());
    assert!(v.debug_bounds("portal-overview").is_none());
    assert_ne!(
        focused(&mut v).as_deref(),
        Some(strings::REDESIGN_AGENT_SETTINGS_OVERVIEW)
    );
}
