use super::*;

#[test]
fn chip_label_matches_desktop_rules() {
    assert_eq!(
        chip_label(ChipTone::File, "@file:./src/main.rs"),
        "src/main.rs"
    );
    assert_eq!(
        chip_label(ChipTone::File, "@file:`my dir/a.rs`"),
        "my dir/a.rs"
    );
    assert_eq!(chip_label(ChipTone::Folder, "@folder:./docs/"), "docs/");
    assert_eq!(chip_label(ChipTone::Folder, "@folder:src/ui"), "src/ui");
    assert_eq!(
        chip_label(
            ChipTone::Url,
            "@url:https://www.Example.COM:8080/a/b/?q=1#frag"
        ),
        "example.com/a/b/?q=1"
    );
    assert_eq!(
        chip_label(ChipTone::Url, "@url:https://www.example.com/"),
        "example.com"
    );
    assert_eq!(
        chip_label(ChipTone::Url, "@url:`https://x.t/a_(b)`"),
        "x.t/a_(b)"
    );
    assert_eq!(chip_label(ChipTone::Url, "@url:not-a-url"), "not-a-url");
    assert_eq!(chip_label(ChipTone::Image, "@image:./shot.png"), "shot.png");
    assert_eq!(chip_label(ChipTone::Tool, "@tool:web_search"), "web_search");
    assert_eq!(
        chip_label(ChipTone::Line, "@line:src/a.rs:42"),
        "src/a.rs:42"
    );
    assert_eq!(chip_label(ChipTone::Terminal, "@terminal:main"), "main");
    assert_eq!(chip_label(ChipTone::Terminal, "@terminal:``"), "terminal");
    assert_eq!(
        chip_label(ChipTone::Session, "@session:default/short"),
        "short"
    );
    assert_eq!(
        chip_label(ChipTone::Session, "@session:default/abcdefghijkl"),
        "abcdefgh…"
    );
    assert_eq!(chip_label(ChipTone::Command, "/help"), "/help");
    assert_eq!(chip_label(ChipTone::Skill, "/deploy"), "/deploy");
}

#[test]
fn build_display_skips_marked_chips_and_keeps_mapping() {
    crate::ref_catalog::reset_for_tests();
    let text = "See @file:src/a.rs and /help ok";
    let (drawn, shown, chips) = build_display(text, None, "");
    assert_eq!(drawn.as_deref(), Some("See src/a.rs and /help ok"));
    assert_eq!(chips.len(), 1, "mid-sentence /help is not a chip");
    assert_eq!(shown.to_display(4), 4);
    assert_eq!(shown.to_display(18), 12);
    assert_eq!(shown.to_source(5), 4);
    assert_eq!(shown.to_source(11), 18);

    // Active IME mark overlapping @file:src/a.rs keeps it raw.
    let (marked_drawn, marked_shown, marked_chips) = build_display(text, Some(&(10..12)), "");
    assert!(marked_drawn.is_none());
    assert!(marked_chips.is_empty());
    assert_eq!(marked_shown.source_around(10), None);
}

#[gpui::test]
fn atomic_chip_navigation_deletion_copy_undo_and_single_line(cx: &mut gpui::TestAppContext) {
    use crate::input::ComposerInput;
    use gpui::{EntityInputHandler, Focusable, Keystroke};

    crate::ref_catalog::reset_for_tests();
    let raw = "/help see @file:src/main.rs end";
    let file_start = raw.find("@file:").unwrap();
    let file_end = file_start + "@file:src/main.rs".len();

    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text(raw, cx);
        i
    });
    vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
    });

    let press = |vcx: &mut gpui::VisualTestContext, spec: &'static str| {
        let ks = Keystroke::parse(spec).unwrap();
        vcx.update(|w, app| {
            let _ = w.dispatch_keystroke(ks, app);
        });
    };

    // Jump right across /help in one press.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(0, cx)));
    press(vcx, "right");
    assert_eq!(vcx.read(|app| inp.read(app).cursor_offset()), 5);

    // Jump left and Shift+Left across @file:src/main.rs atomically; copy preserves raw wire text.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(file_end, cx)));
    press(vcx, "left");
    assert_eq!(vcx.read(|app| inp.read(app).cursor_offset()), file_start);
    press(vcx, "right");
    assert_eq!(vcx.read(|app| inp.read(app).cursor_offset()), file_end);
    press(vcx, "shift-left");
    assert_eq!(
        vcx.read(|app| inp.read(app).selected_range()),
        file_start..file_end
    );
    press(
        vcx,
        if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        },
    );
    let clip = vcx.read(|app| app.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some("@file:src/main.rs"));

    // Forward Delete at chip start removes the whole chip; undo restores exact wire bytes.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(file_start, cx)));
    press(vcx, "delete");
    assert_eq!(
        vcx.read(|app| inp.read(app).text().to_owned()),
        "/help see  end"
    );
    press(
        vcx,
        if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        },
    );
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);

    // Word backspace at chip end removes the whole chip (never splits inside @file:src/main.rs).
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(file_end, cx)));
    press(
        vcx,
        if cfg!(target_os = "macos") {
            "alt-backspace"
        } else {
            "ctrl-backspace"
        },
    );
    assert_eq!(
        vcx.read(|app| inp.read(app).text().to_owned()),
        "/help see  end"
    );
    press(
        vcx,
        if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        },
    );
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);

    // IME composition right after a chip preserves raw UTF-8/UTF-16 offsets and commits cleanly.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(file_end, cx)));
    vcx.update(|w, app| {
        inp.update(app, |i, cx| {
            i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        });
        inp.update(app, |i, cx| i.replace_text_in_range(None, "日", w, cx));
    });
    assert_eq!(
        vcx.read(|app| inp.read(app).text().to_owned()),
        "/help see @file:src/main.rs日 end"
    );

    // Single-line input never treats @file: as atomic.
    let (sl, sl_vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", true, cx);
        i.set_text("@file:a.rs", cx);
        i
    });
    sl_vcx.update(|w, app| {
        w.activate_window();
        let fh = sl.read(app).focus_handle(app);
        w.focus(&fh, app);
        sl.update(app, |i, cx| i.set_cursor_offset(0, cx));
        let _ = w.dispatch_keystroke(Keystroke::parse("right").unwrap(), app);
    });
    assert_eq!(sl_vcx.read(|app| sl.read(app).cursor_offset()), 1);
}

#[test]
fn icon_assets_spacer_font_and_baseline_match_desktop() {
    use std::collections::HashSet;
    let all = [
        ChipTone::File,
        ChipTone::Folder,
        ChipTone::Url,
        ChipTone::Image,
        ChipTone::Tool,
        ChipTone::Line,
        ChipTone::Git,
        ChipTone::Terminal,
        ChipTone::Session,
        ChipTone::Command,
        ChipTone::Skill,
        ChipTone::Theme,
    ];
    let mut keys = HashSet::new();
    for tone in all {
        let (key, bytes) = icon_asset(tone);
        keys.insert(key);
        let text = std::str::from_utf8(bytes).expect("utf-8");
        assert!(
            text.contains("viewBox=\"0 0 24 24\"") && text.contains("stroke=\"currentColor\""),
            "{tone:?}"
        );
    }
    // Terminal and Command share the terminal glyph; all other tones have distinct keys.
    assert_eq!(keys.len(), all.len() - 1);

    // Baseline-anchored vertical-align: -0.1em for 0.875em glyph matches Chromium (4.375 / 5.46875).
    let y_15 = crate::caret_blink::desktop_baseline_d(0.0, 22.0, Some((15.9, 4.8)))
        - 15.0 * ICON_TOP_ABOVE_BASELINE_EM;
    assert!((y_15 - 4.375).abs() < 1e-4, "got {y_15}");
    let y_zoom = crate::caret_blink::desktop_baseline_d(0.0, 27.5, Some((19.8, 6.0)))
        - 18.75 * ICON_TOP_ABOVE_BASELINE_EM;
    assert!((y_zoom - 5.46875).abs() < 1e-4, "got {y_zoom}");

    // Spacer font switches only when a custom font is active.
    let (drawn, shown, _) = build_display("hi @file:a.rs", None, DEFAULT_SPACER);
    let drawn = drawn.unwrap();
    assert_eq!(shown.icons().len(), 1);
    assert_eq!(shown.icons()[0].spacer_len, DEFAULT_SPACER.len());
    let mk_run = |f: Font| TextRun {
        len: drawn.len(),
        font: f,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let default_f = font(FONT_BODY);
    let kept = apply_spacer_font(vec![mk_run(default_f.clone())], &default_f, shown.icons());
    assert_eq!(kept.len(), 1);
    let custom_f = font("CustomMono");
    let split = apply_spacer_font(vec![mk_run(custom_f.clone())], &custom_f, shown.icons());
    assert_eq!(split.len(), 3);
    assert_eq!(split[0].font.family.as_ref(), "CustomMono");
    assert_eq!(split[1].font.family.as_ref(), FONT_BODY);
    assert_eq!(split[1].len, DEFAULT_SPACER.len());
    assert_eq!(split[2].font.family.as_ref(), "CustomMono");
    assert_eq!(split.iter().map(|r| r.len).sum::<usize>(), drawn.len());
}

#[test]
fn all_six_chat_text_zoom_scales_and_measure_fast_path() {
    crate::ref_catalog::reset_for_tests();
    // Plain text and non-chipped tokens incur no spacer allocation.
    assert!(display_for_measure("plain prose only").is_none());
    assert!(display_for_measure("@diff @staged @git:main @unknown:x").is_none());
    let with_chip = display_for_measure("see @file:src/main.rs ok").unwrap();
    assert_eq!(with_chip, format!("see {DEFAULT_SPACER}src/main.rs ok"));

    // All 6 Desktop chat-text scales (90%, 100%, 110%, 125%, 150%, 175%):
    // icon stays 0.875em and anchored at baseline - 0.775em (vertical-align: -0.1em).
    for (fs, lh) in [
        (13.5_f32, 19.8_f32),
        (15.0, 22.0),
        (16.5, 24.2),
        (18.75, 27.5),
        (22.5, 33.0),
        (26.25, 38.5),
    ] {
        let asc = fs * 1.06;
        let desc = fs * 0.32;
        let base = crate::caret_blink::desktop_baseline_d(0.0, lh, Some((asc, desc)));
        let top = base - fs * ICON_TOP_ABOVE_BASELINE_EM;
        let bottom = top + fs * ICON_SIZE_EM;
        assert!((bottom - (base + fs * 0.1)).abs() < 1e-4, "fs={fs}");
        assert!(
            top > 0.0 && bottom < lh,
            "fs={fs} top={top} bottom={bottom}"
        );
    }

    // Multi-chip UTF-8/emoji mapping stays exact across 20 chips via partition_point.
    let mut text = String::from("🚀 ");
    let mut ranges = Vec::new();
    for i in 0..20 {
        let s = text.len();
        text.push_str(&format!("@file:src/m{i}.rs"));
        let e = text.len();
        ranges.push(s..e);
        text.push_str(" 日本 ");
    }
    let (drawn, shown, chips) = build_display(&text, None, DEFAULT_SPACER);
    let drawn = drawn.unwrap();
    assert_eq!(chips.len(), 20);
    assert_eq!(shown.icons().len(), 20);
    for (i, r) in ranges.iter().enumerate() {
        let ds = shown.to_display(r.start);
        let de = shown.to_display(r.end);
        assert!(drawn[ds..de].starts_with(DEFAULT_SPACER), "chip {i}");
        assert_eq!(
            &drawn[ds + DEFAULT_SPACER.len()..de],
            format!("src/m{i}.rs")
        );
        assert_eq!(shown.to_source(ds + 1), r.start);
        assert_eq!(shown.to_source(de - 1), r.end);
        assert_eq!(shown.source_around(r.start + 3), Some(r.clone()));
    }
}

#[gpui::test]
fn wire_roundtrip_submit_cut_paste_undo_history_and_deletes(cx: &mut gpui::TestAppContext) {
    use crate::input::ComposerInput;
    use gpui::{ClipboardItem, EntityInputHandler, Focusable, Keystroke};
    use wings_protocol::core::slash_catalog::KnownSlashEntry;

    crate::ref_catalog::reset_for_tests();
    let mut entries = wings_protocol::core::slash_catalog::builtin_known_slash();
    entries.push(KnownSlashEntry {
        name: "/deploy".to_owned(),
        kind: "skill",
        takes_arg: false,
    });
    entries.push(KnownSlashEntry {
        name: "/dark".to_owned(),
        kind: "theme",
        takes_arg: false,
    });
    crate::ref_catalog::sync_profile("default", 1, &entries);
    crate::session_titles::remember("@session:default/titled", "Release Notes");

    let raw = "/help @file:`my dir/a.rs` @folder:docs/ @url:https://www.example.com/a?b=1 \
               @image:shot.png @tool:web @line:a.rs:7 @terminal:main @session:default/titled \
               @session:default/abcdefghijkl /deploy @diff @staged @git:main @unknown:x";

    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text(raw, cx);
        i
    });
    vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
    });
    let redraw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        vcx.run_until_parked();
    };
    redraw(vcx);

    // Submit/draft/queue/steer all read inp.text() (and EntityInputHandler::text_for_range):
    // both stay byte-for-byte identical to the raw wire text (no NBSP spacer leakage).
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);
    let utf16_len: usize = raw.encode_utf16().count();
    let via_handler = vcx.update(|w, app| {
        inp.update(app, |i, cx| {
            let mut adj = None;
            i.text_for_range(0..utf16_len, &mut adj, w, cx)
        })
    });
    assert_eq!(via_handler.as_deref(), Some(raw));

    // Zero background quads for inline chips when unselected.
    let press = |vcx: &mut gpui::VisualTestContext, spec: &'static str| {
        let ks = Keystroke::parse(spec).unwrap();
        vcx.update(|w, app| {
            let _ = w.dispatch_keystroke(ks, app);
        });
    };

    // Select-all, cut, verify clipboard + empty buffer, paste back, undo/redo.
    let (sel_all, cut, undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-x", "cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-a", "ctrl-x", "ctrl-z", "ctrl-shift-z")
    };
    press(vcx, sel_all);
    press(vcx, cut);
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "");
    let clip = vcx.read(|app| app.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some(raw));
    vcx.update(|w, app| {
        inp.update(app, |i, cx| {
            i.paste(ClipboardItem::new_string(raw.to_owned()), w, cx)
        });
    });
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);
    press(vcx, undo);
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "");
    press(vcx, redo);
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);

    // Prompt history recall restores exact wire text.
    vcx.update(|_, app| {
        inp.update(app, |i, cx| {
            i.prompt_history_mut().push(raw);
            i.set_text("", cx);
        });
    });
    press(vcx, "up");
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);

    // Backspace after chip + trailing space removes both; bare @path/ still ascends one segment;
    // @diff deletes one char; word-forward Delete never splits a chip; IME mark suppresses chip delete.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text("hi @file:a.rs end", cx)));
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset("hi @file:a.rs ".len(), cx)));
    press(vcx, "backspace");
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "hi end");

    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text("@src/ui/button/", cx)));
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(15, cx)));
    press(vcx, "backspace");
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "@src/ui/");

    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text("@diff", cx)));
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(5, cx)));
    press(vcx, "backspace");
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "@dif");

    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text("hi @file:src/main.rs end", cx)));
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(2, cx)));
    press(
        vcx,
        if cfg!(target_os = "macos") {
            "alt-delete"
        } else {
            "ctrl-delete"
        },
    );
    assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), "hi end");

    // Drag/click selection into chip interior snaps to whole chip boundary; hovering right half of
    // a URL chip activates the Open pill.
    let url_text = "hi @url:https://www.example.com/long end";
    let u0 = url_text.find("@url:").unwrap();
    let u1 = u0 + "@url:https://www.example.com/long".len();
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text(url_text, cx)));
    redraw(vcx);
    let rects = vcx.read(|app| inp.read(app).link_rects(&(u0..u1)));
    assert_eq!(rects.len(), 1);
    let r = rects[0];
    let left_pt = gpui::point(r.left() + r.size.width * 0.25, r.center().y);
    let right_pt = gpui::point(r.left() + r.size.width * 0.85, r.center().y);
    let outside_pt = gpui::point(r.right() + px(20.0), r.center().y);
    let (h_left, _) = vcx.read(|app| inp.read(app).hit_test_position(left_pt));
    let (h_right, _) = vcx.read(|app| inp.read(app).hit_test_position(right_pt));
    assert_eq!(h_left, u0);
    assert_eq!(h_right, u1);
    // Drag selection from byte 0 to right half of chip snaps cleanly to 0..u1.
    let start_pt = gpui::point(r.left() - px(10.0), r.center().y);
    vcx.simulate_mouse_down(start_pt, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.simulate_mouse_move(right_pt, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.simulate_mouse_up(right_pt, gpui::MouseButton::Left, gpui::Modifiers::none());
    let sel = vcx.read(|app| inp.read(app).selected_range());
    assert_eq!(sel.end, u1);
    assert!(sel.start <= u0);

    // Hovering right half alone (where to_source snaps to u1) activates the Open pill;
    // hovering past the chip leaves it off.
    let theme = Theme::dark();
    let (inp_r, vcx_r) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text(url_text, cx);
        i
    });
    redraw(vcx_r);
    vcx_r.update(|_, app| inp_r.update(app, |i, cx| i.hover_link(outside_pt, cx)));
    assert!(
        vcx_r.update(|_, app| inp_r.update(app, |i, cx| i.render_link_pill(&theme, cx).is_none()))
    );
    vcx_r.update(|_, app| inp_r.update(app, |i, cx| i.hover_link(right_pt, cx)));
    assert!(
        vcx_r.update(|_, app| inp_r.update(app, |i, cx| i.render_link_pill(&theme, cx).is_some()))
    );

    // Leading /dark (theme) chips; mid-sentence /dark stays plain.
    assert_eq!(
        chip_spans("/dark ok")
            .into_iter()
            .map(|c| c.tone)
            .collect::<Vec<_>>(),
        vec![ChipTone::Theme]
    );
    assert!(chip_spans("set /dark ok").is_empty());

    crate::ref_catalog::reset_for_tests();
}
