//! Unit tests for the shared [`super`] menu keyboard state machine.

use super::*;

#[test]
fn step_and_jump_wrap_and_skip_disabled() {
    let disabled = [true, false, true, false, false, true];
    let is_dis = |i: usize| disabled[i];
    assert_eq!(step_in(6, None, true, is_dis), Some(1));
    assert_eq!(step_in(6, None, false, is_dis), Some(4));
    assert_eq!(step_in(6, Some(1), true, is_dis), Some(3));
    assert_eq!(step_in(6, Some(3), true, is_dis), Some(4));
    assert_eq!(step_in(6, Some(4), true, is_dis), Some(1));
    assert_eq!(step_in(6, Some(1), false, is_dis), Some(4));
    assert_eq!(jump_in(6, false, is_dis), Some(1));
    assert_eq!(jump_in(6, true, is_dis), Some(4));
    assert_eq!(step_in(0, None, true, |_| false), None);
    assert_eq!(step_in(2, None, true, |_| true), None);
}

#[test]
fn typeahead_matches_prefix_cycles_repeats_skips_disabled_and_resets() {
    let rows = [
        (false, "Alpha"),
        (true, "Apricot"),
        (false, "Archive"),
        (false, "Branch"),
    ];
    let mut ta = Typeahead::default();
    let t0 = Instant::now();
    let get = |i: usize| (rows[i].0, rows[i].1.to_owned());

    assert_eq!(ta.push('a', 4, None, t0, get), Some(0));
    // Repeating 'a' cycles to next enabled 'A' row (skipping disabled "Apricot").
    assert_eq!(
        ta.push('a', 4, Some(0), t0 + Duration::from_millis(100), get),
        Some(2)
    );
    // Wraps back to "Alpha".
    assert_eq!(
        ta.push('a', 4, Some(2), t0 + Duration::from_millis(200), get),
        Some(0)
    );
    // After 1s reset, typing "ar" jumps straight to "Archive".
    let t1 = t0 + Duration::from_millis(1500);
    assert_eq!(ta.push('a', 4, None, t1, get), Some(0));
    assert_eq!(
        ta.push('r', 4, Some(0), t1 + Duration::from_millis(50), get),
        Some(2)
    );
    // Case-insensitive match on 'B'.
    let t2 = t1 + Duration::from_millis(1500);
    assert_eq!(ta.push('B', 4, Some(2), t2, get), Some(3));
}

#[test]
fn interpret_key_covers_arrows_home_end_enter_space_and_submenus() {
    let noop: NavCallback = Rc::new(|_, _| {});
    let mut lvl = MenuLevel {
        id: "m",
        frame: 1,
        is_submenu: true,
        cursor: None,
        scroll_pending: false,
        typeahead: Typeahead::default(),
        scroll: None,
        on_close_sub: Some(Rc::clone(&noop)),
        items: vec![
            NavEntry {
                label: "Copy".into(),
                disabled: false,
                on_activate: Some(Rc::clone(&noop)),
                on_open_sub: None,
            },
            NavEntry {
                label: "Disabled".into(),
                disabled: true,
                on_activate: None,
                on_open_sub: None,
            },
            NavEntry {
                label: "Appearance".into(),
                disabled: false,
                on_activate: Some(Rc::clone(&noop)),
                on_open_sub: Some(Rc::clone(&noop)),
            },
        ],
    };
    let none = Modifiers::default();
    let now = Instant::now();
    assert_eq!(
        interpret_key("down", None, none, false, &mut lvl, now),
        NavOutcome::Moved(0)
    );
    lvl.cursor = Some(0);
    assert_eq!(
        interpret_key("enter", None, none, false, &mut lvl, now),
        NavOutcome::Activate(0)
    );
    assert_eq!(
        interpret_key("space", None, none, false, &mut lvl, now),
        NavOutcome::Activate(0)
    );
    // Held Enter/Space must not double-activate.
    assert_eq!(
        interpret_key("enter", None, none, true, &mut lvl, now),
        NavOutcome::Consumed
    );
    // Right on non-submenu row consumes without firing.
    assert_eq!(
        interpret_key("right", None, none, false, &mut lvl, now),
        NavOutcome::Consumed
    );
    assert_eq!(
        interpret_key("end", None, none, false, &mut lvl, now),
        NavOutcome::Moved(2)
    );
    lvl.cursor = Some(2);
    assert_eq!(
        interpret_key("right", None, none, false, &mut lvl, now),
        NavOutcome::OpenSubmenu(2)
    );
    assert_eq!(
        interpret_key("enter", None, none, false, &mut lvl, now),
        NavOutcome::OpenSubmenu(2)
    );
    assert_eq!(
        interpret_key("left", None, none, false, &mut lvl, now),
        NavOutcome::CloseSubmenu
    );
    assert_eq!(
        interpret_key("home", None, none, false, &mut lvl, now),
        NavOutcome::Moved(0)
    );
}

#[gpui::test]
fn closed_windows_are_removed_from_registry(cx: &mut gpui::TestAppContext) {
    struct Blank;
    impl gpui::Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
        }
    }
    let main = cx.add_window(|_, _| Blank);
    let _ = main.update(cx, |_, w, cx| begin_frame(w, cx));
    for _ in 0..15 {
        let win = cx.add_window(|_, _| Blank);
        let _ = win.update(cx, |_, w, cx| {
            begin_frame(w, cx);
            register_scroll("test-menu", ScrollHandle::new(), w, cx);
            w.remove_window();
        });
        cx.run_until_parked();
    }
    let count = cx.read(|cx| cx.try_global::<Registry>().map_or(0, |r| r.0.len()));
    assert_eq!(
        count, 1,
        "only the live main window should remain in menu_nav Registry"
    );
}
