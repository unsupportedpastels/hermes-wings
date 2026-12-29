//! Unit tests for pure text-editing operations backing [`crate::input::ComposerInput`].

use gpui::Keystroke;

use super::*;

#[test]
fn utf16_utf8_round_trip_handles_surrogates_and_cjk() {
    let draft = Draft::new("hi🚀世界!".into());
    // "hi" = 2, "🚀" = 4 bytes / 2 UTF-16 units, "世" = 3 bytes / 1 unit
    let rocket_bytes = 2..6;
    assert_eq!(draft.units(rocket_bytes.clone()), 2..4);
    assert_eq!(draft.bytes(2..4), rocket_bytes);
    // Split surrogate rounds down safely without slicing through a char boundary.
    assert_eq!(draft.bytes(3..5), 2..9);
    assert_eq!(&draft.state.text[draft.bytes(4..6)], "世界");
}

#[test]
fn selection_insert_backspace_delete_and_word_delete() {
    let mut draft = Draft::new("hello world foo".into());
    draft.select(6, 11);
    assert!(draft.replace(draft.selection(), "rust", false, None, false));
    assert_eq!(draft.state.text, "hello rust foo");

    draft.select(draft.state.text.len(), draft.state.text.len());
    assert!(delete_backward(&mut draft, true, false, false));
    assert_eq!(draft.state.text, "hello rust ");

    assert!(delete_backward(&mut draft, false, false, false));
    assert_eq!(draft.state.text, "hello rust");

    draft.select(6, 6);
    assert!(delete_forward(&mut draft, true, false));
    assert_eq!(draft.state.text, "hello ");

    let mut multi = Draft::new("first\nsecond".into());
    assert!(delete_backward(&mut multi, false, true, false));
    assert_eq!(multi.state.text, "first\n");
}

#[test]
fn chip_backspace_and_undo_redo_restore_text_and_selection() {
    let mut draft = Draft::new("open @file:src/lib.rs ".into());
    assert!(delete_backward(&mut draft, false, false, true));
    assert_eq!(draft.state.text, "open ");

    assert!(draft.history(false));
    assert_eq!(draft.state.text, "open @file:src/lib.rs ");

    assert!(draft.history(true));
    assert_eq!(draft.state.text, "open ");
}

#[test]
fn sanitize_and_line_bounds_handle_single_and_multiline() {
    assert_eq!(sanitize_for_mode("a\r\nb\rc", false), "a\nb\nc");
    assert_eq!(sanitize_for_mode("a\r\nb\nc", true), "a b c");

    let text = "one\ntwo\nthree";
    assert_eq!(line_bounds(text, 0), 0..3);
    assert_eq!(line_bounds(text, 5), 4..7);
    assert_eq!(line_bounds(text, 10), 8..13);
    assert_eq!(move_vertical_logical(text, 5, -1), 1);
    assert_eq!(move_vertical_logical(text, 5, 1), 9);
}

fn ks(key: &str, modifiers: gpui::Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

fn mods(platform: bool, control: bool, alt: bool, shift: bool) -> gpui::Modifiers {
    gpui::Modifiers {
        platform,
        control,
        alt,
        shift,
        ..gpui::Modifiers::none()
    }
}

#[test]
fn resolve_key_command_covers_macos_and_control_shortcuts() {
    use gpui::Modifiers;

    let cmd = mods(true, false, false, false);
    let ctrl = mods(false, true, false, false);
    let alt = mods(false, false, true, false);
    let shift = mods(false, false, false, true);
    let cmd_shift = mods(true, false, false, true);

    for (m, is_macos) in [(cmd, true), (ctrl, false)] {
        use KeyCommand as K;
        for (key, exp) in [
            ("a", K::SelectAll),
            ("A", K::SelectAll),
            ("c", K::Copy),
            ("x", K::Cut),
            ("v", K::Paste),
            ("z", K::History { redo: false }),
        ] {
            assert_eq!(
                resolve_key_command_for(&ks(key, m), false, is_macos),
                Some(exp)
            );
        }
        // Workspace shortcuts stay unconsumed so they bubble to WingsWorkspace.
        assert_eq!(resolve_key_command_for(&ks("k", m), false, is_macos), None);
        assert_eq!(resolve_key_command_for(&ks("n", m), false, is_macos), None);
    }
    assert_eq!(
        resolve_key_command(&ks("z", cmd_shift), false),
        Some(KeyCommand::History { redo: true })
    );
    assert_eq!(
        resolve_key_command_for(&ks("y", ctrl), false, false),
        Some(KeyCommand::History { redo: true })
    );
    assert_eq!(
        resolve_key_command_for(&ks("y", ctrl), false, true),
        Some(KeyCommand::Yank)
    );
    assert_eq!(
        resolve_key_command(&ks("left", cmd), false),
        Some(KeyCommand::MoveLeft {
            shift: false,
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("right", cmd), false),
        Some(KeyCommand::MoveRight {
            shift: false,
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("left", alt), false),
        Some(KeyCommand::MoveLeft {
            shift: false,
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("right", alt), false),
        Some(KeyCommand::MoveRight {
            shift: false,
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("backspace", alt), false),
        Some(KeyCommand::DeleteBackward {
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("backspace", cmd), false),
        Some(KeyCommand::DeleteBackward {
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("enter", Modifiers::none()), false),
        Some(KeyCommand::Submit)
    );
    assert_eq!(
        resolve_key_command(&ks("enter", shift), false),
        Some(KeyCommand::Newline)
    );
    assert_eq!(
        resolve_key_command(&ks("enter", shift), true),
        Some(KeyCommand::Submit)
    );
    assert_eq!(
        resolve_key_command(&ks("escape", Modifiers::none()), false),
        Some(KeyCommand::Escape)
    );
    assert_eq!(
        resolve_key_command(&ks("home", Modifiers::none()), false),
        Some(KeyCommand::MoveHome {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("end", cmd), false),
        Some(KeyCommand::MoveEnd {
            shift: false,
            doc: true,
        })
    );
}

#[test]
fn select_all_copy_cut_paste_and_separate_paste_undo() {
    let mut draft = Draft::new("hello world".into());
    assert_eq!(draft.selected_text(), None);
    assert_eq!(draft.cut(), None);

    draft.select_all();
    assert_eq!(draft.selected_text(), Some("hello world"));
    assert_eq!(draft.cut().as_deref(), Some("hello world"));
    assert_eq!(draft.state.text, "");

    assert!(paste_text(&mut draft, "line1\r\nline2", false));
    assert_eq!(draft.state.text, "line1\nline2");

    // Single-line paste collapses line endings to spaces.
    draft.select_all();
    assert!(paste_text(&mut draft, "a\r\nb", true));
    assert_eq!(draft.state.text, "a b");

    // Single-char paste must stay a separate undo step from a preceding typing burst.
    let mut burst = Draft::default();
    assert!(burst.replace(0..0, "x", false, None, true));
    assert!(paste_text(&mut burst, "y", false));
    assert_eq!(burst.state.text, "xy");
    assert!(burst.history(false));
    assert_eq!(burst.state.text, "x");
}

#[test]
fn word_jump_line_delete_and_utf8_boundaries_never_panic() {
    // Word jump across ASCII, emoji, and CJK.
    let text = "hi 🚀 世界 foo";
    let mut draft = Draft::new(text.into());
    let mut pos = text.len();
    for _ in 0..8 {
        pos = draft.previous(true);
        assert!(text.is_char_boundary(pos));
        draft.select(pos, pos);
    }
    assert_eq!(pos, 0);
    for _ in 0..8 {
        pos = draft.next(true);
        assert!(text.is_char_boundary(pos));
        draft.select(pos, pos);
    }
    assert_eq!(pos, text.len());

    // Opt+Backspace and Cmd+Backspace on multiline emoji text.
    let mut multi = Draft::new("top\nhey 🚀!".into());
    assert!(delete_backward(&mut multi, false, true, false));
    assert_eq!(multi.state.text, "top\n");
    // Pressing Cmd+Backspace at line start deletes the preceding newline.
    assert!(delete_backward(&mut multi, false, true, false));
    assert_eq!(multi.state.text, "top");

    let mut fwd = Draft::new("abc\ndef".into());
    fwd.select(1, 1);
    assert!(delete_forward(&mut fwd, false, true));
    assert_eq!(fwd.state.text, "a\ndef");

    // Mid-character byte offsets snap down safely on emoji/ZWJ/CJK/combining marks.
    let sample = "a👨‍👩‍👧‍👦e\u{301}🚀世\n下";
    for offset in 0..=sample.len() + 3 {
        let mut d = Draft::new(sample.into());
        d.state.anchor = offset;
        d.state.head = offset.saturating_add(1);
        let sel = d.selection();
        assert!(sample.is_char_boundary(sel.start));
        assert!(sample.is_char_boundary(sel.end));
        let _ = d.selected_text();
        let _ = d.units(offset..offset.saturating_add(2));
        let _ = d.previous(false);
        let _ = d.previous(true);
        let _ = d.next(false);
        let _ = d.next(true);
        let _ = d.word(offset);
        let lb = line_bounds(sample, offset);
        assert!(sample.is_char_boundary(lb.start));
        assert!(sample.is_char_boundary(lb.end));
        assert!(sample.is_char_boundary(move_vertical_logical(sample, offset, -1)));
        assert!(sample.is_char_boundary(move_vertical_logical(sample, offset, 1)));
        d.select(offset, offset);
        let _ = delete_backward(&mut d, false, false, true);
        let _ = delete_forward(&mut d, false, false);
    }

    // Undo during an active reconversion mark drops stale before_mark cleanly.
    let mut ime = Draft::new("🚀".into());
    ime.select(0, "🚀".len());
    assert!(ime.replace(0..4, "かな", true, None, false));
    assert!(ime.history(false));
    assert_eq!(ime.state.text, "🚀");
    assert!(ime.mark.is_none());
}

#[test]
fn masked_byte_mapping_handles_ascii_and_multibyte_utf8() {
    use crate::input_element::{display_to_masked_byte, masked_byte_to_display};

    assert_eq!(masked_byte_to_display("", 0), 0);
    assert_eq!(masked_byte_to_display("", 9), 0);
    assert_eq!(display_to_masked_byte("", 0), 0);
    assert_eq!(display_to_masked_byte("", 6), 0);

    let bullet = '•'.len_utf8();
    let ascii = "abc";
    for (idx, _) in ascii.char_indices() {
        let disp = masked_byte_to_display(ascii, idx);
        assert_eq!(disp, idx * bullet);
        assert_eq!(display_to_masked_byte(ascii, disp), idx);
    }
    assert_eq!(masked_byte_to_display(ascii, 99), 3 * bullet);
    assert_eq!(display_to_masked_byte(ascii, 99), ascii.len());

    // "a" = 1B, "🚀" = 4B, "世" = 3B, "e" = 1B, "\u{301}" = 2B, "!" = 1B
    let sample = "a🚀世e\u{301}!";
    for (char_ix, (byte_ix, _)) in sample.char_indices().enumerate() {
        let disp = masked_byte_to_display(sample, byte_ix);
        assert_eq!(disp, char_ix * bullet);
        assert_eq!(display_to_masked_byte(sample, disp), byte_ix);
        // Mid-bullet display offsets snap down to the same character boundary.
        assert_eq!(display_to_masked_byte(sample, disp + 1), byte_ix);
    }
    assert_eq!(
        masked_byte_to_display(sample, sample.len()),
        sample.chars().count() * bullet
    );
    assert_eq!(
        display_to_masked_byte(sample, sample.chars().count() * bullet),
        sample.len()
    );
    // Mid-emoji byte offsets snap down safely without panicking.
    for mid in 1..5 {
        assert_eq!(masked_byte_to_display(sample, mid), bullet);
    }
}

#[test]
fn masked_mode_blocks_copy_and_cut_and_keeps_select_all_and_paste() {
    let _: fn(&mut ComposerInput, bool) = ComposerInput::set_masked;
    let _: fn(&ComposerInput) -> bool = ComposerInput::is_masked;
    let _: fn(&mut ComposerInput) = ComposerInput::select_all;

    for blocked in [KeyCommand::Copy, KeyCommand::Cut] {
        assert!(command_allowed_when_masked(blocked, false));
        assert!(!command_allowed_when_masked(blocked, true));
    }
    let allowed = [
        KeyCommand::Paste,
        KeyCommand::SelectAll,
        KeyCommand::DeleteBackward {
            word: false,
            line: false,
        },
        KeyCommand::DeleteForward {
            word: false,
            line: false,
        },
        KeyCommand::History { redo: false },
        KeyCommand::History { redo: true },
        KeyCommand::Submit,
    ];
    for cmd in allowed {
        assert!(command_allowed_when_masked(cmd, false));
        assert!(command_allowed_when_masked(cmd, true));
    }

    let mut draft = Draft::new("Old title".into());
    draft.select(2, 5);
    draft.select_all();
    assert_eq!(draft.selection(), 0.."Old title".len());
    assert_eq!(draft.selected_text(), Some("Old title"));

    let paste_fn: fn(&mut ComposerInput, ClipboardItem, &mut Window, &mut Context<ComposerInput>) =
        <ComposerInput as EntityInputHandler>::paste;
    let _ = paste_fn;
    let secret = Draft::new("hi🚀世".into());
    for (r, mask, er, es) in [
        (0..99, false, 0..5, "hi🚀世"),
        (0..99, true, 0..5, "•••••"),
        (0..0, true, 0..0, ""),
        (1..4, true, 1..4, "•••"),
    ] {
        let (adj, out) = draft_text_for_range(&secret, r, mask);
        assert_eq!(
            (adj, out.as_str(), out.encode_utf16().count()),
            (er.clone(), es, er.len())
        );
    }
    let (_, masked_tok) = draft_text_for_range(&Draft::new("sk-secret-123".into()), 0..13, true);
    assert_eq!(masked_tok, "•".repeat(13));
    assert!(!masked_tok.contains("sk") && !masked_tok.contains("secret"));
}

#[test]
fn resolve_key_command_for_macos_readline_vs_non_macos() {
    let ctrl = mods(false, true, false, false);
    let cmd = mods(true, false, false, false);
    let ctrl_shift = mods(false, true, false, true);
    let ctrl_alt = mods(false, true, true, false);

    assert_eq!(
        resolve_key_command_for(&ks("a", ctrl), false, true),
        Some(KeyCommand::MoveHome {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("A", ctrl), false, true),
        Some(KeyCommand::MoveHome {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("e", ctrl), false, true),
        Some(KeyCommand::MoveEnd {
            shift: false,
            doc: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("k", ctrl), false, true),
        Some(KeyCommand::DeleteForward {
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("u", ctrl), false, true),
        Some(KeyCommand::DeleteBackward {
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("w", ctrl), false, true),
        Some(KeyCommand::DeleteBackward {
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command_for(&ks("a", cmd), false, true),
        Some(KeyCommand::SelectAll)
    );
    assert_eq!(resolve_key_command_for(&ks("k", cmd), false, true), None);
    assert_eq!(
        resolve_key_command_for(&ks("a", ctrl_shift), false, true),
        None
    );
    assert_eq!(
        resolve_key_command_for(&ks("a", ctrl_alt), false, true),
        None
    );

    assert_eq!(
        resolve_key_command_for(&ks("a", ctrl), false, false),
        Some(KeyCommand::SelectAll)
    );
    for key in ["e", "k", "u", "w"] {
        assert_eq!(resolve_key_command_for(&ks(key, ctrl), false, false), None);
    }
}

#[test]
fn input_wrapper_and_caret_blink_animation_match_portal_defaults() {
    use std::num::NonZeroUsize;
    use std::time::Duration;

    use gpui::{CursorStyle, FontWeight, Styled};
    use wings_ui::Theme;
    use wings_ui::theme::FONT_BODY;

    use crate::input_element::{
        CARET_BLINK_PERIOD_MS, caret_blink_animation, caret_visible_for_delta, should_blink_caret,
    };

    let mut wrapper = input_wrapper();
    assert_eq!(wrapper.style().text.font_family.as_deref(), Some(FONT_BODY));
    assert_eq!(wrapper.style().text.font_weight, Some(FontWeight(500.0)));
    assert_eq!(wrapper.style().mouse_cursor, Some(CursorStyle::IBeam));

    let anim = caret_blink_animation();
    assert_eq!(anim.duration, Duration::from_millis(CARET_BLINK_PERIOD_MS));
    assert!(!anim.oneshot);
    assert!(!anim.synced);
    assert_eq!(anim.steps, NonZeroUsize::new(2));

    // First frame (`0.0`), `reduce_motion` pause (`0.0`), and non-finite deltas stay visible.
    assert!(caret_visible_for_delta(0.0));
    assert!(caret_visible_for_delta(0.25));
    assert!(!caret_visible_for_delta(0.5));
    assert!(!caret_visible_for_delta(0.99));
    assert!(caret_visible_for_delta(1.0));
    assert!(caret_visible_for_delta(f32::NAN));
    assert!(caret_visible_for_delta(f32::INFINITY));

    assert!(should_blink_caret(true, &(0..0)));
    assert!(should_blink_caret(true, &(3..3)));
    assert!(!should_blink_caret(false, &(0..0)));
    assert!(!should_blink_caret(true, &(1..3)));

    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(theme.composer_prompt_ink(), theme.text_tertiary());
    }
}

#[test]
fn text_layout_matches_invalidates_on_theme_and_weight_change() {
    use std::rc::Rc;

    use gpui::{Font, FontWeight, SharedString, WrappedLine, px};
    use wings_ui::{Theme, theme::FONT_BODY};

    use crate::input_element::{ShapeOptions, VisualRow};

    let base_font = gpui::font(FONT_BODY);
    let base_opts = ShapeOptions {
        single_line: false,
        masked: false,
        wrap_width: Some(px(240.0)),
        font_size: px(14.0),
        line_height: px(20.0),
        font: base_font.clone(),
        theme: Theme::dark(),
        selected_ink: None,
    };
    let layout = TextLayout {
        text: SharedString::new_static("a🚀b"),
        marked_range: None,
        single_line: base_opts.single_line,
        masked: base_opts.masked,
        wrap_width: base_opts.wrap_width,
        font_size: base_opts.font_size,
        line_height: base_opts.line_height,
        font: base_opts.font.clone(),
        theme: base_opts.theme,
        selected_ink: None,
        side: Default::default(),
        lines: Rc::from([WrappedLine::default()]),
        rows: Rc::from(Vec::<VisualRow>::new()),
        shown: Default::default(),
    };
    assert!(layout.matches("a🚀b", &None, &base_opts));
    let mut light = base_opts.clone();
    light.theme = Theme::light();
    assert!(!layout.matches("a🚀b", &None, &light));
    let mut noir = base_opts.clone();
    noir.theme = Theme::noir_dark();
    assert!(!layout.matches("a🚀b", &None, &noir));
    let mut semibold = base_opts.clone();
    semibold.font = Font {
        weight: FontWeight(600.0),
        ..base_font.clone()
    };
    assert!(!layout.matches("a🚀b", &None, &semibold));
    let mut other_family = base_opts.clone();
    other_family.font = Font::default();
    assert!(!layout.matches("a🚀b", &None, &other_family));
    assert_eq!(layout.to_display(3), 1);
    assert_eq!(layout.to_display(99), "a🚀b".len());
}

#[test]
fn build_text_runs_clamps_mid_codepoint_marked_ranges_safely() {
    use gpui::font;
    use wings_ui::Theme;
    use wings_ui::theme::FONT_BODY;

    use crate::input_element::tests::build_text_runs;

    let text = "a🚀世 @file:src/lib.rs";
    let theme = Theme::dark();
    let f = font(FONT_BODY);
    for start in 0..=text.len() + 2 {
        for end in 0..=text.len() + 2 {
            let runs = build_text_runs(
                text,
                f.clone(),
                theme.text_primary(),
                Some(&(start..end)),
                true,
                &theme,
            );
            let mut cursor = 0usize;
            for run in &runs {
                assert!(run.len > 0);
                cursor += run.len;
                assert!(
                    text.is_char_boundary(cursor),
                    "run ended mid-codepoint at {cursor} for mark {start}..{end}"
                );
            }
            assert_eq!(cursor, text.len());
        }
    }
}

#[test]
fn resolve_key_command_covers_enter_variants_multiline_and_selection_ext() {
    let cmd = mods(true, false, false, false);
    let ctrl = mods(false, true, false, false);
    let cmd_shift = mods(true, false, false, true);
    let ctrl_shift = mods(false, true, false, true);
    let alt_shift = mods(false, false, true, true);

    for m in [cmd, ctrl] {
        assert_eq!(
            resolve_key_command(&ks("enter", m), false),
            Some(KeyCommand::Submit)
        );
        assert_eq!(
            resolve_key_command(&ks("enter", m), true),
            Some(KeyCommand::Submit)
        );
    }
    assert_eq!(
        resolve_key_command(&ks("z", ctrl_shift), false),
        Some(KeyCommand::History { redo: true })
    );
    assert_eq!(
        resolve_key_command(&ks("backspace", ctrl), false),
        Some(KeyCommand::DeleteBackward {
            word: true,
            line: false,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("up", cmd), false),
        Some(KeyCommand::MoveUp {
            shift: false,
            doc: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("down", cmd), false),
        Some(KeyCommand::MoveDown {
            shift: false,
            doc: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("left", cmd_shift), false),
        Some(KeyCommand::MoveLeft {
            shift: true,
            word: false,
            line: true,
        })
    );
    assert_eq!(
        resolve_key_command(&ks("right", alt_shift), false),
        Some(KeyCommand::MoveRight {
            shift: true,
            word: true,
            line: false,
        })
    );
    assert_eq!(resolve_key_command(&ks("y", cmd), false), None);

    // DeleteForward at EOL removes the newline separating lines.
    let mut eol = Draft::new("a\nb".into());
    eol.select(1, 1);
    assert!(delete_forward(&mut eol, false, true));
    assert_eq!(eol.state.text, "ab");
}

#[test]
fn paste_clipboard_handles_raster_images_text_precedence_and_guards() {
    use gpui::{ClipboardEntry, Image, ImageFormat};

    type Cb = fn(&'static str, Vec<u8>, &mut gpui::App);
    let _: fn(&mut ComposerInput, Cb) = ComposerInput::set_on_paste_image;
    let img_item = |fmt, bytes: Vec<u8>| ClipboardItem::from(Image::from_bytes(fmt, bytes));

    // Raster PNG/JPEG/WebP/GIF invoke image outcome without mutating draft.
    for (fmt, mime, bytes) in [
        (ImageFormat::Png, "image/png", b"\x89PNG\x01".to_vec()),
        (ImageFormat::Jpeg, "image/jpeg", b"\xff\xd8\xff".to_vec()),
        (ImageFormat::Webp, "image/webp", b"RIFF".to_vec()),
        (ImageFormat::Gif, "image/gif", b"GIF89a".to_vec()),
    ] {
        let mut draft = Draft::new("keep".into());
        let out = paste_clipboard(&mut draft, img_item(fmt, bytes.clone()), false, false);
        assert_eq!(out, Some(PasteOutcome::Image(mime, bytes)));
        assert_eq!(draft.state.text, "keep");
    }

    // Non-empty text wins over accompanying image entries and inserts normally.
    let mut draft = Draft::new("hi ".into());
    let mixed = ClipboardItem {
        entries: vec![
            ClipboardEntry::from("world".to_owned()),
            ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, b"\x89PNG".to_vec())),
        ],
    };
    assert_eq!(
        paste_clipboard(&mut draft, mixed, false, false),
        Some(PasteOutcome::Text(true))
    );
    assert_eq!(draft.state.text, "hi world");

    // Empty string entry alongside PNG still routes the PNG image.
    let empty_text_and_png = ClipboardItem {
        entries: vec![
            ClipboardEntry::from(String::new()),
            ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, b"ok".to_vec())),
        ],
    };
    assert_eq!(
        paste_clipboard(&mut draft, empty_text_and_png, false, false),
        Some(PasteOutcome::Image("image/png", b"ok".to_vec()))
    );

    // Masked and single-line inputs ignore image clipboard payloads.
    for (single, masked) in [(false, true), (true, false), (true, true)] {
        let item = img_item(ImageFormat::Png, b"x".to_vec());
        assert_eq!(paste_clipboard(&mut draft, item, single, masked), None);
    }

    // Unsupported formats and empty payloads are rejected; exact MAX_IMAGE is accepted and
    // oversized images are truncated in place to MAX_IMAGE + 1 so the host can toast.
    use ImageFormat as F;
    let bad = [F::Svg, F::Bmp, F::Tiff, F::Ico, F::Pnm];
    for fmt in bad {
        if cfg!(windows) && fmt == F::Bmp {
            continue; // the app makes a PNG of it there
        }
        let item = img_item(fmt, b"abc".to_vec());
        assert_eq!(paste_clipboard(&mut draft, item, false, false), None);
    }
    let empty = img_item(ImageFormat::Png, Vec::new());
    assert_eq!(paste_clipboard(&mut draft, empty, false, false), None);
    let mut over = vec![0u8; MAX_IMAGE + 64];
    over[0] = 0x89;
    let over_ptr = over.as_ptr();
    assert!(matches!(
        paste_clipboard(&mut draft, img_item(ImageFormat::Png, over), false, false),
        Some(PasteOutcome::Image("image/png", b))
            if b.len() == MAX_IMAGE + 1 && b.as_ptr() == over_ptr && b[0] == 0x89
    ));
    let exact = img_item(ImageFormat::Png, vec![0u8; MAX_IMAGE]);
    assert!(matches!(
        paste_clipboard(&mut draft, exact, false, false),
        Some(PasteOutcome::Image("image/png", b)) if b.len() == MAX_IMAGE
    ));
}

#[test]
fn positive_px_and_placeholder_sanitization_guard_shape_line() {
    use crate::input_element::{positive_px, sanitize_placeholder};
    use gpui::px;
    for bad in [f32::NAN, -f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(positive_px(px(bad), 14.0), px(14.0));
        assert_eq!(positive_px(px(bad), 0.0), px(1.0));
    }
    assert_eq!(positive_px(px(-5.0), 14.0), px(1.0));
    assert_eq!(positive_px(px(0.0), 14.0), px(1.0));
    assert_eq!(positive_px(px(16.0), 14.0), px(16.0));
    assert_eq!(sanitize_placeholder(&"ok".into()).as_ref(), "ok");
    assert_eq!(
        sanitize_placeholder(&"a\r\nb\nc\rd".into()).as_ref(),
        "a b c d"
    );
}

#[test]
fn capture_hide_caret_toggles_and_suppresses_caret_paint() {
    use crate::input_element::{caret_visible_for_delta, should_blink_caret, should_paint_caret};

    struct ResetHideCaret(bool);
    impl Drop for ResetHideCaret {
        fn drop(&mut self) {
            crate::set_capture_hide_caret(self.0);
        }
    }

    let prev = crate::capture_hide_caret();
    let _outer = ResetHideCaret(prev);
    assert!(!prev);
    assert!(should_paint_caret(true, &(0..0), true));
    assert!(!should_paint_caret(false, &(0..0), true));
    assert!(!should_paint_caret(true, &(1..3), true));
    assert!(!should_paint_caret(true, &(0..0), false));

    {
        let _inner = ResetHideCaret(false);
        crate::set_capture_hide_caret(true);
        assert!(crate::capture_hide_caret());
        assert!(!should_paint_caret(true, &(0..0), true));
        assert!(!should_paint_caret(true, &(2..2), true));
        assert!(caret_visible_for_delta(0.0));
        assert!(should_blink_caret(true, &(0..0)));
    }

    assert!(!crate::capture_hide_caret());
    assert!(should_paint_caret(true, &(0..0), true));
}
