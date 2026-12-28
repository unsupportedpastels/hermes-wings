use super::expanded_field_vertical_padding as pad;
use super::{ComposerState, Theme, render_queued_line};

#[test]
fn expanded_field_padding_centers_empty_placeholder_and_keeps_edit_padding() {
    let (p, e) = (pad(true), pad(false));
    assert_eq!((p, e, p.0 + p.1), ((3.0, 3.0), (4.0, 2.0), e.0 + e.1));
}
#[test]
fn editor_scroll_container_is_block_layout() {
    use gpui::{Display as D, Overflow as O, Refineable, ScrollHandle, Style, Styled};
    let th = super::Theme::dark();
    let h: super::ActionHandler = std::rc::Rc::new(|_, _, _| {});
    for (text, dragging, exp) in [("", false, false), ("hi", false, true), ("", true, true)] {
        let mut st = super::ComposerState::default();
        (st.text, st.dragging) = (text.into(), dragging);
        let mut el = super::render_editor(&st, None, Some(ScrollHandle::new()), exp, &th, &h);
        let mut s = Style::default();
        s.refine(el.style());
        assert!(s.display == D::Block && s.overflow.y == O::Scroll);
    }
}
#[test]
fn model_open_clears_on_select_active_model_and_closing_toggle() {
    use super::apply_action_model_open;
    use crate::menus::TriggerBounds;
    use crate::model::{ComposerAction as A, ComposerMenu as M};
    let sink = TriggerBounds::new();
    let from = A::SelectModelFrom {
        provider: "p".into(),
        id: "m".into(),
    };
    for (act, open, has_active, expect_open) in [
        (A::SelectActiveModel, true, true, false),
        (A::SelectActiveModel, true, false, true),
        (A::ToggleMenu(M::Model), true, true, false),
        (A::ToggleMenu(M::Model), false, true, true),
        (A::DismissMenu, true, false, false),
        (A::SelectModel("m".into()), true, false, false),
        (from, true, false, false),
        (A::ToggleMenu(M::Effort), true, false, false),
        (A::MoveModelCursor(1), true, true, true),
    ] {
        sink.set_model_open(true);
        sink.set_model_has_active(has_active);
        apply_action_model_open(&sink, &act, open);
        assert_eq!(sink.is_model_open(), expect_open, "act={act:?} open={open}");
    }
}

#[test]
fn static_placeholder_ellipsizes_without_breaking_scroll_or_typed_wrapping() {
    use gpui::{Overflow as O, Refineable, ScrollHandle, Style, Styled, TextOverflow, WhiteSpace};
    let th = super::Theme::dark();
    let h: super::ActionHandler = std::rc::Rc::new(|_, _, _| {});
    let mut empty = super::render_editor(
        &super::ComposerState::default(),
        None,
        Some(ScrollHandle::new()),
        false,
        &th,
        &h,
    );
    let mut s = Style::default();
    s.refine(empty.style());
    assert_eq!(s.overflow.x, O::Hidden);
    assert_eq!(s.overflow.y, O::Scroll);
    assert_eq!(s.text.white_space, Some(WhiteSpace::Nowrap));
    assert!(matches!(
        s.text.text_overflow,
        Some(TextOverflow::Truncate(_))
    ));

    let typed_state = super::ComposerState {
        text: "typed draft".into(),
        ..super::ComposerState::default()
    };
    let mut typed = super::render_editor(
        &typed_state,
        None,
        Some(ScrollHandle::new()),
        false,
        &th,
        &h,
    );
    let mut ts = Style::default();
    ts.refine(typed.style());
    assert_eq!(ts.text.white_space, None);
    assert_eq!(ts.text.text_overflow, None);
}

#[test]
fn queued_line_shows_only_while_the_drawer_is_closed() {
    use crate::status_stack::queue::QueuedMessageItem;
    let mut state = ComposerState {
        queued_messages: vec![QueuedMessageItem {
            preview: "then run the tests".into(),
            ..QueuedMessageItem::default()
        }],
        ..ComposerState::default()
    };
    let shown = |s: &ComposerState| render_queued_line(s, &Theme::dark()).is_some();
    assert!(state.status_drawer_open && !shown(&state));
    state.status_drawer_open = false;
    assert!(shown(&state));
    state.queued_messages.clear();
    assert!(!shown(&state));
}

#[test]
fn model_and_effort_say_what_they_are() {
    use crate::toolbar::{effort_tip, model_tip};
    let mut state = ComposerState::default();
    assert_eq!(model_tip(&state), "Switch model");
    state.model_display = "Opus".into();
    state.available_models = vec![crate::model::ModelOption {
        id: "opus".into(),
        display_name: "Opus".into(),
        provider: "Nous".into(),
        context_label: String::new(),
        is_selected: true,
        badge: None,
    }];
    assert_eq!(model_tip(&state), "Nous · Opus");
    assert_eq!(
        (effort_tip(""), effort_tip("High")),
        ("Effort".into(), "Effort: High".into())
    );
}

#[test]
fn chip_tone_colors_match_desktop_ref_tokens_with_transparent_bg() {
    use gpui::Rgba;

    use super::chip_tone_colors;
    use crate::refs::ChipTone as T;

    let bytes = |c: gpui::Hsla| -> [u8; 4] {
        let r = Rgba::from(c);
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [b(r.r), b(r.g), b(r.b), b(r.a)]
    };
    let assert_near = |label: &str, got: [u8; 4], want: u32| {
        let exp = want.to_be_bytes();
        for i in 0..4 {
            assert!(
                got[i].abs_diff(exp[i]) <= 1,
                "{label}: channel {i} got {got:?} want {exp:?} (#{want:08x})"
            );
        }
    };

    let cases: &[(&str, Theme, u32, u32, u32, u32)] = &[
        (
            "portal_dark",
            Theme::dark(),
            0xf2f2f2b3,
            0x9999fdff,
            0x9999fdff,
            0x9999fdff,
        ),
        (
            "portal_light",
            Theme::light(),
            0x171719cc,
            0x0404cbff,
            0x0404cbff,
            0x0404cbff,
        ),
        (
            "noir_dark",
            Theme::noir_dark(),
            0xf5f5f5b3,
            0xf9f9f9ff,
            0xf9f9f9ff,
            0xf9f9f9ff,
        ),
        (
            "noir_light",
            Theme::noir_light(),
            0x181818cc,
            0x181818ff,
            0x181818ff,
            0x181818ff,
        ),
        (
            "mono_dark",
            Theme::mono_dark(),
            0xeaeaeab3,
            0xa8a8a8ff,
            0xeaeaeaff,
            0xeaeaeaff,
        ),
        (
            "mono_light",
            Theme::mono_light(),
            0x161616cc,
            0x828282ff,
            0x828282ff,
            0x828282ff,
        ),
    ];
    for (name, theme, sec, cmd, url, git) in cases {
        for (tone, want) in [
            (T::File, *sec),
            (T::Folder, *sec),
            (T::Terminal, *sec),
            (T::Command, *cmd),
            (T::Tool, *cmd),
            (T::Url, *url),
            (T::Image, *url),
            (T::Session, *url),
            (T::Git, *git),
        ] {
            let (fg, bg) = chip_tone_colors(tone, theme);
            assert_eq!(bg.a, 0.0, "{name} {tone:?} must have transparent bg");
            assert_near(&format!("{name} {tone:?}"), bytes(fg), want);
        }
    }

    // Custom skin (Catppuccin Dark/Light): all chromatic groups follow the skin's own primary/midground
    // rather than static fallback tokens.
    let cat_dark = Theme::dark()
        .with_builtin("catppuccin")
        .expect("catppuccin");
    for tone in [T::Command, T::Tool, T::Url, T::Image, T::Session, T::Git] {
        let (fg, bg) = chip_tone_colors(tone, &cat_dark);
        assert_eq!(bg.a, 0.0);
        assert_near(&format!("cat_dark {tone:?}"), bytes(fg), 0xcbaf_f6ff);
    }
    let cat_light = Theme::light()
        .with_builtin("catppuccin")
        .expect("catppuccin");
    for tone in [T::Command, T::Tool, T::Url, T::Image, T::Session, T::Git] {
        let (fg, bg) = chip_tone_colors(tone, &cat_light);
        assert_eq!(bg.a, 0.0);
        assert_near(&format!("cat_light {tone:?}"), bytes(fg), 0x6734_b0ff);
    }
}

#[gpui::test]
fn inline_chips_paint_no_background_quad_while_selection_and_ime_keep_theirs(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        AppContext, Context, Entity, EntityInputHandler, Focusable, IntoElement, ParentElement,
        Render, Styled, VisualTestContext, Window, div,
    };

    use crate::input::ComposerInput;
    use wings_ui::scale::px;

    struct Host(Entity<ComposerInput>);
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .text_size(px(15.0))
                .line_height(px(22.0))
                .child(self.0.clone())
        }
    }

    cx.update(|app| Theme::dark().set_global(app));
    let win = cx.add_window(|_, cx| {
        let inp = cx.new(|cx| {
            let mut i = ComposerInput::new("", false, cx);
            i.set_text("/help @file:a @url:https://x.test @diff", cx);
            i
        });
        Host(inp)
    });
    let any = win.into();
    let mut vcx = VisualTestContext::from_window(any, cx);
    let draw = |vcx: &mut VisualTestContext| {
        vcx.update_window(any, |_, w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
            (w.painted_quads().len(), w.painted_underlines().len())
        })
        .unwrap()
    };

    // Unfocused with 4 inline chips: zero background quads painted.
    assert_eq!(draw(&mut vcx), (0, 0));

    // Selecting across the chips still paints a selection quad.
    win.update(&mut vcx, |h, w, cx| {
        w.activate_window();
        let fh = h.0.read(cx).focus_handle(cx);
        w.focus(&fh, cx);
        h.0.update(cx, |i, _| i.select_all());
    })
    .unwrap();
    assert_eq!(draw(&mut vcx).0, 1);

    // IME marked text still paints its underline with only the single caret quad.
    win.update(&mut vcx, |h, w, cx| {
        h.0.update(cx, |i, cx| {
            EntityInputHandler::replace_and_mark_text_in_range(i, None, "ok", None, w, cx);
        });
    })
    .unwrap();
    assert_eq!(draw(&mut vcx), (1, 1));
}

#[gpui::test]
fn composer_and_code_editor_selection_quads_match_theme_and_focus_rules(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        AppContext, Context, Entity, Focusable, IntoElement, Keystroke, ParentElement, Render,
        Styled, VisualTestContext, Window, div,
    };

    use crate::code_editor::CodeEditor;
    use crate::input::ComposerInput;
    use wings_ui::scale::px;

    struct InpHost(Entity<ComposerInput>);
    impl Render for InpHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .text_size(px(15.0))
                .line_height(px(22.0))
                .child(self.0.clone())
        }
    }

    for theme in [Theme::dark(), Theme::light()] {
        let want = theme.text_selection();
        cx.update(|app| theme.set_global(app));

        // Multiline keeps `text_selection()` both focused and unfocused.
        let win = cx.add_window(|_, cx| {
            InpHost(cx.new(|cx| {
                let mut i = ComposerInput::new("", false, cx);
                i.set_text("/help @file:a", cx);
                i.select_all();
                i
            }))
        });
        let any = win.into();
        let mut vcx = VisualTestContext::from_window(any, cx);
        let quads = |vcx: &mut VisualTestContext| {
            vcx.update_window(any, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.painted_quads()
            })
            .unwrap()
        };
        let blurred = quads(&mut vcx);
        assert_eq!(blurred.len(), 1);
        assert_eq!(blurred[0].background, want.into());
        win.update(&mut vcx, |h, w, cx| {
            w.activate_window();
            let fh = h.0.read(cx).focus_handle(cx);
            w.focus(&fh, cx);
        })
        .unwrap();
        let focused = quads(&mut vcx);
        assert_eq!(focused.len(), 1);
        assert_eq!(focused[0].background, want.into());
        vcx.update_window(any, |_, w, _| w.remove_window()).unwrap();

        // Single-line hides selection when unfocused and paints `text_selection()` when focused.
        let win = cx.add_window(|_, cx| {
            InpHost(cx.new(|cx| {
                let mut i = ComposerInput::new("", true, cx);
                i.set_text("search query", cx);
                i.select_all();
                i
            }))
        });
        let any = win.into();
        let mut vcx = VisualTestContext::from_window(any, cx);
        let quads = |vcx: &mut VisualTestContext| {
            vcx.update_window(any, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.painted_quads()
            })
            .unwrap()
        };
        assert_eq!(quads(&mut vcx).len(), 0);
        win.update(&mut vcx, |h, w, cx| {
            w.activate_window();
            let fh = h.0.read(cx).focus_handle(cx);
            w.focus(&fh, cx);
        })
        .unwrap();
        let focused = quads(&mut vcx);
        assert_eq!(focused.len(), 1);
        assert_eq!(focused[0].background, want.into());
        vcx.update_window(any, |_, w, _| w.remove_window()).unwrap();

        // CodeEditor paints `code_selection()` both focused and unfocused.
        struct EdHost(Entity<CodeEditor>);
        impl Render for EdHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(320.0)).h(px(60.0)).child(self.0.clone())
            }
        }
        let win =
            cx.add_window(move |w, cx| EdHost(cx.new(|cx| CodeEditor::new("abc", theme, w, cx))));
        let any = win.into();
        let mut vcx = VisualTestContext::from_window(any, cx);
        win.update(&mut vcx, |h, w, cx| {
            w.activate_window();
            let fh = h.0.read(cx).focus_handle(cx);
            w.focus(&fh, cx);
        })
        .unwrap();
        vcx.update_window(any, |_, w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
            let chord = if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            };
            let _ = w.dispatch_keystroke(Keystroke::parse(chord).unwrap(), cx);
        })
        .unwrap();
        let has_code_sel = |vcx: &mut VisualTestContext| {
            vcx.update_window(any, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.painted_quads()
                    .into_iter()
                    .any(|q| q.background == theme.code_selection().into())
            })
            .unwrap()
        };
        assert!(
            has_code_sel(&mut vcx),
            "focused code editor must paint code_selection"
        );
        vcx.update_window(any, |_, w, cx| w.blur(cx)).unwrap();
        assert!(
            has_code_sel(&mut vcx),
            "unfocused code editor must keep code_selection"
        );
        vcx.update_window(any, |_, w, _| w.remove_window()).unwrap();
    }
}

#[gpui::test]
fn primary_selection_uses_input_selection_bg_and_recolors_runs_only_when_focused(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        AppContext, Context, Entity, Focusable, IntoElement, ParentElement, Render, Styled,
        TextRun, VisualTestContext, Window, div,
    };
    use wings_ui::{PortalAccent, scale::px};

    use crate::input::ComposerInput;
    use crate::input_element::recolor_selection;
    use crate::session_titles::Shown;

    struct Host(Entity<ComposerInput>);
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .text_size(px(14.0))
                .line_height(px(20.0))
                .child(self.0.clone())
        }
    }

    let violet = PortalAccent::from_name("violet").expect("violet");
    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::dark().with_accent(violet),
        Theme::light().with_accent(violet),
    ] {
        let (want_bg, want_fg) = theme.input_selection();
        cx.update(|app| theme.set_global(app));

        let base_run = |len| TextRun {
            len,
            font: gpui::Font::default(),
            color: theme.text_primary(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let split = recolor_selection(
            vec![base_run(12)],
            Some(&(8..12)),
            "Release Plan",
            false,
            &Shown::default(),
            want_fg,
        );
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].len, split[0].color), (8, theme.text_primary()));
        assert_eq!((split[1].len, split[1].color), (4, want_fg));

        let masked = recolor_selection(
            vec![base_run(18)],
            Some(&(1..4)),
            "secret",
            true,
            &Shown::default(),
            want_fg,
        );
        assert_eq!(masked.len(), 3);
        assert_eq!((masked[0].len, masked[0].color), (3, theme.text_primary()));
        assert_eq!((masked[1].len, masked[1].color), (9, want_fg));
        assert_eq!((masked[2].len, masked[2].color), (6, theme.text_primary()));

        for single_line in [true, false] {
            let win = cx.add_window(|_, cx| {
                Host(cx.new(|cx| {
                    let mut i = ComposerInput::new("", single_line, cx).with_primary_selection();
                    i.set_text("Release Plan", cx);
                    (i.draft.state.anchor, i.draft.state.head) = (8, 12);
                    i
                }))
            });
            let any = win.into();
            let mut vcx = VisualTestContext::from_window(any, cx);
            let draw = |vcx: &mut VisualTestContext| {
                vcx.update_window(any, |_, w, cx| {
                    w.refresh();
                    w.draw(cx).clear(cx);
                    w.painted_quads()
                })
                .unwrap()
            };
            assert_eq!(
                draw(&mut vcx).len(),
                0,
                "blurred primary_selection must hide"
            );
            assert_eq!(
                win.read_with(&vcx, |h, cx| {
                    h.0.read(cx)
                        .last_layout
                        .as_ref()
                        .and_then(|l| l.selected_ink.clone())
                })
                .unwrap(),
                None
            );
            win.update(&mut vcx, |h, w, cx| {
                w.activate_window();
                let fh = h.0.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
            })
            .unwrap();
            let focused = draw(&mut vcx);
            assert_eq!(focused.len(), 1);
            assert_eq!(focused[0].background, want_bg.into());
            assert_eq!(
                win.read_with(&vcx, |h, cx| {
                    h.0.read(cx)
                        .last_layout
                        .as_ref()
                        .and_then(|l| l.selected_ink.clone())
                })
                .unwrap(),
                Some(8..12)
            );
            vcx.update_window(any, |_, w, _| w.remove_window()).unwrap();
        }
    }
}
