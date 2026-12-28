use gpui::{Modifiers, MouseButton, Pixels, Point, point, px};

use super::*;

/// Opens a window that previews `text` as `src/a b.rs`.
pub(super) fn preview_window(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    dir: &Dir,
    text: &str,
) -> (Win, Vcx) {
    dir.write("src/a b.rs", text);
    let (win, mut vcx) = files_window(cx, gateway, dir);
    let path = dir.path("src/a b.rs");
    act(&win, &mut vcx, |ws, w, cx| {
        let name = "a b.rs".to_owned();
        let is_dir = false;
        open_preview(ws, Entry { name, path, is_dir }, cx);
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
    });
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    (win, vcx)
}

fn number(vcx: &mut Vcx, line: usize) -> Point<Pixels> {
    let selector: &'static str = Box::leak(format!("file-line-number-{line}").into_boxed_str());
    vcx.debug_bounds(selector).expect(selector).center()
}

fn picked(win: &Win, vcx: &mut Vcx) -> Option<(usize, usize)> {
    act(win, vcx, |ws, _, _| {
        let pick = state(ws).files.preview.as_ref().expect("preview").pick;
        pick.map(|p| (p.first() + 1, p.last() + 1))
    })
}

fn draft(win: &Win, vcx: &mut Vcx) -> String {
    act(win, vcx, |ws, _, cx| {
        ws.composer_input.read(cx).text().trim().to_owned()
    })
}

#[gpui::test]
fn lines_are_picked_with_the_mouse_and_dragged_to_the_message(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, "1\n2\n3\n4\n5\n6\n");
    let click = |vcx: &mut Vcx, line, shift| {
        let at = number(vcx, line);
        let m = if shift {
            Modifiers::shift()
        } else {
            Modifiers::default()
        };
        vcx.simulate_click(at, m);
    };
    click(&mut vcx, 1, false);
    assert_eq!(picked(&win, &mut vcx), Some((2, 2)));
    click(&mut vcx, 1, false);
    assert_eq!(picked(&win, &mut vcx), None, "a second click lets go");
    click(&mut vcx, 3, false);
    click(&mut vcx, 1, true);
    assert_eq!(picked(&win, &mut vcx), Some((2, 4)));

    // Dragging one of them takes all; dragging another line takes just that one.
    let to = vcx
        .debug_bounds("portal-composer")
        .expect("composer")
        .center();
    for (line, want) in [(2, "2-4"), (4, "5")] {
        let from = number(&mut vcx, line);
        let none = Modifiers::default();
        vcx.simulate_mouse_down(from, MouseButton::Left, none);
        vcx.simulate_mouse_move(from + point(px(-9.0), px(9.0)), MouseButton::Left, none);
        vcx.simulate_mouse_move(to, MouseButton::Left, none);
        vcx.simulate_mouse_up(to, MouseButton::Left, none);
        vcx.run_until_parked();
        let text = draft(&win, &mut vcx);
        assert!(
            text.ends_with(&format!("@line:`src/a b.rs:{want}`")),
            "{text}"
        );
    }
}

#[gpui::test]
fn lines_are_picked_and_added_with_the_keyboard(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, "1\n2\n3\n4\n");
    vcx.simulate_keystrokes("down down shift-down shift-down");
    assert_eq!(picked(&win, &mut vcx), Some((2, 4)));
    vcx.simulate_keystrokes("shift-up");
    assert_eq!(
        picked(&win, &mut vcx),
        Some((2, 3)),
        "the pick shrinks again"
    );
    let add = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    vcx.simulate_keystrokes(add);
    assert_eq!(draft(&win, &mut vcx), "@line:`src/a b.rs:2-3`");
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
    });
    // Escape first lets the lines go, then closes the file.
    vcx.simulate_keystrokes("escape");
    assert_eq!(picked(&win, &mut vcx), None);
    vcx.simulate_keystrokes("escape");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .preview
        .is_none()));
}

#[gpui::test]
fn a_pick_beyond_the_end_of_a_changed_file_is_dropped(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, "1\n2\n3\n");
    vcx.simulate_keystrokes("end");
    // The empty line after the last break counts, as on Desktop.
    assert_eq!(picked(&win, &mut vcx), Some((4, 4)));
    dir.write("src/a b.rs", "only one line now");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    settle(&win, &mut vcx);
    assert_eq!(picked(&win, &mut vcx), None);
}
