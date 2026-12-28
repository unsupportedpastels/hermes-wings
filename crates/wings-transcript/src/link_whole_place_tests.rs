//! Every place that draws a link in running text draws it as one.

use super::*;
use crate::file_markdown;
use crate::markdown::Block;

/// What is written, the address, and how many pieces its label may break into.
const PLACES: [(&str, &str, &str, usize); 16] = [
    (
        "start",
        "[one two three](https://e.test/a) x",
        "https://e.test/a",
        3,
    ),
    (
        "bare",
        "See https://e.test/a-long-path-to-it now.",
        "https://e.test/a-long-path-to-it",
        5,
    ),
    (
        "mail",
        "Ask [the whole team](mailto:team@e.test).",
        "mailto:team@e.test",
        3,
    ),
    (
        "brand",
        "Fork [the big repo](https://github.com/acme/repo).",
        "https://github.com/acme/repo",
        3,
    ),
    (
        "bold",
        "So **see [the big one](https://e.test/a) now**.",
        "https://e.test/a",
        3,
    ),
    (
        "italic",
        "So *see [the big one](https://e.test/a) now*.",
        "https://e.test/a",
        3,
    ),
    (
        "code",
        "`x`[the big one](https://e.test/a)`y`",
        "https://e.test/a",
        3,
    ),
    (
        "heading",
        "# Read [the big one](https://e.test/a)",
        "https://e.test/a",
        3,
    ),
    (
        "quote",
        "> Read [the big one](https://e.test/a)",
        "https://e.test/a",
        3,
    ),
    (
        "bullet",
        "- Read [the big one](https://e.test/a)\n- two",
        "https://e.test/a",
        3,
    ),
    (
        "number",
        "1. Read [the big one](https://e.test/a)\n2. two",
        "https://e.test/a",
        3,
    ),
    (
        "task",
        "- [ ] Read [the big one](https://e.test/a)",
        "https://e.test/a",
        3,
    ),
    (
        "head cell",
        "| [the big one](https://e.test/a) | b |\n|---|---|\n| c | d |",
        "https://e.test/a",
        3,
    ),
    (
        "cell",
        "| a | b |\n|---|---|\n| [the big one](https://e.test/a) | d |",
        "https://e.test/a",
        3,
    ),
    (
        "note",
        "Text[^1].\n\n[^1]: Read [the big one](https://e.test/a)",
        "https://e.test/a",
        3,
    ),
    (
        "hebrew",
        "קראו את [המדריך המלא כאן](https://e.test/a) עכשיו",
        "https://e.test/a",
        3,
    ),
];

#[gpui::test]
fn every_place_draws_one_link(cx: &mut TestAppContext) {
    for (name, text, url, pieces) in PLACES {
        for (percent, wide) in [(110, 900.0), (175, 360.0)] {
            sized(percent, || {
                let mut rig = Rig::reply(cx, wide, text);
                let words = rig.words(url);
                assert_eq!(words.len(), pieces, "{name}: {words:?}");
                for word in &words {
                    for spot in spots(word) {
                        rig.move_to(spot);
                        rig.assert_whole(&words, name);
                    }
                }
                // The menu of the link, from its first word and from a space.
                for spot in [words[0].center(), spots(&words[1])[1]] {
                    rig.v.simulate_mouse_down(spot, MouseButton::Right, NONE);
                    rig.v.simulate_mouse_up(spot, MouseButton::Right, NONE);
                    let menu = |chat: &Chat, _: &gpui::App| {
                        let menu = chat.state.selection.debug_context_menu();
                        chat.state.selection.dismiss_context_menu();
                        menu.and_then(|menu| menu.link_url)
                    };
                    let menu = rig.win.read_with(&rig.v, menu).unwrap();
                    assert_eq!(menu.as_deref(), Some(url), "{name}");
                    rig.edit(|_| {});
                }
                // Each word opens it once.
                for word in &words {
                    rig.move_to(word.center());
                    rig.v
                        .simulate_mouse_down(word.center(), MouseButton::Left, NONE);
                    rig.v
                        .simulate_mouse_up(word.center(), MouseButton::Left, NONE);
                }
                assert_eq!(rig.opened().len(), pieces, "{name}: {:?}", rig.opened());
            });
        }
    }
}

/// Struck text is laid out on its own and is not selectable, so its words are found by pointing.
#[gpui::test]
fn a_link_in_struck_text_is_one_line(cx: &mut TestAppContext) {
    let mut rig = Rig::reply(cx, 900.0, "So ~~see [the big one](https://e.test/a) now~~.");
    let mut lines = Vec::new();
    for step in 0..150 {
        rig.move_to(point(px(37.0 + 2.0 * step as f32), px(12.0)));
        lines.push(rig.underlines());
    }
    lines.dedup();
    // The strokes through the words count as lines too.
    let counts: Vec<_> = lines.iter().map(Vec::len).collect();
    let rest = counts[0];
    assert_eq!(counts, [rest, rest + 1, rest], "{lines:?}");
}

#[gpui::test]
fn an_address_without_a_place_to_break_is_one_line(cx: &mut TestAppContext) {
    let url = format!("https://e.test/{}", "abcdefgh".repeat(60));
    let mut rig = Rig::reply(cx, 500.0, &format!("See {url} now."));
    let words = rig.words(&url);
    assert_eq!(words.len(), 1);
    for x in [2.0, 90.0, 300.0] {
        rig.move_to(point(words[0].left() + px(x), words[0].center().y));
        rig.assert_whole(&words, "long address");
    }
}

#[gpui::test]
fn the_whole_label_is_copied_with_its_spaces(cx: &mut TestAppContext) {
    let mut rig = Rig::reply(cx, 300.0, REPLY);
    let from = rig.words(URL)[0].center();
    // Three presses in a row select the paragraph.
    rig.move_to(from);
    for click_count in 1..=3 {
        rig.v.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            modifiers: NONE,
            click_count,
            first_mouse: false,
        });
        rig.v.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position: from,
            modifiers: NONE,
            click_count,
        });
    }
    let text = "All of it is ready (ea6a951f): Open the Agents Marketplace and pick one.";
    assert_eq!(rig.selected(), text);
}

struct Doc {
    blocks: Vec<Block>,
    log: Rc<RefCell<Vec<TranscriptAction>>>,
}

impl Render for Doc {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (state, theme) = (TranscriptState::default(), Theme::dark());
        div().size_full().children((0..self.blocks.len()).map(|i| {
            let log = Rc::clone(&self.log);
            let act = move |a: TranscriptAction, _: &mut Window, _: &mut gpui::App| {
                log.borrow_mut().push(a);
            };
            file_markdown::render_block(&self.blocks, i, "doc", &state, &theme, act)
        }))
    }
}

/// Text in a file preview is not selected by a drag, so a press may end on any word of the link.
#[gpui::test]
fn a_file_preview_draws_one_link(cx: &mut TestAppContext) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let doc = Doc {
        blocks: file_markdown::parse("Read [alpha beta gamma](other.md) first."),
        log: Rc::clone(&log),
    };
    let win = cx.open_window(size(px(600.0), px(300.0)), |_, _| doc);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    let words = ["alpha", "beta", "gamma"].map(|word| {
        let name = match word {
            "alpha" => "file-md-link-alpha",
            "beta" => "file-md-link-beta",
            _ => "file-md-link-gamma",
        };
        v.debug_bounds(name).expect(name)
    });
    for word in &words {
        v.simulate_mouse_move(word.center(), None, NONE);
        let lines = v.update(|window, _| window.painted_underlines());
        assert_eq!(lines.len(), 1, "{lines:?}");
        let by = v.update(|window, _| window.scale_factor());
        let wide = lines[0].bounds.size.width.as_f32() / by;
        let want = f32::from(words[2].right() - words[0].left());
        assert!((wide - want).abs() < 1.5, "{wide} of {want}");
    }
    let (from, to) = (words[0].center(), words[2].center());
    v.simulate_mouse_down(from, MouseButton::Left, NONE);
    v.simulate_mouse_move(words[1].center(), Some(MouseButton::Left), NONE);
    v.simulate_mouse_up(to, MouseButton::Left, NONE);
    assert_eq!(
        *log.borrow(),
        [TranscriptAction::OpenUrl("other.md".into())]
    );
}
