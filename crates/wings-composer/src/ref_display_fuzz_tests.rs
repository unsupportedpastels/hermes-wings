//! UTF-8 boundary, overflow/empty-layout, and fixed-seed randomized fuzz tests for inline
//! reference display, mapping, and editing.

use gpui::{ClipboardItem, EntityInputHandler, Focusable, Keystroke, SharedString, font};
use wings_protocol::core::slash_catalog::{KnownSlashEntry, builtin_known_slash};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::*;
use crate::input::ComposerInput;
use crate::input_element::{ShapeOptions, TextLayout};
use crate::refs::{TextSegment, chip_spans, split_chip_lines};

fn redraw(vcx: &mut gpui::VisualTestContext) {
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
}

fn seed_catalog() {
    crate::ref_catalog::reset_for_tests();
    let mut entries = builtin_known_slash();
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
    crate::session_titles::remember("@session:default/titled", "日本語タイトル");
}

const NON_ASCII_URL_CASES: &[(&str, &str)] = &[
    ("@url:日本語", "日本語"), // byte 8 inside '語' (6..9)
    ("@url:a🚀🔥", "a🚀🔥"),   // byte 8 inside '🔥' (5..9)
    ("@url:cafééé", "cafééé"), // byte 8 inside 3rd 'é' (7..9)
    ("@url:abcd😀", "abcd😀"), // byte 7 inside '😀' (4..8)
    ("@url:https://例え.jp/日本語?q=1#h", "例え.jp/日本語?q=1"),
    ("@url:HtTpS://Example.COM/path/", "example.com/path"),
    ("@url:hTtP://[::1]:8080/a", "[::1]/a"),
    ("@url:[é]", "[é]"),
    ("@url:``", ""),
    ("@file:``", ""),
];

#[gpui::test]
fn non_ascii_url_typing_does_not_panic(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    for &(raw, expected_label) in NON_ASCII_URL_CASES {
        let spans = chip_spans(raw);
        assert_eq!(spans.len(), 1, "expected 1 chip for {raw:?}");
        let (inp, vcx) = cx.add_window_view(|_, cx| ComposerInput::new("", false, cx));
        vcx.update(|w, app| {
            w.activate_window();
            let fh = inp.read(app).focus_handle(app);
            w.focus(&fh, app);
        });
        for ch in raw.chars() {
            let s = ch.to_string();
            vcx.update(|w, app| {
                inp.update(app, |i, cx| i.replace_text_in_range(None, &s, w, cx));
            });
            redraw(vcx);
        }
        assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);
        assert_eq!(chip_label(spans[0].tone, raw), expected_label, "{raw:?}");
        let _ = display_for_measure(raw);
    }
    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn non_ascii_url_paste_does_not_panic(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    for &(raw, _) in NON_ASCII_URL_CASES {
        let (inp, vcx) = cx.add_window_view(|_, cx| ComposerInput::new("", false, cx));
        vcx.update(|w, app| {
            w.activate_window();
            let fh = inp.read(app).focus_handle(app);
            w.focus(&fh, app);
            inp.update(app, |i, cx| {
                i.paste(ClipboardItem::new_string(raw.to_owned()), w, cx);
            });
        });
        redraw(vcx);
        assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);
    }
    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn non_ascii_url_restore_draft_does_not_panic(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    for &(raw, _) in NON_ASCII_URL_CASES {
        let owned = raw.to_owned();
        let (inp, vcx) = cx.add_window_view(|_, cx| {
            let mut i = ComposerInput::new("", false, cx);
            i.set_text(owned.clone(), cx);
            i
        });
        redraw(vcx);
        assert_eq!(vcx.read(|app| inp.read(app).text().to_owned()), raw);
    }
    crate::ref_catalog::reset_for_tests();
}

#[test]
fn non_ascii_url_static_fallback_does_not_panic() {
    seed_catalog();
    let theme = Theme::dark();
    for &(raw, expected_label) in NON_ASCII_URL_CASES {
        let state = crate::model::ComposerState {
            text: raw.to_owned(),
            ..Default::default()
        };
        let _ = crate::view::render_composer(&state, &theme, |_, _, _| {});
        let mut saw_chip = false;
        for line in split_chip_lines(raw) {
            for seg in line {
                if let TextSegment::Chip(tok, tone) = seg {
                    saw_chip = true;
                    assert_eq!(chip_label(tone, tok), expected_label, "{raw:?}");
                    let _ = render_static_chip(tone, tok, gpui::white());
                }
            }
        }
        assert!(saw_chip, "expected static fallback chip for {raw:?}");
    }
    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn shown_mapping_empty_overflow_mid_char_and_empty_rows_never_panic(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    // Empty Shown: partition_point on empty slice + extreme offsets.
    let empty = Shown::empty_current();
    for off in [0, 1, 7, 100, usize::MAX - 1, usize::MAX] {
        assert_eq!(empty.to_display(off), off);
        assert_eq!(empty.to_source(off), off);
        assert_eq!(empty.source_around(off), None);
        assert_eq!(empty.source_starting_at(off), None);
    }

    // Both expanding (`/help` 5 B -> 15 B) and shrinking (`@url:https://www.example.com/long` -> shorter).
    let raw = "/help 🚀 @url:https://www.example.com/long/path 日本 @file:a";
    let (drawn_opt, shown, _) = build_display(raw, None, DEFAULT_SPACER);
    let drawn = drawn_opt.as_deref().unwrap_or(raw);

    // Extreme offsets must saturate, never overflow.
    let _ = shown.to_display(usize::MAX);
    let _ = shown.to_display(usize::MAX - 1);
    let _ = shown.to_source(usize::MAX);
    let _ = shown.to_source(usize::MAX - 1);

    // Every display byte (including mid-UTF-8 and mid-NBSP-spacer bytes) maps safely and stabilizes.
    for d in 0..=drawn.len() {
        let s = raw.floor_char_boundary(shown.to_source(d));
        assert!(raw.is_char_boundary(s) && s <= raw.len());
        let d2 = shown.to_display(s);
        assert!(drawn.is_char_boundary(d2) && d2 <= drawn.len());
        let s2 = raw.floor_char_boundary(shown.to_source(d2));
        assert_eq!(s2, s, "mapping did not stabilize at display byte {d}");
    }

    // Malformed / inverted / mid-char / OOB marked ranges in build_display_for + empty rows in paint_icons.
    let (_, vcx) = cx.add_window_view(|_, cx| ComposerInput::new("", false, cx));
    let theme = Theme::dark();
    vcx.update(|w, app| {
        let sh = SharedString::from(raw);
        let f = font("CustomMono");
        let opts = ShapeOptions {
            single_line: false,
            masked: false,
            wrap_width: None,
            font_size: px(15.0),
            line_height: px(22.0),
            font: f,
            theme,
            selected_ink: None,
        };
        let inverted = std::ops::Range { start: 9, end: 7 };
        for mark in [
            Some(7..9),
            Some(inverted),
            Some(0..usize::MAX),
            Some(100..200),
        ] {
            let (dt, dm, _, _) = build_display_for(&sh, mark.as_ref(), &opts, w);
            if let Some(r) = dm {
                assert!(r.start <= r.end && r.end <= dt.len());
                assert!(dt.is_char_boundary(r.start) && dt.is_char_boundary(r.end));
            }
        }
        // Construct a TextLayout with empty `rows` and non-empty `shown.icons()`: must not panic.
        let mut layout = TextLayout::shape(sh, None, opts, w, &theme);
        layout.rows = Vec::new().into();
        assert!(!layout.shown.icons().is_empty());
        assert_eq!(layout.row_at_display(0), 0);
        let _ = layout.x_for_display(0, 0);
        let _ = layout.x_for_display(99, usize::MAX);
        let bounds = gpui::Bounds::new(
            gpui::point(px(0.0), px(0.0)),
            gpui::size(px(200.0), px(40.0)),
        );
        paint_icons(&layout, bounds, px(0.0), Some((15.9, 4.8)), &theme, w, app);
    });

    // apply_spacer_font with overflowing run.len / icon.spacer_len must not panic.
    let bad_icon = ChipIcon {
        display_start: usize::MAX - 2,
        spacer_len: 10,
        src_start: 0,
        src_end: 5,
        tone: ChipTone::File,
    };
    let r = TextRun {
        len: 4,
        font: font("CustomMono"),
        color: gpui::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let _ = apply_spacer_font(vec![r], &font("CustomMono"), &[bad_icon]);

    crate::ref_catalog::reset_for_tests();
}

/// Deterministic xorshift64* PRNG (no external crate).
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn bound(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() as usize) % n
        }
    }
    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.bound(slice.len())]
    }
}

/// Plain label-free model mirroring `ComposerInput`'s raw source buffer (`Draft` without any
/// `Shown` display text, spacers, layout, or icons) to prove display mapping never drifts source
/// text or breaks UTF-8 boundaries.
struct PlainModel {
    draft: crate::draft::Draft,
}

impl PlainModel {
    fn new() -> Self {
        Self {
            draft: crate::draft::Draft::default(),
        }
    }
    fn around(&self, anchor: usize, head: usize) -> (usize, usize) {
        let text = &self.draft.state.text;
        let mark = self.draft.mark.as_ref();
        let beyond = |at: usize, right: bool| {
            let at = text.floor_char_boundary(at);
            let found = chip_spans(text)
                .into_iter()
                .find(|c| {
                    !mark.is_some_and(|m| m.start < c.range.end && c.range.start < m.end)
                        && c.range.start < at
                        && at < c.range.end
                })
                .map(|c| c.range);
            match found {
                Some(c) if right => c.end,
                Some(c) => c.start,
                None => at,
            }
        };
        let to = beyond(head, head > self.draft.state.head);
        let from = if anchor == head {
            to
        } else {
            beyond(anchor, anchor > head)
        };
        (from, to)
    }
    fn move_cursor(&mut self, target: usize, extend: bool) {
        let Some((a, h)) = crate::input_keys::clamp_marked_selection(&self.draft, target, extend)
        else {
            return;
        };
        let (anchor, head) = self.around(a, h);
        if let Some(mark) = &self.draft.mark
            && (anchor.min(head) < mark.start || anchor.max(head) > mark.end)
        {
            self.draft.finish_mark();
        }
        self.draft.select(anchor, head);
    }
}

#[gpui::test]
fn randomized_composer_fuzz_matches_plain_model(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    let fragments = [
        "a",
        "Z",
        " ",
        "\n",
        "\u{00A0}",
        "`",
        "\"",
        "'",
        ":",
        "/",
        "@",
        "日本語",
        "漢字",
        "é",
        "e\u{0301}",
        "a\u{0300}\u{0323}",
        "🚀",
        "👩\u{200D}💻",
        "👨\u{200D}👩\u{200D}👧\u{200D}👦",
        "בדוק",
        "שלום",
        "@file:src/main.rs",
        "@file:`my dir/日本語.rs`",
        "@file:./a.rs",
        "@file:``",
        "@folder:docs/",
        "@url:https://www.example.com/a?b=1#c",
        "@url:HtTpS://例え.jp/日本語",
        "@url:日本語",
        "@url:a🚀🔥",
        "@url:cafééé",
        "@url:abcd😀",
        "@url:[::1]",
        "@image:shot.png",
        "@tool:web_search",
        "@line:src/a.rs:42",
        "@terminal:main",
        "@terminal:``",
        "@session:default/titled",
        "@session:default/abcdefghijkl",
        "@diff",
        "@staged",
        "@git:main",
        "@unknown:x",
        "/help ",
        "/deploy ",
        "/dark ",
        "/goal ship it ",
        "/nope ",
        "@src/ui/button/",
    ];
    let mut rng = Rng(0x5EED_C0DE_2026_1227);
    let mut hover_rng = Rng(0x484F_5645_2026_1227);
    let theme = Theme::dark();
    let (inp, vcx) = cx.add_window_view(|_, cx| ComposerInput::new("", false, cx));
    vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
    });
    let mut model = PlainModel::new();
    let (undo_key, redo_key, wb_key, wd_key) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z", "alt-backspace", "alt-delete")
    } else {
        ("ctrl-z", "ctrl-shift-z", "ctrl-backspace", "ctrl-delete")
    };
    let press = |vcx: &mut gpui::VisualTestContext, spec: &'static str| {
        let ks = Keystroke::parse(spec).unwrap();
        vcx.update(|w, app| {
            let _ = w.dispatch_keystroke(ks, app);
        });
    };

    for step in 0..1_200 {
        let op = rng.bound(100);
        match op {
            0..=27 => {
                // Type text fragment via EntityInputHandler (mirrors keyboard/IME commit).
                let frag = *rng.pick(&fragments);
                vcx.update(|w, app| {
                    inp.update(app, |i, cx| i.replace_text_in_range(None, frag, w, cx));
                });
                let _ = crate::input_keys::insert_text(&mut model.draft, None, frag, false, true);
            }
            28..=37 => {
                // Paste fragment (or pair of fragments).
                let s = format!("{}{}", rng.pick(&fragments), rng.pick(&fragments));
                vcx.update(|w, app| {
                    inp.update(app, |i, cx| {
                        i.paste(ClipboardItem::new_string(s.clone()), w, cx);
                    });
                });
                let _ = crate::input_keys::paste_clipboard(
                    &mut model.draft,
                    ClipboardItem::new_string(s),
                    false,
                    false,
                );
            }
            38..=49 => {
                // Backspace (plain) or word-backspace.
                let word = rng.bound(2) == 0;
                press(vcx, if word { wb_key } else { "backspace" });
                let _ = crate::input_keys::delete_with_kill(
                    &mut model.draft,
                    false,
                    word,
                    false,
                    true,
                    false,
                );
            }
            50..=59 => {
                // Forward delete (plain) or word-forward delete.
                let word = rng.bound(2) == 0;
                press(vcx, if word { wd_key } else { "delete" });
                let head = model
                    .draft
                    .state
                    .text
                    .floor_char_boundary(model.draft.state.head);
                let ahead = if model.draft.selection().is_empty() {
                    let mark = model.draft.mark.as_ref();
                    chip_spans(&model.draft.state.text)
                        .into_iter()
                        .find(|c| {
                            !mark.is_some_and(|m| m.start < c.range.end && c.range.start < m.end)
                                && c.range.start == head
                        })
                        .map(|c| c.range)
                } else {
                    None
                };
                if let Some(c) = ahead {
                    model.draft.replace(c, "", false, None, false);
                } else {
                    let _ = crate::input_keys::delete_with_kill(
                        &mut model.draft,
                        true,
                        word,
                        false,
                        true,
                        false,
                    );
                }
            }
            60..=73 => {
                // Arrow keys (left/right, with or without shift).
                let right = rng.bound(2) == 0;
                let shift = rng.bound(2) == 0;
                let spec = match (right, shift) {
                    (false, false) => "left",
                    (true, false) => "right",
                    (false, true) => "shift-left",
                    (true, true) => "shift-right",
                };
                press(vcx, spec);
                let sel = model.draft.selection();
                let target = if !shift && !sel.is_empty() {
                    if right { sel.end } else { sel.start }
                } else if right {
                    model.draft.next(false)
                } else {
                    model.draft.previous(false)
                };
                let ext = shift;
                model.move_cursor(target, ext);
            }
            74..=81 => {
                // IME mark update (replace_and_mark_text_in_range).
                let preedit = *rng.pick(&["に", "にほん", "かんじ", "e\u{0301}", "a", "🚀", ""]);
                vcx.update(|w, app| {
                    inp.update(app, |i, cx| {
                        i.replace_and_mark_text_in_range(None, preedit, None, w, cx);
                    });
                });
                let _ = crate::input_keys::replace_and_mark_draft(
                    &mut model.draft,
                    false,
                    None,
                    preedit,
                    None,
                );
            }
            82..=89 => {
                // Undo or redo.
                let is_undo = rng.bound(3) != 0;
                press(vcx, if is_undo { undo_key } else { redo_key });
                model.draft.history(!is_undo);
            }
            90..=94 => {
                // Direct random selection / click at arbitrary byte offset (floored by composer).
                let len = model.draft.state.text.len();
                let a = rng.bound(len + 1);
                let b = rng.bound(len + 1);
                let a_ch = model.draft.state.text.floor_char_boundary(a);
                let b_ch = model.draft.state.text.floor_char_boundary(b);
                let (sa, sh) = (a_ch.min(b_ch), a_ch.max(b_ch));
                let u0 = model.draft.units(sa..sh);
                vcx.update(|w, app| {
                    inp.update(app, |i, cx| {
                        i.set_selected_text_range(u0.clone(), w, cx);
                    });
                });
                let (anchor, head) = model.around(sa, sh);
                if let Some(mark) = &model.draft.mark
                    && (anchor.min(head) < mark.start || anchor.max(head) > mark.end)
                {
                    model.draft.finish_mark();
                }
                model.draft.select(anchor, head);
            }
            _ => {
                // Unmark active IME composition or reset if buffer grew very long.
                if model.draft.state.text.len() > 260 {
                    let seed_txt = format!("{} {}", rng.pick(&fragments), rng.pick(&fragments));
                    vcx.update(|_, app| inp.update(app, |i, cx| i.set_text(seed_txt.clone(), cx)));
                    model.draft = crate::draft::Draft::new(seed_txt);
                } else {
                    vcx.update(|w, app| inp.update(app, |i, cx| i.unmark_text(w, cx)));
                    model.draft.finish_mark();
                }
            }
        }

        // Draw every step so layout caching, build_display_for, NBSP spacers, and paint_icons run!
        redraw(vcx);

        // Any edit, keystroke, IME action, undo/redo, or paste must have cleared the tooltip.
        if op < 90 {
            assert_eq!(
                vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
                None,
                "step {step} op {op}: tooltip lingered across edit/keystroke"
            );
        }

        let (raw, cursor, sel, cached_shown, cached_mark) = vcx.read(|app| {
            let r = inp.read(app);
            (
                r.text().to_owned(),
                r.cursor_offset(),
                r.selected_range(),
                r.last_layout.as_ref().map(|l| l.shown.clone()),
                r.draft.mark.clone(),
            )
        });

        // 1. Source text, cursor, selection, and mark match plain label-free model byte-for-byte.
        assert_eq!(
            raw, model.draft.state.text,
            "step {step} op {op}: source text diverged"
        );
        assert_eq!(
            cursor,
            model.draft.state.head,
            "step {step} op {op}: cursor diverged (sel={sel:?} model_sel={:?} mark={cached_mark:?} model_mark={:?})",
            model.draft.selection(),
            model.draft.mark
        );
        assert_eq!(
            sel,
            model.draft.selection(),
            "step {step} op {op}: selection diverged"
        );
        assert_eq!(
            cached_mark, model.draft.mark,
            "step {step} op {op}: mark diverged"
        );
        // 2. Caret, selection, and IME mark are always valid UTF-8 char boundaries.
        assert!(raw.is_char_boundary(cursor), "step {step}: cursor {cursor}");
        assert!(
            sel.start <= sel.end
                && sel.end <= raw.len()
                && raw.is_char_boundary(sel.start)
                && raw.is_char_boundary(sel.end),
            "step {step}: bad sel {sel:?}"
        );
        if let Some(m) = cached_mark.as_ref() {
            assert!(
                m.start <= m.end
                    && m.end <= raw.len()
                    && raw.is_char_boundary(m.start)
                    && raw.is_char_boundary(m.end),
                "step {step}: bad mark {m:?}"
            );
        }

        // 3. EntityInputHandler::text_for_range preserves raw wire bytes (no NBSP spacer leak).
        let utf16_len = raw.encode_utf16().count();
        let via_handler = vcx.update(|w, app| {
            inp.update(app, |i, cx| {
                let mut adj = None;
                i.text_for_range(0..utf16_len, &mut adj, w, cx)
            })
        });
        assert_eq!(via_handler.as_deref(), Some(raw.as_str()), "step {step}");

        // 4. Static fallback & display_for_measure never panic.
        let _ = display_for_measure(&raw);
        for line in split_chip_lines(&raw) {
            for seg in line {
                if let TextSegment::Chip(tok, tone) = seg {
                    let _ = chip_label(tone, tok);
                }
            }
        }

        // 5. Source <-> display mapping is char-boundary-safe and idempotent.
        let (drawn_opt, fresh_shown, _) = build_display(&raw, cached_mark.as_ref(), DEFAULT_SPACER);
        let drawn = drawn_opt.as_deref().unwrap_or(&raw);
        if let Some(sh) = cached_shown.as_ref() {
            assert_eq!(sh.icons().len(), fresh_shown.icons().len(), "step {step}");
        }
        for s in 0..=raw.len() {
            if !raw.is_char_boundary(s) {
                continue;
            }
            let d = fresh_shown.to_display(s);
            assert!(
                d <= drawn.len() && drawn.is_char_boundary(d),
                "step {step}: s={s} -> bad d={d}"
            );
            let s2 = fresh_shown.to_source(d);
            assert!(
                s2 <= raw.len() && raw.is_char_boundary(s2),
                "step {step}: d={d} -> bad s2={s2}"
            );
            if let Some(chip) = fresh_shown.source_around(s) {
                assert!(s2 == chip.start || s2 == chip.end, "step {step}: s={s}");
            } else {
                assert_eq!(s2, s, "step {step}: non-chip s={s} != s2={s2}");
            }
            assert_eq!(
                fresh_shown.to_source(fresh_shown.to_display(s2)),
                s2,
                "step {step}: unstable s2={s2}"
            );
        }
        for d in 0..=drawn.len() {
            let s = raw.floor_char_boundary(fresh_shown.to_source(d));
            let s2 = raw.floor_char_boundary(fresh_shown.to_source(fresh_shown.to_display(s)));
            assert_eq!(s2, s, "step {step}: unstable d={d}");
        }

        // 6. Randomized hover, Open pill, and tooltip positions (never panic or mutate text/caret).
        let hop = hover_rng.bound(10);
        if hop <= 6 {
            let spans = chip_spans(&raw);
            let target_pt = if hop <= 3 && !spans.is_empty() {
                let chip = hover_rng.pick(&spans);
                let rects = vcx.read(|app| inp.read(app).link_rects(&chip.range));
                if let Some(r) = (!rects.is_empty()).then(|| *hover_rng.pick(&rects)) {
                    let fx = (hover_rng.bound(13) as f32 - 1.0) / 10.0;
                    let fy = (hover_rng.bound(13) as f32 - 1.0) / 10.0;
                    gpui::point(r.left() + r.size.width * fx, r.top() + r.size.height * fy)
                } else {
                    gpui::point(px(0.0), px(0.0))
                }
            } else if hop == 4 {
                gpui::point(
                    px((hover_rng.bound(700) as f32) - 40.0),
                    px((hover_rng.bound(400) as f32) - 40.0),
                )
            } else if hop == 5 {
                gpui::point(px(9999.0), px(-999.0))
            } else {
                gpui::point(px(f32::NAN), px(f32::INFINITY))
            };
            vcx.update(|_, app| inp.update(app, |i, cx| i.hover_link(target_pt, cx)));
            let dt_ms = [0u64, 50, 199, 200, 500][hover_rng.bound(5)];
            if dt_ms > 0 {
                vcx.background_executor
                    .advance_clock(std::time::Duration::from_millis(dt_ms));
                vcx.run_until_parked();
            }
        } else if hop == 7 {
            vcx.update(|_, app| inp.update(app, |i, cx| i.leave_link(cx)));
            if hover_rng.bound(2) == 0 {
                vcx.background_executor
                    .advance_clock(std::time::Duration::from_millis(500));
                vcx.run_until_parked();
            }
        }
        let overlays =
            vcx.update(|_, app| inp.update(app, |i, cx| i.render_ref_overlays(&theme, cx)));
        let (pill, tip) = vcx.read(|app| {
            let r = inp.read(app);
            (r.active_pill_snapshot(), r.active_tip_snapshot())
        });
        assert!(overlays.len() <= 2, "step {step}: too many overlays");
        if let Some((target, tok, at)) = pill {
            let at_d = (wings_ui::scale::design(at.x), wings_ui::scale::design(at.y));
            assert!(
                at_d.0.is_finite() && at_d.1.is_finite(),
                "step {step}: non-finite pill {at:?}"
            );
            match target {
                crate::input_link_pill::PillTarget::Url(ref u) => {
                    assert!(tok.starts_with("@url:"), "step {step}: {tok:?}");
                    assert!(
                        u.starts_with("http://") || u.starts_with("https://"),
                        "step {step}: {u:?}"
                    );
                }
                crate::input_link_pill::PillTarget::Session(ref v) => {
                    assert!(tok.starts_with("@session:"), "step {step}: {tok:?}");
                    assert!(!v.trim().is_empty(), "step {step}: empty session pill");
                }
            }
        }
        if let Some((tok, text, at, visible)) = tip {
            let at_d = (wings_ui::scale::design(at.x), wings_ui::scale::design(at.y));
            assert!(
                at_d.0.is_finite() && at_d.1.is_finite(),
                "step {step}: non-finite tip {at:?}"
            );
            assert_eq!(
                chip_title(&tok),
                Some(text.as_str()),
                "step {step}: tip text mismatch"
            );
            if visible {
                assert!(!text.is_empty(), "step {step}: empty visible tip");
            }
        }
        assert_eq!(
            vcx.read(|app| inp.read(app).text().to_owned()),
            raw,
            "step {step}: hover mutated text"
        );
    }
    crate::ref_catalog::reset_for_tests();
}
