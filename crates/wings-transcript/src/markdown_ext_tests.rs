//! Unit tests for extended markdown parsing/rendering and rich non-image attachment cards.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{CursorStyle, IntoElement, Styled, px};
use wings_icons::generated::Icon;
use wings_tokens::generated::radius;
use wings_ui::Theme;

use super::{BlockRenderCtx, render_block, render_blocks, render_inline_node, render_list};
use crate::markdown::ext::{
    build_task_checkbox, callout_style, classify_file_attachment, image_chip_action,
    image_chip_meta, is_safe_image_url, parse_callout_marker, parse_footnote_def,
    parse_footnote_ref, render_image_chip, render_rule, split_task_item,
};
use crate::markdown::{Block, CalloutKind, Inline, parse_inlines, parse_markdown};
use crate::model::{ActionHandler, MessageAttachment, TranscriptAction, TranscriptState};
use crate::view::attachment_thumb::{
    render_attachments_strip_with_images, render_file_attachment_card,
};

fn noop_handler() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn horizontal_rule_is_blank_space() {
    assert_eq!(parse_markdown("---"), vec![Block::Rule]);
    let text = Block::Paragraph(Vec::new());
    let around = [
        crate::markdown_render::collapsed_gap(&text, &Block::Rule),
        crate::markdown_render::collapsed_gap(&Block::Rule, &text),
    ];
    assert_eq!(around, [0.0, 12.0]);
    let mut rule = render_rule();
    assert_eq!(rule.style().background, None);
    assert_eq!(rule.style().size.height, None);
}

#[test]
fn strikethrough_parses_and_skips_single_tilde_and_code_spans() {
    assert_eq!(
        parse_inlines("~~strike~~"),
        vec![Inline::Strikethrough(vec![Inline::Text("strike".into())])]
    );
    assert_eq!(
        parse_inlines("before ~~**bold** and `~~`~~ after"),
        vec![
            Inline::Text("before ".into()),
            Inline::Strikethrough(vec![
                Inline::Bold(vec![Inline::Text("bold".into())]),
                Inline::Text(" and ".into()),
                Inline::Code("~~".into()),
            ]),
            Inline::Text(" after".into()),
        ]
    );
    assert_eq!(
        parse_inlines("~single~"),
        vec![Inline::Text("~single~".into())]
    );
    assert_eq!(
        parse_inlines("`~~code~~`"),
        vec![Inline::Code("~~code~~".into())]
    );
    assert_eq!(
        parse_inlines("~~unclosed"),
        vec![Inline::Text("~~unclosed".into())]
    );
    assert_eq!(parse_inlines("~~~~"), vec![Inline::Text("~~~~".into())]);
    assert_eq!(
        parse_inlines("~~ spaced ~~"),
        vec![Inline::Text("~~ spaced ~~".into())]
    );
    assert_eq!(
        parse_inlines("~~~triple~~~"),
        vec![Inline::Text("~~~triple~~~".into())]
    );
    assert_eq!(
        parse_inlines(r"\~~escaped~~"),
        vec![Inline::Text("~~escaped~~".into())]
    );
    assert_eq!(parse_inlines("~~a~~~"), vec![Inline::Text("~~a~~~".into())]);

    let state = TranscriptState::default();
    let handler = noop_handler();
    let theme = Theme::dark();
    let node = Inline::Strikethrough(vec![Inline::Text("gone".into())]);
    let mut rendered = render_inline_node(&node, "s0", &state, &theme, &handler, None);
    assert!(rendered.style().text.strikethrough.is_some());
    let _ = rendered.into_any_element();
}

#[test]
fn task_list_items_parse_unchecked_checked_and_preserve_plain_bullets() {
    let blocks = parse_markdown("- [ ] a\n- [x] b\n- [X] c\n- plain\n- [ ]nospace\n- [ ] **d**");
    let [Block::BulletList(items)] = blocks.as_slice() else {
        panic!("expected single bullet list, got {blocks:?}");
    };
    assert_eq!(
        split_task_item(&items[0].inlines),
        Some((false, vec![Inline::Text("a".into())]))
    );
    assert_eq!(
        split_task_item(&items[1].inlines),
        Some((true, vec![Inline::Text("b".into())]))
    );
    assert_eq!(
        split_task_item(&items[2].inlines),
        Some((true, vec![Inline::Text("c".into())]))
    );
    assert_eq!(split_task_item(&items[3].inlines), None);
    assert_eq!(split_task_item(&items[4].inlines), None);
    assert_eq!(
        split_task_item(&items[5].inlines),
        Some((false, vec![Inline::Bold(vec![Inline::Text("d".into())])]))
    );
    let empty_task = parse_markdown("- [ ] ");
    let [Block::BulletList(empty_items)] = empty_task.as_slice() else {
        panic!("expected bullet list");
    };
    assert_eq!(
        split_task_item(&empty_items[0].inlines),
        Some((false, vec![]))
    );

    let state = TranscriptState::default();
    let handler = noop_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = build_task_checkbox(false, &theme).into_any_element();
        let _ = build_task_checkbox(true, &theme).into_any_element();
        let _ = render_list("tl", None, items, &state, &theme, &handler, None).into_any_element();
        let _ =
            render_list("ol", Some(1), items, &state, &theme, &handler, None).into_any_element();
    }
}

#[test]
fn callouts_parse_all_five_kinds_and_keep_plain_blockquotes() {
    let cases = [
        ("[!NOTE]", CalloutKind::Note, "NOTE"),
        ("[!tip]", CalloutKind::Tip, "TIP"),
        ("[!Important]", CalloutKind::Important, "IMPORTANT"),
        ("[!WARNING]", CalloutKind::Warning, "WARNING"),
        ("[!caution]", CalloutKind::Caution, "CAUTION"),
    ];
    let state = TranscriptState::default();
    let handler = noop_handler();
    for (tag, expected_kind, expected_label) in cases {
        assert_eq!(parse_callout_marker(tag), Some((expected_kind, "")));
        let md = format!("> {tag}\n> Body text");
        assert_eq!(
            parse_markdown(&md),
            vec![Block::Callout {
                kind: expected_kind,
                blocks: vec![Block::Paragraph(vec![Inline::Text("Body text".into())])],
            }]
        );
        for theme in [Theme::dark(), Theme::light()] {
            let (label, _, accent) = callout_style(expected_kind, &theme);
            assert_eq!(label, expected_label);
            let mut ctx = BlockRenderCtx {
                message_id: "c1",
                code_index: 0,
                state: &state,
                theme: &theme,
                handler: &handler,
                bounds_sink: None,
            };
            let block = Block::Callout {
                kind: expected_kind,
                blocks: vec![Block::Paragraph(vec![Inline::Text("Body".into())])],
            };
            let mut card = render_block(&block, "c", &mut ctx);
            assert_eq!(card.style().border_color, Some(accent));
            assert_eq!(card.style().border_widths.left, Some(px(2.0).into()));
            let _ = card.into_any_element();
        }
    }
    assert_eq!(
        parse_markdown("> [!NOTE] Inline tail"),
        vec![Block::Callout {
            kind: CalloutKind::Note,
            blocks: vec![Block::Paragraph(vec![Inline::Text("Inline tail".into())])],
        }]
    );
    assert_eq!(
        parse_markdown("> [!NOTE]"),
        vec![Block::Callout {
            kind: CalloutKind::Note,
            blocks: vec![],
        }]
    );
    assert!(matches!(
        parse_markdown("> [!UNKNOWN]\n> text").as_slice(),
        [Block::Blockquote(_)]
    ));
    assert!(matches!(
        parse_markdown("> plain quote").as_slice(),
        [Block::Blockquote(_)]
    ));
    assert!(parse_callout_marker("[!NOTE](https://example.com)").is_none());
}

#[test]
fn footnotes_parse_cleanly_and_ignore_unclosed_or_invalid_brackets() {
    assert_eq!(
        parse_inlines("See[^1] and[^note_a]."),
        vec![
            Inline::Text("See".into()),
            Inline::FootnoteRef("1".into()),
            Inline::Text(" and".into()),
            Inline::FootnoteRef("note_a".into()),
            Inline::Text(".".into()),
        ]
    );
    assert_eq!(
        parse_inlines("[^1](https://example.com)"),
        vec![Inline::Link {
            label: "^1".into(),
            url: "https://example.com".into(),
        }]
    );
    for malformed in ["[^", "[^1", "[^]", "[^a b]", "[^a[b]]", "[^a\nb]"] {
        assert_eq!(parse_footnote_ref(malformed, 0), None, "input={malformed}");
        let parsed = parse_inlines(malformed);
        assert!(
            !parsed.iter().any(|n| matches!(n, Inline::FootnoteRef(_))),
            "input={malformed} got={parsed:?}"
        );
    }
    let overlong = format!("[^{}]", "x".repeat(80));
    assert_eq!(parse_footnote_ref(&overlong, 0), None);
    let _ = parse_inlines(&"[^".repeat(256));

    assert_eq!(parse_footnote_def("[^1]: First"), Some(("1", "First")));
    assert_eq!(parse_footnote_def("[^1]:nospace"), None);
    let blocks = parse_markdown("Body[^1].\n\n[^1]: First note\n  continued\n[^2]: Second");
    assert_eq!(
        blocks,
        vec![
            Block::Paragraph(vec![
                Inline::Text("Body".into()),
                Inline::FootnoteRef("1".into()),
                Inline::Text(".".into()),
            ]),
            Block::Footnote {
                id: "1".into(),
                inlines: vec![Inline::Text("First note\ncontinued".into())],
            },
            Block::Footnote {
                id: "2".into(),
                inlines: vec![Inline::Text("Second".into())],
            },
        ]
    );
    let state = TranscriptState::default();
    let _ = render_blocks(&blocks, "fn", &state, &Theme::dark(), |_, _, _| {}).into_any_element();
}

#[test]
fn non_image_attachment_cards_classify_and_render_audio_video_pdf_zip() {
    let cases = [
        (
            "voice.mp3",
            Some("audio"),
            "voice.mp3",
            Some("MP3"),
            None,
            Icon::AudioWaveform,
        ),
        (
            "https://example.com/media/demo.mp4?token=1",
            Some("video"),
            "demo.mp4",
            Some("MP4"),
            None,
            Icon::Play,
        ),
        (
            "/docs/quarterly-report.pdf",
            Some("2.4 MB"),
            "quarterly-report.pdf",
            Some("PDF"),
            Some("2.4 MB"),
            Icon::FileText,
        ),
        (
            "bundle.zip",
            Some("file"),
            "bundle.zip",
            Some("ZIP"),
            None,
            Icon::Archive,
        ),
        (
            "data.bin",
            None,
            "data.bin",
            Some("BIN"),
            None,
            Icon::Paperclip,
        ),
        (
            "Voice memo",
            Some("audio"),
            "Voice memo",
            Some("AUDIO"),
            None,
            Icon::AudioWaveform,
        ),
    ];
    let handler = noop_handler();
    let empty = HashMap::new();
    let mut attachments = Vec::new();
    for (idx, (label, badge, name, ext, size, glyph)) in cases.into_iter().enumerate() {
        let att = MessageAttachment {
            id: format!("att-{idx}"),
            label: label.into(),
            badge: badge.map(str::to_owned),
            is_image: false,
        };
        let meta = classify_file_attachment(&att);
        assert_eq!(meta.name, name, "label={label}");
        assert_eq!(meta.ext_pill.as_deref(), ext, "label={label}");
        assert_eq!(meta.size_label.as_deref(), size, "label={label}");
        assert_eq!(meta.icon, glyph, "label={label}");
        for theme in [Theme::dark(), Theme::light()] {
            let mut card = render_file_attachment_card("m", idx, &att, &theme, &handler);
            assert_eq!(card.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(
                card.style().corner_radii.top_left,
                Some(px(radius::PORTAL_RADIUS_CARD).into())
            );
            assert_eq!(card.style().background, Some(theme.card_inline().into()));
            assert_eq!(card.style().border_color, Some(theme.border_hairline()));
            let _ = card.into_any_element();
        }
        attachments.push(att);
    }
    let _ =
        render_attachments_strip_with_images("m", &attachments, &empty, &Theme::dark(), &handler)
            .into_any_element();
}

#[test]
fn inline_images_parse_validate_urls_and_render_safe_chips() {
    assert_eq!(
        parse_inlines("![diagram](https://example.com/a.png)"),
        vec![Inline::Image {
            alt: "diagram".into(),
            url: "https://example.com/a.png".into(),
        }]
    );
    assert_eq!(
        parse_inlines("See ![🚀 日本語](assets/pic.webp) and ![](http://example.com/b.png?v=1)"),
        vec![
            Inline::Text("See ".into()),
            Inline::Image {
                alt: "🚀 日本語".into(),
                url: "assets/pic.webp".into(),
            },
            Inline::Text(" and ".into()),
            Inline::Image {
                alt: String::new(),
                url: "http://example.com/b.png?v=1".into(),
            },
        ]
    );
    for safe in [
        "https://example.com/a.png",
        "http://example.com/a.png",
        "assets/a.png",
        "./a.png",
        "/images/a.png",
        "a/foo..bar.png",
    ] {
        assert!(is_safe_image_url(safe), "expected safe: {safe}");
    }
    for unsafe_url in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "vbscript:msgbox(1)",
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:text/html,hi",
        "file:///etc/passwd",
        "//evil.example/a.png",
        "../secret.png",
        "a/../b.png",
        "a/%2e%2e/b.png",
        "..%2fsecret.png",
        "..%2Fsecret.png",
        "a/..%5cb.png",
        "a%2f..%5Cb.png",
        r"a\b.png",
        "https://",
        "https://example.com/\x00a.png",
        "?q=1",
    ] {
        assert!(
            !is_safe_image_url(unsafe_url),
            "expected unsafe: {unsafe_url}"
        );
        let raw = format!("![x]({unsafe_url})");
        assert_eq!(
            parse_inlines(&raw),
            vec![Inline::Text(raw.clone())],
            "raw={raw}"
        );
    }
    for malformed in [
        "![alt(",
        "![alt",
        "![alt](",
        "![alt](https://example.com/a.png",
    ] {
        let nodes = parse_inlines(malformed);
        assert!(
            !nodes.iter().any(|n| matches!(n, Inline::Image { .. })),
            "malformed={malformed} got={nodes:?}"
        );
    }
    assert_eq!(
        parse_inlines(r"\![alt](https://example.com/a.png)"),
        vec![
            Inline::Text("!".into()),
            Inline::Link {
                label: "alt".into(),
                url: "https://example.com/a.png".into(),
            },
        ]
    );
    let sample = "See ![🚀 日本語](https://example.com/a.png) end";
    for (idx, _) in sample.char_indices() {
        let _ = parse_markdown(&sample[..idx]);
    }
    assert_eq!(
        image_chip_meta("diagram", "https://example.com/a.png"),
        ("diagram".into(), Some("example.com".into()), true)
    );
    assert_eq!(
        image_chip_meta("", "https://u:p@example.com:8443/dir/a.png"),
        ("a.png".into(), Some("example.com".into()), true)
    );
    assert_eq!(
        image_chip_meta("", "https://example.com/"),
        ("image".into(), Some("example.com".into()), true)
    );
    assert_eq!(
        image_chip_meta("", "assets/shot.png"),
        ("shot.png".into(), Some("PNG".into()), false)
    );
    assert_eq!(
        image_chip_meta("raw", "assets/blob"),
        ("raw".into(), Some("IMG".into()), false)
    );
    assert_eq!(
        image_chip_action("https://example.com/a.png"),
        Some(TranscriptAction::OpenUrlExternal(
            "https://example.com/a.png".into()
        ))
    );
    assert_eq!(image_chip_action("assets/shot.png"), None);
    assert_eq!(image_chip_action("javascript:alert(1)"), None);

    let handler = noop_handler();
    let state = TranscriptState::default();
    let cached = crate::markdown::parse_cache::parse_markdown_cached(sample);
    assert_eq!(cached.len(), 1);
    for theme in [Theme::dark(), Theme::light()] {
        let mut ext_chip = render_image_chip(
            "i",
            "diagram",
            "https://example.com/a.png",
            &theme,
            &handler,
        );
        assert_eq!(
            ext_chip.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(
            ext_chip.style().background,
            Some(theme.card_inline().into())
        );
        assert_eq!(ext_chip.style().border_color, Some(theme.border_hairline()));
        assert_eq!(Rc::strong_count(&handler), 3);
        drop(ext_chip);
        assert_eq!(Rc::strong_count(&handler), 1);

        for non_http in [
            "assets/shot.png",
            "javascript:alert(1)",
            "data:image/svg+xml;base64,PHN2Zz4=",
        ] {
            let mut chip = render_image_chip("i", "x", non_http, &theme, &handler);
            assert_eq!(chip.style().mouse_cursor, None, "url={non_http}");
            assert_eq!(Rc::strong_count(&handler), 1, "url={non_http}");
            drop(chip);
        }
        let _ = render_blocks(&cached, "img", &state, &theme, |_, _, _| {}).into_any_element();
    }
}

fn encode_test_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn resolved_inline_images_render_cached_frames_and_safe_data_urls() {
    use std::sync::Arc;

    use gpui::Overflow;

    use super::media::{
        INLINE_IMAGE_MAX_HEIGHT_PX, INLINE_IMAGE_MAX_WIDTH_PX, INLINE_IMAGE_RADIUS_PX,
        MAX_DATA_IMAGE_CACHE_ENTRIES, build_inline_image_frame, clear_data_image_cache,
        data_image_cache_len, inline_image_max_width, is_safe_data_image_url,
        parse_data_image_header, resolve_inline_image, resolved_image_action,
        try_render_standalone_image,
    };
    use crate::markdown::parse_cache::{clear_caches, markdown_cache_stats, parse_markdown_cached};
    use crate::model::{AttachmentImage, AttachmentImageFormat as Fmt, TranscriptMessage};
    use crate::view::attachment_thumb::{CachedThumbImage, TEST_PNG_1X1, fit_thumbnail_outer_size};

    let png_b64 = encode_test_base64(TEST_PNG_1X1);
    let data_png = format!("data:image/png;base64,{png_b64}");
    let data_upper = format!("DATA:IMAGE/PNG;BASE64,{png_b64}");
    assert!(is_safe_image_url(&data_png));
    assert!(is_safe_image_url(&data_upper));
    for (url, want_fmt, want_badge) in [
        ("data:image/jpeg;base64,AAAA", Fmt::Jpeg, "JPEG"),
        ("data:image/jpg;base64,AAAA", Fmt::Jpeg, "JPEG"),
        ("data:image/webp;base64,AAAA", Fmt::Webp, "WEBP"),
        ("data:image/gif;base64,AAAA", Fmt::Gif, "GIF"),
    ] {
        assert!(is_safe_data_image_url(url), "url={url}");
        let (fmt, badge, _) = parse_data_image_header(url).expect("header");
        assert_eq!((fmt, badge), (want_fmt, want_badge));
    }
    for bad in [
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:text/html;base64,PGI+",
        "data:image/bmp;base64,Qk0=",
        "data:image/png,raw",
        "data:image/png;charset=utf-8;base64,AAAA",
        "data:image/png;base64,",
        "data:image/png;base64,AAA",
        "data:image/png;base64,AAA!",
        "data:image/png;base64,AA=A",
        "data:image/png;base64,AB==",
        "data:image/png;base64,AAABAAB=",
        "data:image/png;base64,====",
        "data:image/png;base64,AA==AAAA",
        "data:image/png;base64,AA\nAA",
    ] {
        assert!(!is_safe_data_image_url(bad), "bad={bad}");
        assert!(!is_safe_image_url(bad), "bad={bad}");
    }
    assert_eq!(
        image_chip_meta("", &data_png),
        ("image".into(), Some("PNG".into()), false)
    );
    assert_eq!(
        image_chip_meta("pixel", &data_png),
        ("pixel".into(), Some("PNG".into()), false)
    );

    let png_att = AttachmentImage {
        format: Fmt::Png,
        bytes: Arc::from(TEST_PNG_1X1),
    };
    let mut state = TranscriptState::default();
    state
        .attachment_images
        .insert("assets/shot.png".into(), png_att.clone());
    state
        .attachment_images
        .insert("https://example.com/direct.png".into(), png_att.clone());
    state
        .attachment_images
        .insert("row-1-media-0".into(), png_att.clone());
    state.messages.push(TranscriptMessage {
        id: "m1".into(),
        attachments: vec![MessageAttachment {
            id: "row-1-media-0".into(),
            label: "https://example.com/attached.png".into(),
            badge: Some("PNG".into()),
            is_image: true,
        }],
        ..TranscriptMessage::default()
    });

    assert!(resolve_inline_image("https://example.com/missing.png", &state).is_none());
    let local = resolve_inline_image("assets/shot.png", &state).expect("local cached");
    assert!(matches!(local.source, CachedThumbImage::Render(_)));
    assert_eq!(local.dims, Some((1, 1)));
    assert_eq!(
        resolved_image_action("assets/shot.png", local.lightbox_key.as_deref()),
        Some(TranscriptAction::OpenAttachment("assets/shot.png".into()))
    );
    let attached =
        resolve_inline_image("https://example.com/attached.png", &state).expect("via attachment");
    assert_eq!(
        resolved_image_action(
            "https://example.com/attached.png",
            attached.lightbox_key.as_deref()
        ),
        Some(TranscriptAction::OpenAttachment("row-1-media-0".into()))
    );
    let direct_http =
        resolve_inline_image("https://example.com/direct.png", &state).expect("direct http");
    assert_eq!(
        resolved_image_action(
            "https://example.com/direct.png",
            direct_http.lightbox_key.as_deref()
        ),
        Some(TranscriptAction::OpenUrlExternal(
            "https://example.com/direct.png".into()
        ))
    );

    let max_w = inline_image_max_width(&state);
    assert_eq!(max_w, INLINE_IMAGE_MAX_WIDTH_PX);
    let (fw, fh) = fit_thumbnail_outer_size(1600, 900, max_w, INLINE_IMAGE_MAX_HEIGHT_PX);
    assert!((fh - 360.0).abs() < 0.01);
    assert!((fw - (1600.0 * (358.0 / 900.0) + 2.0)).abs() < 0.01);

    let handler = noop_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let frame_handler = noop_handler();
        let mut frame = build_inline_image_frame(
            "i",
            "shot",
            "assets/shot.png",
            local.clone(),
            max_w,
            &theme,
            &frame_handler,
        );
        let st = frame.style();
        assert_eq!(st.max_size.height, Some(px(360.0).into()));
        assert_eq!(
            st.corner_radii.top_left,
            Some(px(INLINE_IMAGE_RADIUS_PX).into())
        );
        assert_eq!(st.border_color, Some(theme.border_hairline()));
        assert_eq!(st.border_widths.top, Some(px(1.0).into()));
        assert_eq!(st.overflow.x, Some(Overflow::Hidden));
        assert_eq!(st.mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(Rc::strong_count(&frame_handler), 2);
        drop(frame);
        assert_eq!(Rc::strong_count(&frame_handler), 1);

        let standalone_resolved = [Inline::Image {
            alt: "shot".into(),
            url: "assets/shot.png".into(),
        }];
        assert!(
            try_render_standalone_image(&standalone_resolved, "p", &state, &theme, &handler)
                .is_some()
        );
        let standalone_missing = [Inline::Image {
            alt: "miss".into(),
            url: "https://example.com/missing.png".into(),
        }];
        assert!(
            try_render_standalone_image(&standalone_missing, "p", &state, &theme, &handler)
                .is_none()
        );
        let blocks = parse_markdown(&format!(
            "![shot](assets/shot.png)\n\nSee ![inline]({data_png})."
        ));
        let _ = render_blocks(&blocks, "mix", &state, &theme, |_, _, _| {}).into_any_element();
    }

    // Inline data:image/* decodes synchronously into CachedThumbImage::Render, reuses cache,
    // stays non-clickable when unkeyed, and rejects invalid rasters & animated bombs.
    clear_data_image_cache();
    let empty = TranscriptState::default();
    let d1 = resolve_inline_image(&data_png, &empty).expect("data png resolves");
    let d2 = resolve_inline_image(&data_png, &empty).expect("data png hits cache");
    assert_eq!(d1.dims, Some((1, 1)));
    assert!(d1.lightbox_key.is_none());
    assert_eq!(resolved_image_action(&data_png, None), None);
    let (CachedThumbImage::Render(r1), CachedThumbImage::Render(r2)) = (&d1.source, &d2.source)
    else {
        panic!("expected synchronous RenderImage decode for data:image/png");
    };
    assert!(Arc::ptr_eq(r1, r2));
    let unkeyed_handler = noop_handler();
    let mut unkeyed_frame = build_inline_image_frame(
        "d",
        "",
        &data_png,
        d1,
        max_w,
        &Theme::dark(),
        &unkeyed_handler,
    );
    assert_eq!(unkeyed_frame.style().mouse_cursor, None);
    // The menu and the Download button each hold it.
    assert_eq!(Rc::strong_count(&unkeyed_handler), 3);
    drop(unkeyed_frame);

    // Invalid raster header, GIF-as-PNG MIME mismatch, and animated GIF bombs fall back cleanly.
    assert!(resolve_inline_image("data:image/png;base64,AAAA", &empty).is_none());
    let gif_1x1 = b"GIF89a\x01\x00\x01\x00\x00\x00\x00\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
    let gif_as_png = format!("data:image/png;base64,{}", encode_test_base64(gif_1x1));
    assert!(resolve_inline_image(&gif_as_png, &empty).is_none());
    let mut gif_bomb = b"GIF89a\0\x10\0\x10\0\0\0".to_vec();
    for _ in 0..100 {
        gif_bomb.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
    }
    gif_bomb.push(0x3b);
    let bomb_url = format!("data:image/gif;base64,{}", encode_test_base64(&gif_bomb));
    assert!(resolve_inline_image(&bomb_url, &empty).is_none());

    // Bounded FIFO eviction on data:image cache.
    for idx in 0..(MAX_DATA_IMAGE_CACHE_ENTRIES + 8) {
        let mut fake = b"not-a-png-".to_vec();
        fake.extend_from_slice(&(idx as u32).to_le_bytes());
        let u = format!("data:image/png;base64,{}", encode_test_base64(&fake));
        assert!(resolve_inline_image(&u, &empty).is_none());
    }
    assert!(data_image_cache_len() <= MAX_DATA_IMAGE_CACHE_ENTRIES);
    clear_data_image_cache();

    // parse_cache round-trips inline data:image markdown and counts url bytes.
    clear_caches();
    let short_md = "![p](a.png)";
    let _ = parse_markdown_cached(short_md);
    let short_bytes = markdown_cache_stats().1;
    clear_caches();
    let data_md = format!("![p]({data_png})");
    let parsed_data = parse_markdown_cached(&data_md);
    assert_eq!(parsed_data.len(), 1);
    assert!(markdown_cache_stats().1 > short_bytes);
    clear_caches();
}

#[test]
fn leading_blockquote_keeps_paragraph_top_margin_in_portal_chat() {
    use crate::markdown::{Block, Inline};
    use crate::markdown_render::{BlockRenderCtx, render_sibling_block};
    use crate::model::TranscriptState;
    use gpui::Styled;
    use std::rc::Rc;
    use wings_ui::Theme;

    let quote = Block::Blockquote(vec![Block::Paragraph(vec![Inline::Text("Quoted".into())])]);
    let para = Block::Paragraph(vec![Inline::Text("Plain".into())]);
    let state = TranscriptState::default();
    let theme = Theme::dark();
    let handler: crate::model::ActionHandler = Rc::new(|_, _, _| {});
    let mut ctx = BlockRenderCtx {
        message_id: "m1",
        code_index: 0,
        state: &state,
        theme: &theme,
        handler: &handler,
        bounds_sink: None,
    };
    let mut q_el = render_sibling_block(&quote, None, "q0", &mut ctx);
    assert_eq!(
        q_el.style().margin.top,
        Some(wings_ui::scale::px(crate::markdown_render::PARAGRAPH_GAP_PX).into())
    );
    let mut p_el = render_sibling_block(&para, None, "p0", &mut ctx);
    assert_eq!(p_el.style().margin.top, None);
    let _ = (q_el, p_el);
}
