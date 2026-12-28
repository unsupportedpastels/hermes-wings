use super::*;
use gpui::{
    AlignItems, CursorStyle, Element, ElementId, FontWeight, IntoElement, Overflow, TextOverflow,
    Visibility, WhiteSpace, rgba,
};

fn sample_items() -> Vec<AttachmentChip> {
    vec![
        AttachmentChip {
            id: "img-1".into(),
            label: "dir/sub/sample-preview.png".into(),
            is_image: true,
            size_bytes: 24_576,
            mime: "image/png".into(),
        },
        AttachmentChip {
            id: "doc-1".into(),
            label: "C:\\tmp\\filter-notes.txt".into(),
            is_image: false,
            size_bytes: 64,
            mime: "text/plain".into(),
        },
    ]
}

#[test]
fn attachments_render_in_dark_and_light() {
    let items = sample_items();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_attachments(&items, &theme, |_, _, _| {}).into_any_element();
    }
    assert!((CHIP_LABEL_TRACKING_PX - 0.12).abs() < 1e-6);
    let trk = build_attachment_label_text("sample-preview.png".into());
    assert_eq!(trk.tracking_px(), CHIP_LABEL_TRACKING_PX);
    let _ = trk.into_any_element();
}

#[test]
fn attachment_display_label_strips_directory_prefixes() {
    let cases = [
        ("sample.png", "sample.png"),
        ("dir/sub/sample-preview.png", "sample-preview.png"),
        ("C:\\tmp\\filter-notes.txt", "filter-notes.txt"),
        ("dir/sub/", "sub"),
        ("C:\\tmp\\", "tmp"),
        ("café/日本語/", "日本語"),
        ("/", "/"),
        ("", ""),
    ];
    for (raw, want) in cases {
        assert_eq!(attachment_display_label(raw), want);
    }
}

#[test]
fn attachment_strip_and_slot_match_portal_padding_and_alignment() {
    let items = sample_items();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();

    let p = |v| Some(px(v).into());
    let mut strip = render_attachments_with_handler(&items, &theme, &handler);
    let ss = strip.style();
    let (sp, sg) = (&ss.padding, &ss.gap);
    assert!(sp.top == p(8.0) && sp.right == p(8.0) && sp.bottom.is_none() && sp.left.is_none());
    assert_eq!((sg.width, sg.height), (p(6.0), p(6.0)));
    assert_eq!(ss.align_items, Some(AlignItems::FlexStart));

    let mut slot = wrap_attachments_slot(&items, &theme, &handler);
    let lp = &slot.style().padding;
    assert_eq!((lp.top, lp.bottom), (p(2.0), None));

    let chip_h = 2.0 + 2.0 * ATTACHMENT_CHIP_PAD_Y_PX + THUMB_SIZE_PX;
    let tot = ATTACHMENTS_EMPTY_QUEUE_GAP_PX + ATTACHMENT_STRIP_PAD_TOP_PX + chip_h;
    assert_eq!((chip_h, tot), (46.0, 56.0));
}

#[test]
fn attachment_pill_thumb_and_remove_button_match_portal_tokens() {
    let items = sample_items();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    assert_eq!(ATTACHMENT_CHIP_MAX_WIDTH, 224.0);
    let (p, l, ln) = (
        |v| Some(px(v).into()),
        |v| Some(px(v).into()),
        |v| Some(px(v).into()),
    );

    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let expected_fill = theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5);
        let mut img_pill = build_attachment_pill(0, &items[0], &theme, &handler);
        assert_eq!(
            Element::id(&img_pill),
            Some(ElementId::Name(SharedString::from(
                "composer-attachment-0-img-1"
            )))
        );
        let s = img_pill.style();
        let (pad, br) = (&s.padding, Some(theme.border_hairline()));
        assert_eq!(s.background, Some(expected_fill.into()));
        assert_eq!((s.border_widths.top, s.border_color), (l(1.0), br));
        assert_eq!(s.corner_radii.top_left, l(radius::PORTAL_RADIUS_SURFACE));
        assert!(pad.left == p(8.0) && pad.right == p(8.0));
        assert!(pad.top == p(6.0) && pad.bottom == p(6.0));
        assert_eq!(s.max_size.width, ln(224.0));

        let mut img_thumb = build_attachment_thumb(&items[0], &theme);
        let ts = img_thumb.style();
        let muted = theme.token_color("color-muted", colors::COLOR_MUTED);
        assert_eq!((ts.size.width, ts.size.height), (ln(32.0), ln(32.0)));
        assert_eq!(ts.border_widths.top, l(1.0));
        assert_eq!(ts.corner_radii.top_left, l(radius::PORTAL_RADIUS_FLOATING));
        assert_eq!(ts.background, Some(muted.opacity(THUMB_BG_OPACITY).into()));

        let mut file_thumb = build_attachment_thumb(&items[1], &theme);
        let fs = file_thumb.style();
        assert!(fs.size.width.is_none() && fs.size.height.is_none());
        assert!(fs.border_widths.top.is_none() && fs.background.is_none());

        // Remove badge is 14x14, hidden + invisible at rest, overhanging 4px top/right.
        let mut remove = build_remove_button(
            0,
            &items[0],
            SharedString::from("composer-attachment-0-img-1"),
            &theme,
            &handler,
        );
        assert_eq!(
            Element::id(&remove),
            Some(ElementId::Name(SharedString::from(
                "composer-attachment-remove-0-img-1"
            )))
        );
        assert_eq!(remove.style().size.width, Some(px(14.0).into()));
        assert_eq!(remove.style().size.height, Some(px(14.0).into()));
        assert_eq!(remove.style().visibility, Some(Visibility::Hidden));
        assert_eq!(remove.style().opacity, Some(0.0));
        assert_eq!(remove.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(remove.style().margin.top, Some(px(-4.0).into()));
        assert_eq!(remove.style().margin.left, Some(px(-10.0).into()));
        // The pill itself opens the attachment.
        assert_eq!(Rc::strong_count(&handler), 3);
        drop(remove);
        assert_eq!(Rc::strong_count(&handler), 2);

        // Shifting chip 1 to index 0 produces distinct ElementIds from chip 0.
        let shifted = build_remove_button(
            0,
            &items[1],
            SharedString::from("composer-attachment-0-doc-1"),
            &theme,
            &handler,
        );
        assert_eq!(
            Element::id(&shifted),
            Some(ElementId::Name(SharedString::from(
                "composer-attachment-remove-0-doc-1"
            )))
        );
        drop(shifted);

        let mut label = build_attachment_label("very-long-attachment-filename.png".into(), &theme);
        assert_eq!(label.style().min_size.width, Some(px(0.0).into()));
        assert_eq!(label.style().overflow.x, Some(Overflow::Hidden));
        assert_eq!(label.style().text.white_space, Some(WhiteSpace::Nowrap));
        assert!(matches!(
            label.style().text.text_overflow,
            Some(TextOverflow::Truncate(_))
        ));
        assert_eq!(label.style().text.font_weight, Some(FontWeight(500.0)));

        let mut tip = attachment_tooltip_surface(items[0].label.clone().into(), &theme);
        assert_eq!(tip.style().background, Some(theme.floating().into()));
        assert_eq!(tip.style().border_color, Some(theme.border_floating()));
        assert_eq!(
            tip.style().text.font_family.as_deref(),
            Some(wings_ui::theme::FONT_BODY)
        );
        assert_eq!(tip.style().text.font_weight, Some(FontWeight(500.0)));
        assert_eq!(tip.style().text.white_space, Some(WhiteSpace::Nowrap));
        let _ = tip.into_any_element();
    }
}

const TEST_PNG_1X1: [u8; 70] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 176, 110, 250, 246, 31, 0,
    5, 98, 2, 179, 64, 188, 197, 79, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn decode_attachment_preview_validates_format_bounds_and_pixels() {
    let decoded =
        decode_attachment_preview(ImageFormat::Png, &TEST_PNG_1X1).expect("decode valid png");
    let sz = decoded.size(0);
    assert_eq!((i32::from(sz.width), i32::from(sz.height)), (1, 1));
    assert_eq!(decoded.as_bytes(0), Some(&[246, 130, 59, 255][..]));
    assert!(decode_attachment_preview(ImageFormat::Png, b"").is_none());
    assert!(decode_attachment_preview(ImageFormat::Png, b"not-a-png").is_none());
    assert!(decode_attachment_preview(ImageFormat::Svg, b"<svg/>").is_none());
    assert!(decode_attachment_preview(ImageFormat::Pnm, b"P6\n1 1\n255\n\0\0\0").is_none());
}

#[test]
fn preview_cache_is_bounded_fifo_and_thumb_renders_cached_image() {
    let decoded =
        decode_attachment_preview(ImageFormat::Png, &TEST_PNG_1X1).expect("decode valid png");
    let mut cache = PreviewCache::default();
    cache.insert("", Arc::clone(&decoded));
    assert!(cache.entries.is_empty());
    for i in 0..=MAX_PREVIEW_CACHE_ENTRIES {
        cache.insert(&format!("k-{i}"), Arc::clone(&decoded));
    }
    assert_eq!(cache.entries.len(), MAX_PREVIEW_CACHE_ENTRIES);
    assert!(cache.get("k-0").is_none());
    assert!(
        cache
            .get(&format!("k-{MAX_PREVIEW_CACHE_ENTRIES}"))
            .is_some()
    );
    cache.insert("k-1", Arc::clone(&decoded));
    assert_eq!(cache.order.len(), MAX_PREVIEW_CACHE_ENTRIES);
    cache.remove("k-1");
    assert!(cache.get("k-1").is_none());
    assert_eq!(cache.order.len(), MAX_PREVIEW_CACHE_ENTRIES - 1);

    let key = "w40-attach-thumb-unit";
    set_attachment_preview(key, Arc::clone(&decoded));
    assert!(attachment_preview("").is_none());
    assert!(attachment_preview(key).is_some());
    let mut thumb_img = build_attachment_thumb_image(decoded);
    let (ts, full) = (thumb_img.style(), Some(gpui::relative(1.0).into()));
    let inner_r = Some(px(THUMB_INNER_RADIUS_PX).into());
    assert_eq!((ts.size.width, ts.size.height), (full, full));
    assert_eq!(ts.corner_radii.top_left, inner_r);
    let theme = Theme::dark();
    let chip = AttachmentChip {
        id: key.into(),
        label: "sample-preview.png".into(),
        is_image: true,
        size_bytes: 70,
        mime: "image/png".into(),
    };
    let _ = build_attachment_thumb(&chip, &theme).into_any_element();
    let mut file_chip = build_attachment_thumb(
        &AttachmentChip {
            is_image: false,
            ..chip
        },
        &theme,
    );
    assert_eq!(file_chip.style().size.width, None);
    clear_attachment_preview(key);
    assert!(attachment_preview(key).is_none());
}

#[test]
fn solid_1x1_preview_uses_decoded_bgra_fill_and_skips_other_images() {
    let px_rgba = |b| rgba(u32::from_be_bytes(b));
    let one = decode_attachment_preview(ImageFormat::Png, &TEST_PNG_1X1).expect("1x1 png");
    let color = solid_1x1_preview_color(&one).expect("solid 1x1 color");
    assert_eq!(color, px_rgba([59, 130, 246, 255]));
    let rt = Rgba::from(gpui::Hsla::from(color));
    let u = |v: f32| (v * 255.0).round() as u8;
    assert_eq!((u(rt.r), u(rt.g), u(rt.b), u(rt.a)), (59, 130, 246, 255));
    let mut fill = build_attachment_thumb_solid(color);
    let (s, full) = (fill.style(), Some(gpui::relative(1.0).into()));
    assert_eq!((s.size.width, s.size.height), (full, full));
    let r = Some(px(THUMB_INNER_RADIUS_PX).into());
    assert_eq!(
        (s.corner_radii.top_left, &s.background),
        (r, &Some(color.into()))
    );
    let a_png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xe0\x12\x91k\0\0\x01%\0\xbd\xeeF9\x1e\0\0\0\0IEND\xaeB`\x82";
    let alpha = decode_attachment_preview(ImageFormat::Png, a_png).expect("alpha png");
    let want_a = Some(px_rgba([10, 20, 30, 128]));
    assert_eq!(solid_1x1_preview_color(&alpha), want_a);
    let gif = b"GIF89a\x01\0\x01\0\x80\0\0\xff\0\0\0\xff\0!\xf9\x04\0\n\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0!\xf9\x04\0\n\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02L\x01\0;";
    let anim = decode_attachment_preview(ImageFormat::Gif, gif).expect("2-frame gif");
    assert!(anim.frame_count() == 2 && solid_1x1_preview_color(&anim).is_none());
    for raw in [b"P6\n2 1\n255\n123456", b"P6\n1 2\n255\n123456"] {
        let pnm = Image::from_bytes(ImageFormat::Pnm, raw.to_vec());
        let img = pnm.to_image_data(empty_svg_renderer()).expect("pnm");
        assert!(solid_1x1_preview_color(&img).is_none());
    }
}

#[test]
fn image_and_file_chips_both_bind_preview_action() {
    let items = sample_items();
    let theme = Theme::dark();
    let (_, actions) = crate::model::record_click_actions(|| {
        let _ = render_attachments(&items, &theme, |_, _, _| {});
    });
    assert!(actions.contains(&ComposerAction::PreviewAttachment("img-1".into())));
    // Non-image chips also preview (opened in the Files panel by attachment_view_glue::preview).
    assert!(actions.contains(&ComposerAction::PreviewAttachment("doc-1".into())));
    assert!(actions.contains(&ComposerAction::RemoveAttachment("img-1".into())));
    assert!(actions.contains(&ComposerAction::RemoveAttachment("doc-1".into())));
}

#[test]
fn preview_cache_deduplicates_shared_arc_bytes_and_enforces_byte_cap() {
    let mut pam =
        b"P7\nWIDTH 128\nHEIGHT 128\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
    pam.resize(pam.len() + 128 * 128 * 4, 255);
    let tile = Image::from_bytes(ImageFormat::Pnm, pam)
        .to_image_data(empty_svg_renderer())
        .expect("128x128 tile");
    let mut cache = PreviewCache::default();
    cache.insert("dup-1", Arc::clone(&tile));
    cache.insert("dup-2", Arc::clone(&tile));
    assert_eq!(cache.unique_bytes(), 128 * 128 * 4);
    cache.remove("dup-1");
    assert!(cache.get("dup-2").is_some());
    assert_eq!(cache.unique_bytes(), 128 * 128 * 4);
    cache.remove("dup-2");
    assert_eq!(cache.unique_bytes(), 0);
}
