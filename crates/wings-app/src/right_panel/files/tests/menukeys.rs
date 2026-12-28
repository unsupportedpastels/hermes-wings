use gpui::{Keystroke, Modifiers, MouseButton, TestAppContext};
use wings_composer::model::ComposerMenu;

use super::super::super::focus_handle;
use super::*;

fn dispatch(win: &Win, vcx: &mut Vcx, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
    vcx.dispatch_keystroke((*win).into(), ks);
    vcx.run_until_parked();
}

#[gpui::test]
fn menukeys_p06_files_menu_blocks_tree_keys_and_restores_focus(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "alpha");
    dir.write("b.txt", "beta");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    let a = dir.path("a.txt");
    let b = dir.path("b.txt");

    let tree_focus = act(&win, &mut vcx, |ws, w, cx| {
        state(ws).files.selected = Some(a.clone());
        let focus = focus_handle(ws, cx);
        w.focus(&focus, cx);
        cx.notify();
        focus
    });

    // Right-click a.txt while the tree has focus; Down + Enter must never move
    // selection to b.txt or start inline-renaming another file behind the menu.
    let at = vcx.debug_bounds("file-row-a.txt").expect("a.txt").center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("file-menu").is_some(), "menu opened");

    dispatch(&win, &mut vcx, "down");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(state(ws).files.renaming.is_none());
        assert!(state(ws).files.has_menu());
    });
    // Row 0 is "Reveal" (unimplemented in GPUI's TestPlatform) and row 1 is "Add to chat";
    // step to row 2 ("Copy path") and confirm Enter activates the menu instead of renaming behind it.
    dispatch(&win, &mut vcx, "down");
    dispatch(&win, &mut vcx, "down");
    assert_eq!(
        vcx.update(|w, cx| wings_ui::menu_nav::active_label("file-menu", w, cx))
            .as_deref(),
        Some(s::FILE_MENU_COPY_PATH)
    );
    dispatch(&win, &mut vcx, "enter");
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(
            state(ws).files.renaming.is_none(),
            "Enter while file-menu is open must not rename behind it"
        );
        assert!(state(ws).files.preview.is_none());
        assert!(!state(ws).files.has_menu());
        cx.notify();
    });
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(a.as_str())
    );

    // Reopen, confirm F2/Space also do not act on the tree, then Escape closes
    // only the menu and returns focus to the Files tree.
    act(&win, &mut vcx, |ws, w, cx| {
        w.focus(&tree_focus, cx);
        let row = entry(ws, "a.txt");
        menu::open(ws, row, at, cx);
    });
    dispatch(&win, &mut vcx, "f2");
    dispatch(&win, &mut vcx, "space");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(state(ws).files.renaming.is_none());
        assert!(state(ws).files.preview.is_none());
        assert!(state(ws).files.has_menu());
    });
    dispatch(&win, &mut vcx, "escape");
    act(&win, &mut vcx, |ws, w, _| {
        assert!(!state(ws).files.has_menu(), "Escape closes file-menu");
        assert!(state(ws).files.renaming.is_none());
        assert!(tree_focus.is_focused(w), "focus returns to Files tree");
    });

    // Same-frame (no notify between menu::open and keystroke) must also stay blocked.
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&tree_focus, cx);
        let row = entry(ws, "a.txt");
        state(ws).files.selected = Some(a.clone());
        state(ws).files.menu = None;
        menu::open(ws, row, at, cx);
    })
    .expect("open same-frame");
    let os = vcx.update(|_, cx| cx.platform_info().os);
    for spec in ["down", "f2", "c", "enter"] {
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).expect(spec));
    }
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(state(ws).files.renaming.is_none());
        state(ws).files.dismiss_menus();
    });
    vcx.run_until_parked();

    // Another workspace menu (composer effort) must also block keys from hitting the tree.
    act(&win, &mut vcx, |ws, w, cx| {
        w.focus(&tree_focus, cx);
        ws.workspace.composer.open_menu = ComposerMenu::Effort;
        cx.notify();
    });
    dispatch(&win, &mut vcx, "down");
    dispatch(&win, &mut vcx, "f2");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(state(ws).files.renaming.is_none());
    });
    dispatch(&win, &mut vcx, "escape");
    act(&win, &mut vcx, |ws, w, _| {
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(tree_focus.is_focused(w));
    });

    // Direct keys::handle while a file menu is open must not fall through.
    act(&win, &mut vcx, |ws, w, cx| {
        let row = entry(ws, "a.txt");
        menu::open(ws, row, at, cx);
        key(ws, "down", w, cx);
        key(ws, "enter", w, cx);
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(state(ws).files.renaming.is_none());
        key(ws, "escape", w, cx);
        assert!(!state(ws).files.has_menu());
    });

    // Negative control: with no menu open, Down moves selection to b.txt.
    dispatch(&win, &mut vcx, "down");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(b.as_str()));
    });
}

pub(super) fn click_at(vcx: &mut Vcx, position: gpui::Point<gpui::Pixels>, click_count: usize) {
    vcx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count,
        first_mouse: false,
    });
    vcx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count,
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn menukeys_p05_files_single_click_selects_and_double_click_previews(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.txt", "hello world");
    dir.write("other.txt", "second");
    dir.write("sub/in.txt", "nested");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    let notes = dir.path("notes.txt");
    let other = dir.path("other.txt");
    let sub = dir.path("sub");

    let tree_focus = act(&win, &mut vcx, |ws, _, cx| focus_handle(ws, cx));

    // Single-clicking a file selects it and focuses the tree without opening preview.
    let at = vcx
        .debug_bounds("file-row-notes.txt")
        .expect("notes")
        .center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, w, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(notes.as_str()));
        assert!(
            state(ws).files.preview.is_none(),
            "single click on a file must not open preview"
        );
        assert!(tree_focus.is_focused(w), "single click focuses the tree");
    });

    // Clicking another file updates selection without opening preview.
    let at_other = vcx
        .debug_bounds("file-row-other.txt")
        .expect("other")
        .center();
    vcx.simulate_click(at_other, Modifiers::none());
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).files.selected.as_deref(), Some(other.as_str()));
        assert!(state(ws).files.preview.is_none());
    });

    // Shift-click attaches the file without opening preview.
    vcx.simulate_click(at, Modifiers::shift());
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, _, cx| {
        assert!(state(ws).files.preview.is_none());
        assert!(ws.composer_input.read(cx).text().contains("notes.txt"));
        ws.composer_input.update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    });

    // Single-clicking a folder selects and toggles it open, then closed.
    let at_sub = vcx.debug_bounds("file-row-sub").expect("sub").center();
    vcx.simulate_click(at_sub, Modifiers::none());
    wait(&win, &mut vcx, "folder expanded", |ws| {
        state(ws).files.open.contains(&sub) && state(ws).files.names().iter().any(|n| n == "in.txt")
    });
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .preview
        .is_none()));
    vcx.simulate_click(at_sub, Modifiers::none());
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, _, _| {
        assert!(!state(ws).files.open.contains(&sub));
    });

    // Select notes.txt again and test keyboard: F2, Enter (can_rename), Space (preview),
    // and Enter when !can_rename (preview).
    let at = vcx
        .debug_bounds("file-row-notes.txt")
        .expect("notes")
        .center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();

    dispatch(&win, &mut vcx, "f2");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .renaming
        .is_some()));
    dispatch(&win, &mut vcx, "escape");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .renaming
        .is_none()));

    dispatch(&win, &mut vcx, "enter");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .renaming
        .is_some()));
    dispatch(&win, &mut vcx, "escape");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .renaming
        .is_none()));

    dispatch(&win, &mut vcx, "space");
    act(&win, &mut vcx, |ws, _, _| {
        let shown = state(ws)
            .files
            .preview
            .as_ref()
            .expect("Space opens preview");
        assert_eq!(shown.entry.path, notes);
    });
    dispatch(&win, &mut vcx, "escape");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .preview
        .is_none()));

    act(&win, &mut vcx, |ws, w, cx| {
        state(ws).files.can_rename = false;
        w.focus(&tree_focus, cx);
        cx.notify();
    });
    dispatch(&win, &mut vcx, "enter");
    act(&win, &mut vcx, |ws, _, cx| {
        let shown = state(ws)
            .files
            .preview
            .as_ref()
            .expect("Enter opens preview when !can_rename");
        assert_eq!(shown.entry.path, notes);
        state(ws).files.can_rename = true;
        preview::close(ws, cx);
    });
    vcx.run_until_parked();

    // Dragging a file to composer attaches it without opening preview.
    let from = vcx
        .debug_bounds("file-row-notes.txt")
        .expect("notes")
        .center();
    let to = vcx
        .debug_bounds("portal-composer")
        .expect("composer")
        .center();
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        from + gpui::point(gpui::px(9.0), gpui::px(9.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    act(&win, &mut vcx, |ws, _, cx| {
        assert!(state(ws).files.preview.is_none());
        assert!(ws.composer_input.read(cx).text().contains("notes.txt"));
    });

    // Double-clicking a file opens its preview.
    let at = vcx
        .debug_bounds("file-row-notes.txt")
        .expect("notes")
        .center();
    click_at(&mut vcx, at, 1);
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .preview
        .is_none()));
    click_at(&mut vcx, at, 2);
    act(&win, &mut vcx, |ws, _, _| {
        let shown = state(ws)
            .files
            .preview
            .as_ref()
            .expect("double click opens preview");
        assert_eq!(shown.entry.path, notes);
    });
}

#[gpui::test]
fn menukeys_p11_files_menu_keyboard_nav(cx: &mut TestAppContext) {
    use wings_ui::menu_nav;
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "alpha");
    dir.write("b.txt", "beta");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    let a = dir.path("a.txt");
    let tree_focus = act(&win, &mut vcx, |ws, _, cx| focus_handle(ws, cx));

    let at = vcx.debug_bounds("file-row-a.txt").expect("a.txt").center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("file-menu").is_some());

    let cursor = |vcx: &mut Vcx| vcx.update(|w, cx| menu_nav::active_cursor("file-menu", w, cx));
    let label = |vcx: &mut Vcx| vcx.update(|w, cx| menu_nav::active_label("file-menu", w, cx));

    dispatch(&win, &mut vcx, "down");
    assert_eq!(cursor(&mut vcx), Some(0));
    dispatch(&win, &mut vcx, "up");
    let last = cursor(&mut vcx).expect("wrapped to last item");
    assert!(last >= 3, "expected multiple rows, got {last}");
    dispatch(&win, &mut vcx, "home");
    assert_eq!(cursor(&mut vcx), Some(0));
    dispatch(&win, &mut vcx, "end");
    assert_eq!(cursor(&mut vcx), Some(last));

    // Live update (notify/redraw) must keep file-menu open and preserve cursor.
    act(&win, &mut vcx, |_, _, cx| cx.notify());
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws).files.has_menu()));
    assert_eq!(cursor(&mut vcx), Some(last));

    // Typeahead "c" jumps to "Copy path" and Enter activates it.
    dispatch(&win, &mut vcx, "c");
    assert_eq!(label(&mut vcx).as_deref(), Some(s::FILE_MENU_COPY_PATH));
    dispatch(&win, &mut vcx, "enter");
    assert!(!act(&win, &mut vcx, |ws, _, _| state(ws).files.has_menu()));
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(a.as_str())
    );

    // Reopen, jump to Rename via typeahead ("ren"), activate with Space -> rename input focused.
    act(&win, &mut vcx, |ws, w, cx| {
        w.focus(&tree_focus, cx);
        let row = entry(ws, "a.txt");
        menu::open(ws, row, at, cx);
    });
    dispatch(&win, &mut vcx, "r");
    dispatch(&win, &mut vcx, "e");
    dispatch(&win, &mut vcx, "n");
    assert_eq!(label(&mut vcx).as_deref(), Some(s::FILE_MENU_RENAME));
    dispatch(&win, &mut vcx, "space");
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(!state(ws).files.has_menu());
        let ren = state(ws).files.renaming.as_ref().expect("renaming started");
        assert!(
            ren.input.focus_handle(cx).is_focused(w),
            "rename input keeps focus"
        );
    });
    dispatch(&win, &mut vcx, "escape");

    // Reopen, press Down, then Escape closes only the menu and restores tree focus.
    act(&win, &mut vcx, |ws, w, cx| {
        w.focus(&tree_focus, cx);
        let row = entry(ws, "a.txt");
        menu::open(ws, row, at, cx);
    });
    dispatch(&win, &mut vcx, "down");
    dispatch(&win, &mut vcx, "escape");
    act(&win, &mut vcx, |ws, w, _| {
        assert!(!state(ws).files.has_menu());
        assert_eq!(state(ws).files.selected.as_deref(), Some(a.as_str()));
        assert!(tree_focus.is_focused(w));
    });
}
