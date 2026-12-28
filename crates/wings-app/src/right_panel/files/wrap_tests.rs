//! Mounted source geometry. The shell clamps the tool width to 352 px, so the
//! sub-minimum case mounts the same preview directly, without the shell sash.
use super::*;
use crate::right_panel::{
    self, Tool,
    test_gateway::{Dir, Gateway, open_window, settle},
};
use gpui::{Context, Entity, Render, TestAppContext, VisualTestContext};
use gpui::{Modifiers, MouseButton, Window, WindowHandle, point, size};

struct Pane {
    workspace: Entity<Ws>,
    width: f32,
    theme: Theme,
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace.update(cx, |ws, cx| {
            let shown = ws.browser_pane.tools.files.preview.as_ref().unwrap();
            div()
                .w(px(self.width))
                .h(px(720.))
                .child(render(ws, shown, &self.theme, cx))
        })
    }
}

fn fixture() -> String {
    format!(
        "First line.\n{}needle\nThird line.\n",
        "a long line 中文 café 🧭   ".repeat(22)
    )
}

#[gpui::test]
fn prose_reflows_but_code_keeps_horizontal_scroll(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, _) = open_window(cx, &gateway, &dir.str());
    let workspace = win.root(cx).unwrap();
    let body = fixture();
    win.update(cx, |ws, _, cx| {
        show_draft(ws, "page.txt".into(), body.as_bytes(), cx)
    })
    .unwrap();
    let host = cx.add_window(|_, _| Pane {
        workspace,
        width: 280.,
        theme: Theme::light(),
    });
    let mut v = VisualTestContext::from_window(host.into(), cx);
    for (name, theme, wrap) in [
        ("page.txt", Theme::light(), true),
        ("memo.MD", Theme::dark(), true),
        ("view.mdx", Theme::light(), true),
        ("index.ts", Theme::dark(), false),
        ("main.rs", Theme::light(), false),
    ] {
        win.update(&mut v, |ws, _, cx| {
            show_draft(ws, name.into(), body.as_bytes(), cx);
            state(ws).files.preview.as_mut().unwrap().mode = Some(Mode::Source);
        })
        .unwrap();
        let mut heights = Vec::new();
        for width in [280., 440., 280.] {
            host.update(&mut v, |pane, _, cx| {
                pane.width = width;
                pane.theme = theme;
                cx.notify();
            })
            .unwrap();
            v.run_until_parked();
            let viewport = v.debug_bounds("file-preview-text").unwrap();
            let row = v.debug_bounds("file-line-1").unwrap();
            let gutter = v.debug_bounds("file-line-number-1").unwrap();
            let next = v.debug_bounds("file-line-number-2").unwrap();
            assert_eq!(viewport.size.width, px(width));
            assert_eq!(gutter.size.height, px(20.));
            assert_eq!(row.top(), gutter.top());
            assert_eq!(row.bottom(), next.top());
            eprintln!("{name} width={width} viewport={viewport:?} row={row:?}");
            heights.push(row.size.height);
            if wrap {
                let mounted = win
                    .update(&mut v, |ws, _, _| {
                        state(ws).files.preview.as_ref().unwrap().scroll.mounted()
                    })
                    .unwrap();
                assert_eq!(
                    mounted.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
                    [0, 1, 2, 3]
                );
                let text = &mounted[1].1;
                assert_eq!(
                    text.wrapped_text().replace('\n', ""),
                    body.lines().nth(1).unwrap()
                );
                assert_eq!(text.bounds().size.height, row.size.height);
                assert!(text.bounds().right() <= viewport.right());
                assert!(row.right() <= viewport.right());
            } else {
                assert!(row.size.width > viewport.size.width);
            }
        }
        eprintln!("{name} dark={} heights={heights:?}", theme.is_dark());
        assert_eq!(heights[0], heights[2]);
        if wrap {
            assert!(heights[0] > heights[1] && heights[1] > px(20.));
        } else {
            assert_eq!(heights, [px(20.); 3]);
        }
    }
}

fn file(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    dir: &Dir,
    name: &str,
    text: &str,
) -> (WindowHandle<Ws>, VisualTestContext) {
    dir.write(name, text);
    let (win, mut v) = open_window(cx, gateway, &dir.str());
    win.update(&mut v, |ws, window, cx| {
        window.resize(size(px(1600.), px(900.)));
        right_panel::open(ws, Tool::Files, window, cx);
        let focus = right_panel::focus_handle(ws, cx);
        window.focus(&focus, cx);
    })
    .unwrap();
    settle(&win, &mut v);
    win.update(&mut v, |ws, _, cx| {
        show(
            ws,
            Entry {
                name: name.into(),
                path: dir.path(name),
                is_dir: false,
            },
            cx,
        );
    })
    .unwrap();
    settle(&win, &mut v);
    v.run_until_parked();
    (win, v)
}

fn press(v: &mut VisualTestContext, keys: &str) {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    v.simulate_keystrokes(&keys.replace("mod", main));
    v.run_until_parked();
}

#[gpui::test]
fn jump_to_an_offscreen_match_within_a_long_paragraph(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let prefix = "ordinary line\r\n".repeat(50_000);
    let long = "有 café\tand   spaces ".repeat(350);
    let text = format!("{prefix}{long}needle\n{prefix}");
    let (win, mut v) = file(cx, &gateway, &dir, "notes.txt", &text);
    assert!(v.debug_bounds("file-line-50000").is_none());
    for _ in 0..3 {
        let mounted = win
            .update(&mut v, |ws, _, _| {
                state(ws).files.preview.as_ref().unwrap().scroll.mounted()
            })
            .unwrap();
        let count = mounted.len();
        let view = v.debug_bounds("file-preview-text").unwrap();
        let budget = (view.size.height / px(20.)).ceil() as usize + 1;
        assert!((1..=budget).contains(&count), "{count} rows vs {budget}");
        assert!(mounted.iter().all(|(line, _)| *line < count));
        win.update(&mut v, |_, _, cx| cx.notify()).unwrap();
        v.run_until_parked();
    }
    press(&mut v, "mod-f");
    v.simulate_input("needle");
    v.run_until_parked();
    win.update(&mut v, |ws, _, _| {
        let shown = state(ws).files.preview.as_ref().unwrap();
        let found = &shown.find.as_ref().unwrap().found;
        eprintln!(
            "bytes={} hit={:?}",
            text.len(),
            found.active_message_index()
        );
        assert_eq!(found.active_message_index(), Some(50_000));
        assert_eq!(found.matches[0].byte_start, long.len());
    })
    .unwrap();

    for width in [352., 440., 352.] {
        win.update(&mut v, |ws, _, cx| right_panel::resize(ws, Some(width), cx))
            .unwrap();
        v.run_until_parked();
        let viewport = v.debug_bounds("file-preview-text").unwrap();
        let row = v.debug_bounds("file-line-50000").expect("target mounted");
        assert!(row.size.height > px(20.));
        win.update(&mut v, |ws, window, _| {
            let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
            let back = theme.token_color(
                "ui-selection-background",
                wings_tokens::generated::colors::UI_SELECTION_BACKGROUND,
            );
            let rect = viewport.scale(window.scale_factor());
            let marker = window
                .painted_quads()
                .into_iter()
                .find(|q| q.background == back.into() && q.bounds.intersects(&rect))
                .expect("the actual match is painted in the viewport");
            eprintln!("viewport={viewport:?} marker={:?}", marker.bounds);
            assert!(marker.bounds.top() >= rect.top() && marker.bounds.bottom() <= rect.bottom());
        })
        .unwrap();
    }
    press(&mut v, "escape down");
    win.update(&mut v, |ws, _, _| {
        let shown = state(ws).files.preview.as_ref().unwrap();
        assert_eq!(shown.pick.unwrap().first(), 50_000);
    })
    .unwrap();
    press(&mut v, "end");
    assert!(v.debug_bounds("file-line-number-100001").is_some());
    press(&mut v, "home");
    assert!(v.debug_bounds("file-line-number-0").is_some());
}

fn click(v: &mut VisualTestContext, id: &'static str, modifiers: Modifiers) {
    let at = v.debug_bounds(id).expect(id).center();
    v.simulate_click(at, modifiers);
    v.run_until_parked();
}

fn copied(win: &WindowHandle<Ws>, v: &mut VisualTestContext) -> String {
    win.update(v, |ws, w, cx| {
        assert!(crate::workspace::selection_glue::try_key(ws, "c", w, cx));
    })
    .unwrap();
    v.read_from_clipboard().unwrap().text().unwrap()
}

#[gpui::test]
fn wrapped_gutter_copy_drag_and_edit_use_original_lines(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = fixture()
        .replace('\n', "\r\n")
        .replace("needle", "\tneedle   ");
    let (win, mut v) = file(cx, &gateway, &dir, "a.md", &text);
    let none = Modifiers::default();
    assert!(v.debug_bounds("file-preview-markdown").is_some());
    click(&mut v, "file-preview-mode-source", none);
    assert!(v.debug_bounds("file-line-number-1").is_some());
    press(&mut v, "mod-f");
    v.simulate_input("needle");
    v.run_until_parked();
    win.update(&mut v, |ws, _, _| {
        let preview = state(ws).files.preview.as_ref().unwrap();
        assert_eq!(
            preview.find.as_ref().unwrap().found.active_message_index(),
            Some(1)
        );
    })
    .unwrap();
    press(&mut v, "escape");
    click(&mut v, "file-line-number-1", none);
    click(&mut v, "file-line-number-2", Modifiers::shift());
    let expected = text
        .strip_prefix("First line.\r\n")
        .unwrap()
        .strip_suffix("\r\n")
        .unwrap();
    assert_eq!(copied(&win, &mut v), expected);
    let from = v.debug_bounds("file-line-number-1").unwrap().center();
    let to = v.debug_bounds("portal-composer").unwrap().center();
    v.simulate_mouse_down(from, MouseButton::Left, none);
    v.simulate_mouse_move(from + point(px(-9.), px(9.)), MouseButton::Left, none);
    v.simulate_mouse_move(to, MouseButton::Left, none);
    v.simulate_mouse_up(to, MouseButton::Left, none);
    v.run_until_parked();
    win.update(&mut v, |ws, _, cx| {
        let draft = ws.composer_input.read(cx).text();
        eprintln!("attached={draft:?}");
        assert_eq!(draft.trim(), "@line:a.md:2-3");
    })
    .unwrap();
    click(&mut v, "file-preview-edit", none);
    let editor_text = |v: &mut VisualTestContext| {
        win.update(v, |ws, _, cx| {
            let preview = state(ws).files.preview.as_ref().unwrap();
            assert!(preview.pick.is_none());
            preview.edit.as_ref().unwrap().editor.read(cx).text()
        })
        .unwrap()
    };
    assert_eq!(editor_text(&mut v), text);
    v.simulate_input("X");
    assert_eq!(editor_text(&mut v), text.replacen("a long", "Xa long", 1));
    press(&mut v, "mod-z");
    assert_eq!(editor_text(&mut v), text);
    click(&mut v, "file-edit-cancel", none);
    settle(&win, &mut v);
    win.update(&mut v, |ws, _, _| {
        let preview = state(ws).files.preview.as_ref().unwrap();
        assert!(preview.shows_source() && preview.pick.is_none());
        let Content::Text { doc, .. } = &preview.content else {
            panic!()
        };
        assert_eq!(doc.text(), text);
    })
    .unwrap();
}

#[gpui::test]
fn text_drag_across_wraps_copies_source_not_display(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let raw = format!(
        "before\r\n\t{}\t  \r\n  after  \r\nnext",
        "á文🧭 ".repeat(35)
    );
    let (win, mut v) = file(cx, &gateway, &dir, "memo.txt", &raw);
    let gutter = v.debug_bounds("file-line-number-1").unwrap();
    let next = v.debug_bounds("file-line-number-2").unwrap();
    let view = v.debug_bounds("file-preview-text").unwrap();
    assert!(next.top() > gutter.bottom());
    let a = point(gutter.right() + px(10.), gutter.center().y);
    let b = point(view.right() - px(5.), next.center().y);
    for (from, to) in [(a, b), (b, a)] {
        v.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        v.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        v.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        v.run_until_parked();
        assert_eq!(
            copied(&win, &mut v),
            raw.strip_prefix("before\r\n")
                .unwrap()
                .strip_suffix("\r\nnext")
                .unwrap()
        );
    }
    win.update(&mut v, |ws, w, cx| {
        assert!(super::super::find::select_all(ws, w, cx));
    })
    .unwrap();
    assert_eq!(copied(&win, &mut v), raw);
}

#[test]
fn grammar_does_not_depend_on_the_coloring_budget() {
    for name in [
        "notes.txt",
        "README",
        "p.MARKDOWN",
        "page.mdx",
        "unknown.ext",
    ] {
        assert!(Doc::new("words").colored(name).wraps(), "{name}");
    }
    let large = "a".repeat(1_050_000);
    for name in [
        "main.RS",
        "a.TS",
        "view.tsx",
        "worker.go",
        "Makefile",
        "Dockerfile",
    ] {
        let doc = Doc::new(&large).for_preview(name, "text");
        assert!(!doc.is_colored() && !doc.wraps(), "{name}");
    }
    for language in ["", "text", "markdown", "mdx", "rust", "typescript", "csv"] {
        let doc = Doc::new("words").for_preview("alias", language);
        assert_eq!(
            doc.wraps(),
            matches!(language, "" | "text" | "markdown" | "mdx")
        );
    }
    assert!(
        Doc::new("words")
            .for_preview("memo.md", "typescript")
            .wraps()
    );
}
#[gpui::test]
fn wheel_then_edit_starts_on_the_visible_logical_line(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = format!("first\n{}\n{}", "z".repeat(600), "tail\n".repeat(200));
    let (win, mut v) = file(cx, &gateway, &dir, "scroll.txt", &text);
    let viewport = v.debug_bounds("file-preview-text").unwrap();
    let before = v.debug_bounds("file-line-1").unwrap();
    assert!(before.size.height > px(100.));
    v.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-85.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    v.run_until_parked();
    for _ in 0..2 {
        let row = v.debug_bounds("file-line-1").unwrap();
        assert_eq!(before.top() - row.top(), px(85.));
        win.update(&mut v, |_, _, cx| cx.notify()).unwrap();
        v.run_until_parked();
    }
    press(&mut v, "e");
    v.simulate_input("X");
    win.update(&mut v, |ws, _, cx| {
        let shown = state(ws).files.preview.as_ref().unwrap();
        let editor = shown.edit.as_ref().unwrap().editor.read(cx);
        assert_eq!(editor.text(), text.replacen("first\n", "first\nX", 1));
    })
    .unwrap();
}

#[test]
fn read_language_fills_in_an_alias_without_overriding_a_known_name() {
    let gateway = Gateway::start();
    gateway.answer(|r| {
        (r.path == "/api/fs/read-text")
            .then(|| (200, serde_json::json!({"language":"rust","text":"word"})))
    });
    for (path, wrap) in [("alias", false), ("words.md", true)] {
        let Preview::Text { doc, .. } = api::read_text(&gateway.target(), path, false).unwrap()
        else {
            panic!("not text")
        };
        assert_eq!(doc.wraps(), wrap);
    }
}
