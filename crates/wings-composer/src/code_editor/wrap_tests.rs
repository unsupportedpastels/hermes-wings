use gpui::{Entity, EntityInputHandler, Modifiers, TestAppContext, VisualTestContext};

use super::*;

fn open(cx: &mut TestAppContext, text: &str) -> (Entity<CodeEditor>, VisualTestContext) {
    let window = cx.add_window(|w, cx| CodeEditor::new(text, Theme::light(), w, cx));
    let editor = window.root(cx).unwrap();
    let mut v = VisualTestContext::from_window(window.into(), cx);
    v.update(|w, cx| {
        w.activate_window();
        w.focus(&editor.read(cx).focus.clone(), cx);
    });
    v.run_until_parked();
    (editor, v)
}

fn resize(v: &mut VisualTestContext, width: f32, height: f32) {
    v.simulate_resize(size(px(width), px(height)));
    v.run_until_parked();
    assert_eq!(
        v.debug_bounds("code-editor").unwrap().size,
        size(px(width), px(height))
    );
}

#[gpui::test]
fn resizing_reflows_the_caret_and_moves_by_visual_rows(cx: &mut TestAppContext) {
    let prefix = "a long line 中文 café 🧭   ".repeat(22);
    let text = format!("First line.\n{prefix}needle\nThird line.\n");
    let (editor, mut v) = open(cx, &text);
    v.update(|_, cx| {
        editor.update(cx, |e, cx| {
            e.buffer.place((1, prefix.len()), false);
            e.moved(cx);
        })
    });
    let mut positions = Vec::new();
    for width in [280., 440., 280.] {
        resize(&mut v, width, 720.);
        v.update(|w, cx| {
            editor.update(cx, |e, cx| {
                assert_eq!(e.buffer.caret, (1, prefix.len()));
                let at = prefix.encode_utf16().count();
                let rect = e.bounds_for_range(at..at, e.bounds, w, cx).unwrap();
                eprintln!("width={width} needle={rect:?} mounted={}", e.drawn());
                positions.push(rect.origin);
                assert_eq!(e.text(), text);
            })
        });
    }
    assert_eq!(positions[0], positions[2]);
    assert!(positions[0].y > positions[1].y && positions[1].y > px(LINE_PX));
    assert!(positions[0].x < px(280.));
    let start = point(px(gutter_px(4) + INSET_PX), px(1.5 * LINE_PX));
    v.simulate_click(start, Modifiers::none());
    let caret = |v: &mut VisualTestContext| v.update(|_, cx| editor.read(cx).buffer.caret);
    assert_eq!(caret(&mut v), (1, 0));
    v.simulate_keystrokes("down");
    let boundary = caret(&mut v);
    assert!(boundary.0 == 1 && boundary.1 > 0);
    v.simulate_keystrokes("left");
    assert!(caret(&mut v) < boundary);
    v.simulate_keystrokes("right");
    assert_eq!(caret(&mut v), boundary);
    v.simulate_keystrokes("up end");
    assert_eq!(caret(&mut v), boundary);
    v.update(|w, cx| {
        editor.update(cx, |e, cx| {
            let at = e.selected_text_range(false, w, cx).unwrap().range;
            let rect = e.bounds_for_range(at, e.bounds, w, cx).unwrap();
            assert_eq!(rect.top(), e.rows[1].top);
            assert!(rect.left() > e.text_left());
        })
    });
    v.simulate_keystrokes("home down shift-up");
    assert_eq!(caret(&mut v), (1, 0));
    v.update(|_, cx| assert_eq!(editor.read(cx).buffer.selection(), (1, 0)..boundary));
}

fn main_key(key: &str) -> String {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{main}-{key}")
}

#[gpui::test]
fn drag_across_visual_and_logical_lines_preserves_whitespace(cx: &mut TestAppContext) {
    let line = format!("\t{}\t  ", "é 🧭 world   ".repeat(19));
    let text = format!("before\r\n{line}\r\n  after  \r\nlast");
    let (editor, mut v) = open(cx, &text);
    resize(&mut v, 280., 640.);
    let (start, end, expected) = v.update(|w, cx| {
        editor.update(cx, |e, cx| {
            let second = &e.rows[2];
            assert_eq!((second.line, second.part), (1, 1));
            let from = second.start();
            let a = point(e.text_left(), second.top + px(10.));
            let next = e.rows.iter().find(|r| r.line == 2).unwrap();
            let b = point(e.bounds.right() - px(5.), next.top + px(10.));
            let expected = format!("{}\r\n  after  ", &line[from.1..]);
            let before_tab = e.rows[1].top + px(10.);
            let caret = e.bounds_for_range(0..0, e.bounds, w, cx).unwrap();
            assert_eq!(caret.left(), a.x);
            assert!(before_tab < a.y);
            (a, b, expected)
        })
    });
    for (a, b) in [(start, end), (end, start)] {
        v.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
        v.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
        v.simulate_mouse_up(b, MouseButton::Left, Modifiers::none());
        let endpoints = v.update(|_, cx| {
            let b = &editor.read(cx).buffer;
            (b.anchor, b.caret)
        });
        for width in [440., 280.] {
            resize(&mut v, width, 640.);
            v.simulate_keystrokes(&main_key("c"));
            v.update(|_, cx| {
                let b = &editor.read(cx).buffer;
                assert_eq!((b.anchor, b.caret), endpoints);
                assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), expected);
            });
        }
        v.update(|w, cx| {
            editor.update(cx, |e, _| {
                let frame = e.layout(e.bounds, true, w);
                let first = frame.rows.iter().position(|r| r.line == 2).unwrap();
                assert_eq!(frame.fills.len(), first - 1);
                assert_eq!(frame.fills.first().unwrap().0.top(), frame.rows[2].top);
                assert_eq!(frame.fills.last().unwrap().0.top(), frame.rows[first].top);
                assert!(
                    frame
                        .fills
                        .iter()
                        .all(|(f, _)| f.left() >= e.text_left() && f.right() <= e.bounds.right())
                );
            })
        });
        v.simulate_input("Z");
        v.update(|_, cx| assert_eq!(editor.read(cx).text(), text.replace(&expected, "Z")));
        v.simulate_keystrokes(&main_key("z"));
        v.update(|_, cx| assert_eq!(editor.read(cx).text(), text));
    }
}

#[gpui::test]
fn marked_text_tracks_shaped_graphemes_and_candidate_through_resize(cx: &mut TestAppContext) {
    let prefix = "\t🧭é 漢字    ".repeat(19);
    let text = format!("first\r\n{prefix}tail  \r\nlast");
    let (editor, mut v) = open(cx, &text);
    resize(&mut v, 280., 620.);
    let start = prefix.encode_utf16().count();
    let preedit = "🧭é中文";
    v.update(|w, cx| {
        editor.update(cx, |e, cx| {
            e.buffer.place((1, prefix.len()), false);
            e.replace_and_mark_text_in_range(None, "ni", None, w, cx);
            e.replace_and_mark_text_in_range(None, preedit, Some(2..4), w, cx);
            let sync = e.bounds_for_range(start..start, e.bounds, w, cx).unwrap();
            assert!(sync.top() > e.bounds.top() + px(LINE_PX));
        })
    });
    let mut positions = Vec::new();
    for width in [280., 440., 280.] {
        resize(&mut v, width, 620.);
        v.update(|w, cx| {
            editor.update(cx, |e, cx| {
                let range = start..start + preedit.encode_utf16().count();
                assert_eq!(e.marked_text_range(w, cx), Some(range.clone()));
                let selection = e.selected_text_range(false, w, cx).unwrap();
                assert_eq!(selection.range, (start + 2)..(start + 4));
                let mut actual = None;
                assert_eq!(
                    e.text_for_range(range.clone(), &mut actual, w, cx)
                        .as_deref(),
                    Some(preedit)
                );
                assert_eq!(actual, Some(range.clone()));
                let candidate = e.bounds_for_range(range, e.bounds, w, cx).unwrap();
                let frame = e.layout(e.bounds, true, w);
                let underline = frame
                    .fills
                    .iter()
                    .find(|(b, _)| b.size.height == px(1.))
                    .unwrap()
                    .0;
                assert_eq!(candidate.left(), underline.left());
                assert_eq!(candidate.bottom() - px(2.), underline.top());
                assert_eq!(candidate.right(), underline.right());
                positions.push(candidate.origin);
                for offset in [0, 2, 4, 5, 6] {
                    let at = start + offset;
                    let rect = e.bounds_for_range(at..at, e.bounds, w, cx).unwrap();
                    assert!(e.bounds.contains(&rect.center()));
                    assert_eq!(e.character_index_for_point(rect.center(), w, cx), Some(at));
                    if offset == 4 {
                        let caret = frame.caret.unwrap();
                        assert_eq!(
                            (caret.left(), caret.top() - px(2.)),
                            (rect.left(), rect.top())
                        );
                    }
                }
            })
        });
    }
    eprintln!("candidate={positions:?} utf16={start}");
    assert!(positions[0].y > positions[1].y);
    assert_eq!(positions[0], positions[2]);
    v.update(|w, cx| {
        editor.update(cx, |e, cx| {
            // A longer candidate straddles several rows. Each gets its own
            // underline; the platform rectangle covers the first fragment.
            let long = preedit.repeat(24);
            e.replace_and_mark_text_in_range(None, &long, None, w, cx);
            let range = start..start + long.encode_utf16().count();
            assert_eq!(e.marked_text_range(w, cx), Some(range.clone()));
            let rect = e.bounds_for_range(range, e.bounds, w, cx).unwrap();
            let frame = e.layout(e.bounds, true, w);
            assert!(frame.fills.len() > 1);
            assert_eq!(frame.fills[0].0.left(), rect.left());
            assert_eq!(frame.fills[0].0.right(), rect.right());
            for (i, (area, _)) in frame.fills.iter().enumerate() {
                assert_eq!(
                    area.bottom(),
                    rect.bottom() - px(1.) + px(LINE_PX) * i as f32
                );
                assert!(area.left() >= e.text_left() && area.right() <= e.bounds.right());
            }
            e.replace_text_in_range(None, "語", w, cx);
            assert!(e.marked_text_range(w, cx).is_none());
            assert_eq!(e.text(), text.replace("tail", "語tail"));
        })
    });
    v.simulate_keystrokes(&main_key("z"));
    v.update(|_, cx| assert_eq!(editor.read(cx).text(), text));
}

fn wheel(v: &mut VisualTestContext, delta: Point<Pixels>) {
    let position = v.debug_bounds("code-editor").unwrap().center();
    v.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(delta),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    v.run_until_parked();
}

// GPUI snaps the four edges independently, rounding ties towards zero.
fn painted(bounds: Bounds<Pixels>, window: &Window) -> Bounds<gpui::ScaledPixels> {
    let snap = |p: Pixels| {
        let x = p.scale(window.scale_factor()).0;
        gpui::ScaledPixels((x.abs() - 0.5).ceil().copysign(x))
    };
    Bounds::from_corners(
        point(snap(bounds.left()), snap(bounds.top())),
        point(snap(bounds.right()), snap(bounds.bottom())),
    )
}

#[gpui::test]
fn painting_a_large_file_reuses_only_visible_layouts(cx: &mut TestAppContext) {
    let text = format!(
        "{}{}needle\r\n{}",
        "ordinary line\r\n".repeat(50_000),
        "a long line 中文 café 🧭   ".repeat(22),
        "ordinary line\r\n".repeat(50_000)
    );
    let (editor, mut v) = open(cx, &text);
    resize(&mut v, 280., 720.);
    v.update(|_, cx| {
        editor.update(cx, |e, cx| {
            e.show_line(50_000);
            cx.notify();
        })
    });
    v.run_until_parked();
    let rows = |v: &mut VisualTestContext| v.update(|_, cx| editor.read(cx).rows.clone());
    let first = rows(&mut v);
    assert_eq!(first[0].line, 50_000);
    assert!(first.len() <= 37 && first[0].count() > 1);
    for _ in 0..3 {
        v.update(|w, cx| {
            editor.update(cx, |_, cx| cx.notify());
            w.refresh();
        });
        v.run_until_parked();
        let drawn = rows(&mut v);
        assert_eq!(first.len(), drawn.len());
        for (a, b) in first.iter().zip(&drawn) {
            assert_eq!((a.start(), a.top), (b.start(), b.top));
            assert!(std::rc::Rc::ptr_eq(&a.layout, &b.layout));
        }
    }
    resize(&mut v, 440., 720.);
    let wider = rows(&mut v);
    let wide = wider.iter().find(|row| row.line == first[0].line).unwrap();
    assert!(wide.count() < first[0].count());
    assert!(!std::rc::Rc::ptr_eq(&wide.layout, &first[0].layout));
    let thumb = v.update(|w, cx| {
        let e = editor.read(cx);
        let thumb = e.thumb.unwrap();
        assert!(
            w.painted_quads()
                .iter()
                .any(|q| q.bounds == painted(thumb, w)
                    && q.background == e.theme.scrollbar_thumb().into())
        );
        thumb
    });
    let end = point(thumb.center().x, px(720.));
    v.simulate_mouse_down(thumb.center(), MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    v.update(|_, cx| {
        let e = editor.read(cx);
        assert_eq!(e.rows.last().unwrap().line, 100_001);
        assert_eq!(e.thumb.unwrap().bottom(), e.bounds.bottom());
        assert_eq!(e.buffer.caret, (50_000, 0));
        assert!(e.drag.is_none());
    });
    v.simulate_keystrokes("right");
    v.update(|_, cx| {
        assert!(
            editor
                .read(cx)
                .rows
                .iter()
                .any(|r| r.contains((50_000, 1), false))
        )
    });
}

#[gpui::test]
fn scroll_inside_one_long_line_and_follow_the_caret(cx: &mut TestAppContext) {
    let text = "🧭á***".repeat(680);
    let (editor, mut v) = open(cx, &text);
    resize(&mut v, 280., 135.);
    wheel(&mut v, point(px(-90.), px(-85.)));
    v.update(|_, cx| {
        let e = editor.read(cx);
        assert_eq!(e.scroll.x, px(0.));
        assert_eq!(e.rows[0].top, px(-5.));
        assert_eq!(e.rows[0].part, 4);
        assert!(e.rows.iter().all(|r| r.line == 0 && r.number().is_none()));
        assert!(e.thumb.unwrap().top() > e.bounds.top());
    });
    v.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    });
    for width in [280., 440., 280.] {
        resize(&mut v, width, 135.);
        v.update(|w, cx| {
            editor.update(cx, |e, cx| {
                let end = text.encode_utf16().count();
                let rect = e.bounds_for_range(end..end, e.bounds, w, cx).unwrap();
                assert!(rect.right() <= e.bounds.right() && rect.bottom() <= e.bounds.bottom());
                assert!(rect.top() >= e.bounds.top());
                assert_eq!(e.buffer.caret, (0, text.len()));
                assert_eq!(e.thumb.unwrap().bottom(), e.bounds.bottom());
                assert!(e.rows.len() <= 8);
                assert!(
                    e.rows
                        .iter()
                        .all(|r| r.shaped().width() <= e.wrap_width.unwrap() + px(0.01))
                );
                let caret = Bounds::new(
                    point(rect.left(), rect.top() + px(2.)),
                    size(px(CARET_PX), px(LINE_PX - 4.)),
                );
                assert!(
                    w.painted_quads()
                        .iter()
                        .any(|q| q.bounds == painted(caret, w)
                            && q.background == e.theme.text_primary().into())
                );
            })
        });
    }
    v.simulate_keystrokes("pageup");
    v.update(|_, cx| {
        let e = editor.read(cx);
        assert!(e.buffer.caret.1 < text.len() && e.buffer.caret.1 > 0);
        assert!(
            e.rows
                .iter()
                .any(|r| r.contains(e.buffer.caret, e.upstream))
        );
    });
}

struct Host {
    editor: Entity<CodeEditor>,
    wrap: bool,
}
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full();
        let root = if self.wrap {
            root.whitespace_normal()
        } else {
            root.whitespace_nowrap()
        };
        root.child(self.editor.clone())
    }
}

#[gpui::test]
fn code_scrolls_sideways_and_style_changes_keep_the_same_buffer(cx: &mut TestAppContext) {
    use gpui::AppContext;
    let prefix = "a long line 中文 café 🧭   ".repeat(22);
    let text = format!("First line.\n{prefix}needle\nThird line.\n");
    let host = cx.add_window(|w, cx| Host {
        editor: cx.new(|cx| CodeEditor::new(&text, Theme::dark(), w, cx)),
        wrap: false,
    });
    let mut v = VisualTestContext::from_window(host.into(), cx);
    let editor = host
        .update(&mut v, |host, w, cx| {
            w.activate_window();
            w.focus(&host.editor.focus_handle(cx), cx);
            host.editor.clone()
        })
        .unwrap();
    let mut widths = Vec::new();
    for width in [280., 440., 280.] {
        resize(&mut v, width, 720.);
        v.update(|_, cx| {
            let e = editor.read(cx);
            assert_eq!(e.rows.len(), 4);
            assert_eq!(e.rows[2].top, px(2. * LINE_PX));
            let row = &e.rows[1];
            assert!(row.shaped().width() > px(width));
            widths.push(row.shaped().width());
        });
    }
    assert_eq!(widths, [widths[0]; 3]);
    eprintln!("horizontal={widths:?}");
    wheel(&mut v, point(px(-95.), px(0.)));
    v.update(|_, cx| assert_eq!(editor.read(cx).scroll.x, px(95.)));
    v.simulate_keystrokes("down end");
    v.simulate_input("!");
    v.update(|_, cx| {
        let e = editor.read(cx);
        assert!(e.scroll.x > px(95.));
        assert_eq!(e.text(), text.replace("needle", "needle!"));
    });
    host.update(&mut v, |host, _, cx| {
        host.wrap = true;
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    v.update(|_, cx| {
        let e = editor.read(cx);
        assert!(e.rows.len() > 4);
        assert_eq!(e.scroll.x, px(0.));
        let numbers = e
            .rows
            .iter()
            .filter_map(|r| r.number().map(|n| n.text.to_string()))
            .collect::<Vec<_>>();
        assert_eq!(numbers, ["1", "2", "3", "4"]);
        assert_eq!(e.rows[1].top, px(LINE_PX));
        assert_eq!(e.rows[e.rows[1].count() + 1].line, 2);
    });
    v.simulate_keystrokes(&main_key("z"));
    v.update(|_, cx| assert_eq!(editor.read(cx).text(), text));
}

#[gpui::test]
fn fitting_words_keep_their_punctuation_at_a_soft_break(cx: &mut TestAppContext) {
    let (editor, mut v) = open(cx, "near the pier.\r\nnear the pier!\r\nnear the pier?  ");
    // Leave room for the word, but not its punctuation. Use the actual
    // advances, not a presumed column count or platform-specific width.
    let width = v.update(|_, cx| {
        let e = editor.read(cx);
        let row = &e.rows[0];
        let edge = (row.x("near the pier".len()) + row.x("near the pier.".len())) * 0.5;
        e.gutter() + px(2. * INSET_PX) + edge
    });
    v.simulate_resize(size(width, px(240.)));
    v.run_until_parked();
    v.update(|_, cx| {
        let e = editor.read(cx);
        let rows: Vec<&str> = e.rows.iter().map(|r| r.shaped().text.as_ref()).collect();
        assert_eq!(
            rows,
            [
                "near the ",
                "pier.",
                "near the ",
                "pier!",
                "near the ",
                "pier?  "
            ]
        );
    });
}

#[gpui::test]
fn resizing_preserves_a_visible_top_caret_but_reveals_a_displaced_one(cx: &mut TestAppContext) {
    let line = "several words to reflow ".repeat(12);
    let text = format!("first\n{line}\n{}", "after\n".repeat(40));
    let (editor, mut v) = open(cx, &text);
    resize(&mut v, 352., 160.);
    v.update(|_, cx| {
        editor.update(cx, |e, cx| {
            e.show_line(1);
            cx.notify();
        })
    });
    v.run_until_parked();
    resize(&mut v, 440., 160.);
    v.update(|_, cx| assert_eq!(editor.read(cx).rows[0].start(), (1, 0)));
    // Explicit navigation still requests one line of context.
    v.simulate_keystrokes("right");
    v.update(|_, cx| assert_eq!(editor.read(cx).rows[0].line, 0));
    v.simulate_keystrokes("down down down down");
    resize(&mut v, 180., 100.);
    v.update(|_, cx| {
        let e = editor.read(cx);
        let row = e
            .rows
            .iter()
            .find(|r| r.contains(e.buffer.caret, e.upstream))
            .unwrap();
        assert!(row.top >= e.bounds.top() && row.top + px(LINE_PX) <= e.bounds.bottom());
        assert!(e.rows[0].part > 0);
    });
}
