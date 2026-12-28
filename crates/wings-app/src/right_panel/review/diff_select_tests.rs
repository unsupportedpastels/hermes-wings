use std::sync::Arc;

use gpui::{
    Modifiers, MouseButton, ScrollStrategy, TestAppContext, VisualTestContext, Window, point,
};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::super::panel_sel::{self, LazyLineColors};
use super::super::test_gateway::{Dir, Gateway, open_window, settle};
use super::super::{Tool, focus_handle, open, state};
use super::api::{Change, DiffLine, LineKind};
use super::*;

type Win = gpui::WindowHandle<Ws>;
type Vcx = VisualTestContext;

const MOD: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn press(vcx: &mut Vcx, keys: &str) {
    vcx.simulate_keystrokes(&keys.replace("mod", MOD));
    vcx.run_until_parked();
}

fn clipboard(vcx: &mut Vcx) -> String {
    vcx.read_from_clipboard()
        .and_then(|i| i.text())
        .unwrap_or_default()
}

fn sample_change(path: &str) -> Change {
    Change {
        path: path.into(),
        added: 1,
        removed: 1,
        status: 'M',
        staged: false,
    }
}

fn sample_lines() -> Vec<DiffLine> {
    vec![
        DiffLine {
            kind: LineKind::Hunk,
            number: None,
            text: "@@ -1 +1 @@".into(),
        },
        DiffLine {
            kind: LineKind::Removed,
            number: Some(1),
            text: "fn old() -> u32 { 1 }".into(),
        },
        DiffLine {
            kind: LineKind::Added,
            number: Some(1),
            text: "fn next_val() -> u32 { 42 }".into(),
        },
    ]
}

#[test]
fn lazy_line_colors_tokens_known_languages_once_and_skips_unknown() {
    let rs = LazyLineColors::for_path("src/main.rs");
    assert!(rs.is_colored());
    let dark = rs.spans_for(0, "pub fn answer() -> u32 { 42 }", &Theme::dark());
    let light = rs.spans_for(0, "pub fn answer() -> u32 { 42 }", &Theme::light());
    assert!(!dark.is_empty());
    assert_eq!(dark.len(), light.len());
    assert_ne!(dark[0].1.color, light[0].1.color);
    // Theme flip and repeat read must hit cache without re-tokenizing.
    assert_eq!(rs.colored_count(), 1);
    assert!(rs.spans_for(1, "", &Theme::dark()).is_empty());
    assert_eq!(rs.colored_count(), 1);

    let txt = LazyLineColors::for_path("notes.txt");
    assert!(!txt.is_colored());
    assert!(txt.spans_for(0, "pub fn x() {}", &Theme::dark()).is_empty());
    assert_eq!(txt.colored_count(), 0);
}

#[gpui::test]
fn finding22_20k_diff_only_builds_shapes_and_colors_visible_rows(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("big.rs", "fn a() {}\n");
    dir.commit_all();
    dir.write("big.rs", "fn b() {}\n");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Review, w, cx));
    settle(&win, &mut vcx);

    let mut big = Vec::with_capacity(20_000);
    big.push(DiffLine {
        kind: LineKind::Hunk,
        number: None,
        text: "@@ -1,19999 +1,19999 @@".into(),
    });
    for i in 1..20_000usize {
        big.push(DiffLine {
            kind: if i % 3 == 0 {
                LineKind::Added
            } else {
                LineKind::Context
            },
            number: Some(i as u64),
            text: format!("pub fn item_{i}(value: usize) -> usize {{ let n = {i}; value + n }}"),
        });
    }
    view::DIFF_ROWS_BUILT.with(|c| c.set(0));
    view::DIFF_WIDEST_SCANS.with(|c| c.set(0));
    let w0 = wings_ui::work::so_far();
    act(&win, &mut vcx, |ws, _, cx| {
        state(ws).review.selected =
            Some(Selected::new(sample_change("big.rs"), Some(Arc::new(big))));
        cx.notify();
    });
    vcx.refresh().unwrap();
    let w1 = wings_ui::work::so_far();
    let b1 = view::DIFF_ROWS_BUILT.with(|c| c.replace(0));
    let s1 = view::DIFF_WIDEST_SCANS.with(|c| c.replace(0));
    let c1 = act(&win, &mut vcx, |ws, _, _| {
        ws.browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });

    // Frame 2: redraw without moving must not re-scan widest or re-color cached lines.
    act(&win, &mut vcx, |_, _, cx| cx.notify());
    vcx.refresh().unwrap();
    let w2 = wings_ui::work::so_far();
    let b2 = view::DIFF_ROWS_BUILT.with(|c| c.replace(0));
    let s2 = view::DIFF_WIDEST_SCANS.with(|c| c.replace(0));
    let c2 = act(&win, &mut vcx, |ws, _, _| {
        ws.browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });

    // Theme toggle must reuse cached tokens with zero re-tokenization.
    act(&win, &mut vcx, |ws, _, cx| ws.toggle_theme(cx));
    vcx.refresh().unwrap();
    let c3 = act(&win, &mut vcx, |ws, _, _| {
        ws.browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });

    // Scroll to line 10,000: only newly visible rows are colored.
    act(&win, &mut vcx, |ws, _, cx| {
        ws.browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .unwrap()
            .scroll
            .scroll_to_item(10_000, ScrollStrategy::Top);
        cx.notify();
    });
    vcx.refresh().unwrap();
    let b4 = view::DIFF_ROWS_BUILT.with(|c| c.replace(0));
    let s4 = view::DIFF_WIDEST_SCANS.with(|c| c.replace(0));
    let c4 = act(&win, &mut vcx, |ws, _, _| {
        ws.browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });

    let sh1 = w1.transcript_lines_shaped - w0.transcript_lines_shaped;
    let sh2 = w2.transcript_lines_shaped - w1.transcript_lines_shaped;
    println!(
        "AFTER_20K frame1=(built={b1}, widest_scans={s1}, shaped={sh1}, colored={c1}) frame2=(built={b2}, widest_scans={s2}, shaped={sh2}, colored_delta={}) theme_colored_delta={} scroll10k=(built={b4}, widest_scans={s4}, colored_delta={})",
        c2 - c1,
        c3 - c2,
        c4 - c3
    );
    assert!(b1 > 0 && b1 < 120, "built={b1}");
    assert!(sh1 > 0 && sh1 < 120, "shaped={sh1}");
    assert!(c1 > 0 && c1 < 120, "colored={c1}");
    assert_eq!(s1, 20_000, "widest computed once on load");
    assert_eq!(s2, 0, "widest must not rescan on redraw");
    assert_eq!(c2, c1, "redraw must reuse cached line tokens");
    assert_eq!(c3, c2, "theme flip must reuse cached line tokens");
    assert_eq!(s4, 0, "scroll must not rescan widest");
    assert!(c4 > c3 && c4 - c3 < 120, "scroll colored_delta={}", c4 - c3);
}

#[gpui::test]
fn finding22_select_copy_drag_escape_and_commit_input_guard(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("lib.rs", "fn old() -> u32 { 1 }\n");
    dir.commit_all();
    dir.write("lib.rs", "fn next_val() -> u32 { 42 }\n");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Review, w, cx));
    settle(&win, &mut vcx);

    act(&win, &mut vcx, |ws, w, cx| {
        state(ws).review.selected = Some(Selected::new(
            sample_change("lib.rs"),
            Some(Arc::new(sample_lines())),
        ));
        let focus = focus_handle(ws, cx);
        w.focus(&focus, cx);
        cx.notify();
    });
    vcx.refresh().unwrap();

    // Drag across line 1 -> line 2 and copy with Cmd/Ctrl+C.
    let l1 = vcx.debug_bounds("review-diff-line-1").expect("line 1");
    let l2 = vcx.debug_bounds("review-diff-line-2").expect("line 2");
    vcx.simulate_mouse_down(
        point(l1.origin.x + px(2.0), l1.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(l2.origin.x + px(80.0), l2.center().y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(l2.origin.x + px(80.0), l2.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let drag_copied = act(&win, &mut vcx, |ws, w, cx| {
        assert!(!ws.workspace.transcript.selection.has_selection());
        crate::workspace::selection_glue::try_key(ws, "c", w, cx)
    });
    assert!(drag_copied, "dragged diff selection must copy");
    let dragged = clipboard(&mut vcx);
    assert!(dragged.contains('\n'), "dragged={dragged:?}");
    assert!(dragged.contains("old()"), "dragged={dragged:?}");

    // Escape clears selection first, leaving the diff open.
    press(&mut vcx, "escape");
    act(&win, &mut vcx, |ws, _, _| {
        let sel = ws
            .browser_pane
            .tools
            .review
            .selected
            .as_ref()
            .expect("diff stays open");
        assert!(!sel.selection.has_selection());
    });

    // Cmd/Ctrl+A + Cmd/Ctrl+C copies every diff line.
    let all_ok = act(&win, &mut vcx, |ws, w, cx| {
        let a = crate::workspace::selection_glue::try_key(ws, "a", w, cx);
        let c = crate::workspace::selection_glue::try_key(ws, "c", w, cx);
        (a, c)
    });
    assert_eq!(all_ok, (true, true));
    assert_eq!(
        clipboard(&mut vcx),
        "@@ -1 +1 @@\nfn old() -> u32 { 1 }\nfn next_val() -> u32 { 42 }"
    );

    // Focusing the commit message input keeps Cmd/Ctrl+A and Cmd/Ctrl+C out of the diff.
    act(&win, &mut vcx, |ws, w, cx| {
        ship::set_message(ws, "draft commit", cx);
        ship::focus_input(ws, w, cx);
        assert!(!panel_sel::select_all(ws, w, cx));
        assert!(!panel_sel::copy(ws, w, cx));
    });
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = focus_handle(ws, cx);
        w.focus(&focus, cx);
    });

    // Same-content reload keeps selection; changed-content reload clears it.
    act(&win, &mut vcx, |ws, _, _| {
        let sel = state(ws).review.selected.as_mut().unwrap();
        sel.set_lines(sample_lines());
        assert!(sel.selection.has_selection());
        sel.set_lines(vec![DiffLine {
            kind: LineKind::Added,
            number: Some(1),
            text: "fn replaced() {}".into(),
        }]);
        assert!(!sel.selection.has_selection());
    });

    // Pin 584faaea: Review diff has no data-find-scope="preview", so Cmd+F targets chat find.
    press(&mut vcx, "mod-f");
    act(&win, &mut vcx, |ws, _, _| {
        assert!(ws.workspace.transcript.find.open);
    });
    press(&mut vcx, "escape");

    // Refocus Review and press Escape with no selection -> closes the diff.
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = focus_handle(ws, cx);
        w.focus(&focus, cx);
    });
    press(&mut vcx, "escape");
    act(&win, &mut vcx, |ws, _, _| {
        assert!(ws.browser_pane.tools.review.selected.is_none());
    });
}

#[gpui::test]
fn panel_sel_dismiss_ignores_hidden_or_background_tab_selection(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Review, w, cx);
        let review = &mut state(ws).review;
        review.selected = Some(Selected::new(
            sample_change("lib.rs"),
            Some(Arc::new(sample_lines())),
        ));
        assert!(review.select_all_text().1);
        // Switching to another right-panel tab or collapsing the panel must not eat Escape.
        ws.browser_pane.tools.yield_front();
        assert!(!panel_sel::dismiss(ws));
        assert!(!ws.browser_pane.tools.review.selected_text().is_empty());
        open(ws, Tool::Review, w, cx);
        ws.shell.active_nav = wings_shell::model::NavDestination::Settings;
        assert!(!panel_sel::dismiss(ws));
        ws.shell.active_nav = wings_shell::model::NavDestination::Chats;
        assert!(panel_sel::dismiss(ws));
        assert!(ws.browser_pane.tools.review.selected_text().is_empty());
    });
}
