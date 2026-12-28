//! Drive Edit and the gateway write path with an in-memory remote document.
use super::*;
use crate::right_panel::{
    self,
    test_gateway::{Gateway, open_window, settle, wait},
};
use gpui::{EntityInputHandler, Modifiers, TestAppContext, VisualTestContext, WindowHandle, point};
use serde_json::json;
use std::sync::Mutex;
use wings_composer::code_editor::{INSET_PX, LINE_PX, gutter_px};
use wings_ui::scale::px;

fn open(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    name: &str,
    text: &str,
) -> (WindowHandle<Ws>, VisualTestContext) {
    let body = Mutex::new(text.to_owned());
    gateway.answer(move |req| {
        let mut text = body.lock().unwrap();
        let answer = match req.path.as_str() {
            "/api/fs/list" => json!({"entries":[]}),
            "/api/fs/git-root" => json!({"root":null}),
            "/api/fs/stat" => json!({"size":text.len(),"stamp":text.len().to_string()}),
            "/api/fs/read-text" => json!({"text":*text}),
            "/api/fs/write-text" => {
                *text = req.body["content"].as_str().unwrap().to_owned();
                json!({"ok":true,"path":req.body["path"],"byteSize":text.len()})
            }
            _ => return None,
        };
        Some((200, answer))
    });
    let (win, mut v) = open_window(cx, gateway, "/virtual");
    win.update(&mut v, |ws, w, cx| {
        let id = ws.workspace.connection_id.clone();
        ws.workspace.sidebar.cloud_connections.insert(id);
        assert!(!is_local(ws));
        right_panel::open(ws, Tool::Files, w, cx);
        w.focus(&focus_handle(ws, cx), cx);
    })
    .unwrap();
    settle(&win, &mut v);
    win.update(&mut v, |ws, _, cx| {
        preview::show(
            ws,
            Entry {
                name: name.into(),
                path: format!("/virtual/{name}"),
                is_dir: false,
            },
            cx,
        )
    })
    .unwrap();
    settle(&win, &mut v);
    v.run_until_parked();
    (win, v)
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    let at = v.debug_bounds(id).expect(id).center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
}

// The production shell has a 352 px minimum. Mount the actual edit pane on
// its own for narrower geometry, including reconfiguration on the same entity.
struct Pane(Entity<Ws>);
impl gpui::Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{ParentElement, Styled, div};
        self.0.update(cx, |ws, cx| {
            let edit = ws
                .browser_pane
                .tools
                .files
                .preview
                .as_ref()
                .and_then(|p| p.edit.as_ref());
            div().size_full().flex().flex_col().children(
                edit.map(|e| {
                    super::super::edit_view::render_editor(e, &wings_ui::Theme::light(), cx)
                }),
            )
        })
    }
}

#[gpui::test]
fn edit_wrap_follows_the_document_not_the_highlighter(cx: &mut TestAppContext) {
    let gateway = Gateway::start();
    let prefix = "a long line 中文 café 🧭   ".repeat(22);
    let text = format!("{prefix}needle\r\nnext");
    let (win, _) = open_window(cx, &gateway, "/virtual");
    let workspace = win.root(cx).unwrap();
    let host = cx.add_window(|_, _| Pane(workspace));
    let mut v = VisualTestContext::from_window(host.into(), cx);
    for (name, language, wrap) in [
        ("page.txt", "", true),
        ("note.MD", "", true),
        ("view.mdx", "", true),
        ("main.rs", "", false),
        ("app.ts", "", false),
        ("alias", "rust", false),
        ("alias", "text", true),
    ] {
        let editor = host
            .update(&mut v, |pane, w, cx| {
                w.activate_window();
                cx.notify();
                pane.0.update(cx, |ws, cx| {
                    preview::show_draft(ws, name.into(), text.as_bytes(), cx);
                    state(ws).files.preview.as_mut().unwrap().draft = false;
                    begin(ws, w, cx);
                    let p = state(ws).files.preview.as_mut().unwrap();
                    let editor = p.edit.as_ref().unwrap().editor.clone();
                    if name == "alias" {
                        let doc = Doc::new(&text).for_preview(name, language);
                        let read = api::Loaded {
                            preview: Ok(Preview::Text {
                                doc,
                                truncated: false,
                            }),
                            stamp: None,
                        };
                        assert!(notice(p, read, cx).is_none());
                        assert_eq!(p.edit.as_ref().unwrap().editor, editor);
                    }
                    editor
                })
            })
            .unwrap();
        let mut points = Vec::new();
        for width in [280., 440., 280.] {
            v.simulate_resize(gpui::size(px(width), px(720.)));
            v.run_until_parked();
            let bounds = v.debug_bounds("code-editor").unwrap();
            assert_eq!(bounds.size.width, px(width));
            let at = prefix.encode_utf16().count();
            let caret = v.update(|w, cx| {
                editor.update(cx, |e, cx| {
                    e.bounds_for_range(at..at, bounds, w, cx).unwrap()
                })
            });
            if wrap {
                assert!(caret.top() > bounds.top() && caret.right() <= bounds.right());
            } else {
                assert_eq!(caret.top(), bounds.top());
                assert!(caret.left() > bounds.right());
            }
            points.push(caret.origin);
        }
        eprintln!("{name} language={language} needle={points:?}");
        assert_eq!(points[0], points[2]);
        assert_eq!(points[0].y > points[1].y, wrap);
        let bounds = v.debug_bounds("code-editor").unwrap();
        v.simulate_click(
            point(
                bounds.left() + px(gutter_px(2) + INSET_PX),
                bounds.top() + px(1.5 * LINE_PX),
            ),
            Modifiers::none(),
        );
        v.simulate_input("X");
        let raw = v.update(|_, cx| editor.read(cx).text());
        if wrap {
            assert!(raw.find('X').unwrap() < prefix.len());
        } else {
            assert!(raw.ends_with("\r\nXnext"));
        }
    }
}

#[gpui::test]
fn edit_undo_cancel_and_save_use_exact_source_bytes(cx: &mut TestAppContext) {
    let gateway = Gateway::start();
    let text = format!(
        "First\r\n\t{}needle  \r\n\tThird \r\n",
        "á文🧭   ".repeat(48)
    );
    let (win, mut v) = open(cx, &gateway, "words.md", &text);
    click(&mut v, "file-preview-mode-source");
    click(&mut v, "file-preview-edit");
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    v.simulate_input("X");
    v.simulate_keystrokes(&format!("{main}-z"));
    v.run_until_parked();
    assert!(v.debug_bounds("file-edit-dirty").is_none());
    click(&mut v, "file-edit-cancel");
    settle(&win, &mut v);
    assert!(gateway.seen("/api/fs/write-text").is_empty());
    assert!(v.debug_bounds("code-editor").is_none());
    v.simulate_keystrokes(&format!("{main}-f"));
    v.simulate_input("needle");
    v.run_until_parked();
    click(&mut v, "file-preview-edit");
    let editor = win
        .update(&mut v, |ws, _, _| {
            let p = state(ws).files.preview.as_ref().unwrap();
            assert_eq!(
                p.find.as_ref().unwrap().found.active_message_index(),
                Some(1)
            );
            p.edit.as_ref().unwrap().editor.clone()
        })
        .unwrap();
    v.simulate_keystrokes("down");
    let bounds = v.debug_bounds("code-editor").unwrap();
    let at = text
        .lines()
        .nth(1)
        .unwrap()
        .split_once("needle")
        .unwrap()
        .0
        .encode_utf16()
        .count();
    let rect = v.update(|w, cx| {
        editor.update(cx, |e, cx| {
            e.bounds_for_range(at..at, bounds, w, cx).unwrap()
        })
    });
    assert!(rect.top() > bounds.top() + px(LINE_PX));
    v.simulate_click(rect.center(), Modifiers::none());
    v.simulate_keystrokes("enter");
    v.simulate_input("水");
    click(&mut v, "file-edit-save");
    wait(&win, &mut v, "remote save", |ws| {
        state(ws).files.preview.as_ref().unwrap().edit.is_none()
    });
    settle(&win, &mut v);
    let writes = gateway.seen("/api/fs/write-text");
    assert_eq!(writes.len(), 1);
    let want = text.replace("needle", "\r\n\t水needle");
    assert_eq!(writes[0].method, "POST");
    assert_eq!(writes[0].body["path"], "/virtual/words.md");
    assert_eq!(writes[0].body["content"], want);
    win.update(&mut v, |ws, _, _| {
        let p = state(ws).files.preview.as_ref().unwrap();
        assert!(p.shows_source());
        let Content::Text { doc, .. } = &p.content else {
            panic!()
        };
        assert_eq!(doc.text(), want);
        assert_eq!(
            p.find.as_ref().unwrap().found.active_message_index(),
            Some(2)
        );
    })
    .unwrap();
}

#[gpui::test]
fn resizing_edit_keeps_the_picked_source_line_at_the_top(cx: &mut TestAppContext) {
    let line = "a long line 中文 café 🧭   ".repeat(12);
    let text = format!("first\r\n{line}\r\n{}", "after\r\n".repeat(60));
    for name in ["notes.md", "app.ts"] {
        let gateway = Gateway::start();
        let (win, mut v) = open(cx, &gateway, name, &text);
        v.simulate_resize(gpui::size(px(1360.), px(761.)));
        let resize = |v: &mut VisualTestContext, width| {
            win.update(v, |ws, _, cx| right_panel::resize(ws, Some(width), cx))
                .unwrap();
            v.run_until_parked();
        };
        resize(&mut v, 352.);
        if name.ends_with(".md") {
            click(&mut v, "file-preview-mode-source");
        }
        click(&mut v, "file-line-number-1");
        click(&mut v, "file-preview-edit");
        for width in [352., 440., 352.] {
            resize(&mut v, width);
            let bounds = v.debug_bounds("code-editor").unwrap();
            assert_eq!(bounds.size.width, px(width));
            win.update(&mut v, |ws, w, cx| {
                let p = state(ws).files.preview.as_ref().unwrap();
                let edit = p.edit.as_ref().unwrap();
                assert!(!edit.dirty);
                edit.editor.update(cx, |e, cx| {
                    let mut actual = None;
                    let current =
                        e.text_for_range(0..line.encode_utf16().count(), &mut actual, w, cx);
                    assert_eq!(current.as_deref(), Some(line.as_str()));
                    let selected = e.selected_text_range(false, w, cx).unwrap();
                    assert_eq!(selected.range, 0..0);
                    let caret = e.bounds_for_range(selected.range, bounds, w, cx).unwrap();
                    assert_eq!(caret.top(), bounds.top(), "{name} at {width}");
                });
            })
            .unwrap();
        }
    }
}
