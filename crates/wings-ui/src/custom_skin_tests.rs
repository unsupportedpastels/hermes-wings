use gpui::{Rgba, rgb};

use super::*;
use crate::theme::{hsla_from_u32, rgba_from_u32};

fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> {
    move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn painted(palette: &CustomSkinPalette, token: &str) -> Option<u32> {
    crate::theme_seeds::SkinSeeds::from(*palette).token(token, crate::PortalAccent::Blue)
}

#[test]
fn token_bases_and_strict_hex_validation() {
    assert_eq!((BLACK, PURE_WHITE), ([0, 0, 0], [255, 255, 255]));
    assert_eq!(LIGHT_SELECTION_BASE, [0xf2, 0xf2, 0xf2]);
    assert_eq!(DARK_SELECTION_BASE, [0x0b, 0x0b, 0x24]);
    for ok in ["#ae77ff", "#AE77FF", "#000000", "#9aBcDe"] {
        assert!(is_custom_accent(ok));
    }
    assert_eq!(parse_hex_rgb("#Ae77fF"), Some([0xae, 0x77, 0xff]));
    assert_eq!(normalize_hex("#AE77FF").as_deref(), Some("#ae77ff"));
    for p in crate::theme::PortalAccent::ALL {
        assert!(!is_custom_accent(p.name()));
    }
    let bad = "|#|#fff|#ffff|#12345|#1234567|#ffffffff|ffffff|ae77ff| #ae77ff|#ae77ff |#ae77ff\n|\t#ae77ff|#ae77f\n|#ae77fg|#ae77f\u{00e9}|#\u{ff21}\u{ff25}77ff|chartreuse|##ae77ff";
    for s in bad.split('|') {
        assert!(!is_custom_accent(s) && parse_hex_rgb(s).is_none(), "{s:?}");
        assert!(normalize_hex(s).is_none() && CustomAccentTokens::from_hex(s).is_none());
    }
}

#[test]
fn portal_accent_cases_and_contrast_floor() {
    let vectors = [
        ("#000000", "#ffffff", "#000000", "#8c8c8c"),
        ("#757575", "#ffffff", "#5e5e5e", "#989898"),
        ("#767676", "#000000", "#5e5e5e", "#989898"),
        ("#888888", "#000000", "#5f5f5f", "#a0a0a0"),
        ("#ffffff", "#000000", "#666666", "#ffffff"),
        ("#ff0000", "#000000", "#b30000", "#ff5959"),
        ("#ae77ff", "#000000", "#714da6", "#ba8bff"),
        ("#0053fd", "#ffffff", "#004be4", "#598ffe"),
    ];
    for (hex, on, light, dark) in vectors {
        let t = CustomAccentTokens::from_hex(hex).expect("valid");
        assert_eq!(format_hex(t.fill), hex);
        assert_eq!(format_hex(t.on), on);
        assert_eq!(format_hex(t.light), light);
        assert_eq!(format_hex(t.dark), dark);
        let l_sel = mix_srgb(LIGHT_SELECTION_BASE, t.fill, LIGHT_SELECTION_MIX);
        let d_sel = mix_srgb(DARK_SELECTION_BASE, t.fill, DARK_SELECTION_MIX);
        assert!(contrast_ratio(t.light, l_sel) >= 5.0, "{hex}");
        assert!(contrast_ratio(t.dark, d_sel) >= 5.0, "{hex}");
    }
}

#[test]
fn shared_color_mix_contrast_and_ladders() {
    assert_eq!(mix_srgb(BLACK, PURE_WHITE, 0.5), [0x80, 0x80, 0x80]);
    assert_eq!(mix_srgb([255, 0, 0], [0, 0, 255], 0.0), [255, 0, 0]);
    assert_eq!(mix_srgb([255, 0, 0], [0, 0, 255], 1.0), [0, 0, 255]);
    assert!((contrast_ratio(BLACK, PURE_WHITE) - 21.0).abs() < 1e-6);
    assert!((contrast_ratio(PURE_WHITE, PURE_WHITE) - 1.0).abs() < 1e-6);
    assert!((relative_luminance(PURE_WHITE) - 1.0).abs() < 1e-6);
    assert!(relative_luminance(BLACK).abs() < 1e-6);

    let green = [0x4f, 0x9e, 0x5e];
    assert_eq!(readable_on(green, &[BLACK, PURE_WHITE]), BLACK);
    assert_eq!(readable_ink(green), DESKTOP_INK_DARK);
    assert_eq!(readable_ink([0x10, 0x10, 0x14]), PURE_WHITE);
    assert_eq!(readable_on(BLACK, &[]), PURE_WHITE);
    assert_eq!(readable_on(BLACK, &[PURE_WHITE, [1, 1, 1]]), PURE_WHITE);
    assert_eq!(readable_on(BLACK, &[[2, 2, 2], [2, 2, 2]]), [2, 2, 2]);

    assert_eq!(
        format_hex(ensure_contrast([0xcb, 0xa6, 0xf7], PURE_WHITE, 7.0, 0.2)),
        "#514263"
    );
    assert_eq!(
        format_hex(ensure_contrast(
            [0x3a, 0x3a, 0x5c],
            [0x10, 0x10, 0x14],
            4.5,
            0.05
        )),
        "#7f7f95"
    );
    assert_eq!(
        ensure_contrast([0x3d, 0x2f, 0x13], PURE_WHITE, 3.9, 0.2),
        [0x3d, 0x2f, 0x13]
    );
    let gray = [0x77, 0x77, 0x77];
    let def = ensure_contrast(gray, PURE_WHITE, 4.5, 0.2);
    for bad in [
        0.0,
        -0.2,
        f64::NAN,
        f64::INFINITY,
        f64::MIN_POSITIVE,
        0.0009,
    ] {
        assert_eq!(ensure_contrast(gray, PURE_WHITE, 4.5, bad), def);
    }
    assert_eq!(ensure_contrast(gray, PURE_WHITE, 4.5, 25.0), BLACK);
    let fine = ensure_contrast(gray, PURE_WHITE, 4.5, 0.001);
    assert_ne!(fine, def);
    assert!(contrast_ratio(fine, PURE_WHITE) >= 4.5);
}

#[test]
fn wcag_boundaries_and_hsla_round_trip() {
    let l10 = relative_luminance([10, 10, 10]);
    let l11 = relative_luminance([11, 11, 11]);
    assert!((l10 - (10.0 / 255.0) / 12.92).abs() < 1e-12);
    assert!((l11 - (((11.0_f64 / 255.0) + 0.055) / 1.055).powf(2.4)).abs() < 1e-12);
    assert_eq!(
        CustomAccentTokens::from_rgb([0x75, 0x75, 0x75]).on,
        PURE_WHITE
    );
    assert_eq!(CustomAccentTokens::from_rgb([0x76, 0x76, 0x76]).on, BLACK);
    assert_eq!(readable_ink([0x76, 0x76, 0x76]), PURE_WHITE);
    assert_eq!(readable_ink([0x7c, 0x7c, 0x7c]), DESKTOP_INK_DARK);

    let samples = [
        [0, 0, 0],
        [255, 255, 255],
        [0xae, 0x77, 0xff],
        [0, 0x53, 0xfd],
        [0xf2, 0x7d, 0x0c],
    ];
    for c in samples {
        let t = CustomAccentTokens::from_rgb(c);
        let hex24 = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        assert_eq!(t.fill_rgba(), rgb(hex24));
        assert_eq!(t.fill_rgba(), rgba_from_u32(pack_rgb(c)));
        assert_eq!(t.fill_hsla(), hsla_from_u32(pack_rgb(c)));
        for (ch, hsla, rgba) in [
            (t.fill, t.fill_hsla(), t.fill_rgba()),
            (t.on, t.on_hsla(), t.on_rgba()),
            (t.light, t.light_hsla(), t.light_rgba()),
            (t.dark, t.dark_hsla(), t.dark_rgba()),
        ] {
            assert_eq!((rgb_to_hsla(ch), rgb_to_rgba(ch)), (hsla, rgba));
            let back: Rgba = hsla.into();
            assert!(((back.r * 255.0).round() as i32 - i32::from(ch[0])).abs() <= 1);
            assert!(((back.g * 255.0).round() as i32 - i32::from(ch[1])).abs() <= 1);
            assert!(((back.b * 255.0).round() as i32 - i32::from(ch[2])).abs() <= 1);
            assert!((back.a - 1.0).abs() < 1e-6);
        }
    }
}

#[test]
fn skin_normalization_validation_and_palette() {
    assert_eq!(
        normalize_skin_hex("  #abc  ", BLACK),
        Some([0xaa, 0xbb, 0xcc])
    );
    assert_eq!(
        normalize_skin_hex("1a2B3c", BLACK),
        Some([0x1a, 0x2b, 0x3c])
    );
    assert_eq!(normalize_skin_hex("#f008", BLACK), Some([0x88, 0x00, 0x00]));
    assert_eq!(
        normalize_skin_hex("#ffffff80", [0x10, 0x20, 0x30]),
        Some([136, 144, 152])
    );
    for bad in "|#|#12|#12345|#1234567|#123456789|rgb(1,2,3)|#zzzzzz".split('|') {
        assert_eq!(normalize_skin_hex(bad, BLACK), None);
    }
    assert_eq!(validate_skin_name("  neon  "), Some("neon"));
    for bad in ["", "   ", "bad\nname", "bad\0name", &"a".repeat(129)] {
        assert_eq!(validate_skin_name(bad), None);
    }
    assert_eq!(
        validate_skin_name(&"a".repeat(128)).map(str::len),
        Some(128)
    );

    let neon = CustomSkinPalette::from_lookup(lookup(&[
        ("background", "#101020"),
        ("ui_accent", "#ff33aa"),
        ("banner_text", "#eeeeee"),
        ("ui_error", "#ff5566"),
    ]));
    assert!(neon.is_dark);
    assert_eq!(
        (neon.background, neon.foreground, neon.destructive),
        (0x1010_20ff, 0xeeee_eeff, 0xff55_66ff)
    );
    assert_eq!(
        (neon.ring, neon.midground, neon.composer_ring),
        (neon.primary, neon.primary, neon.primary)
    );
    assert_eq!(painted(&neon, "--portal-surface-stage"), Some(0x1010_20ff));
    assert_eq!(
        painted(&neon, "portal-surface-stage-veil"),
        Some(0x1010_20eb)
    );
    assert_eq!(
        painted(&neon, "portal-surface-stage-veil-conversation"),
        Some(0x1010_20f5)
    );
    assert_eq!(painted(&neon, "portal-surface-tint"), Some(0));
    assert_eq!(painted(&neon, "unknown-token"), None);

    let status = CustomSkinPalette::from_lookup(lookup(&[("status_bar_bg", "#0b0b0b")]));
    assert_eq!(status.background, 0x0b0b_0bff);
    let dark = CustomSkinPalette::from_lookup(lookup(&[("banner_text", "#eeeeee")]));
    assert!(
        dark.is_dark && dark.background == 0x1414_14ff && naive_luminance([0x14, 0x14, 0x14]) < 0.4
    );
    let empty = CustomSkinPalette::from_lookup(lookup(&[]));
    assert!(!empty.is_dark && empty.background == 0xf7f7_f8ff && empty.foreground == 0x1616_16ff);
    assert_eq!(empty.destructive, 0xe255_63ff);
}

#[test]
fn brand_tokens_omitted_bom_trimmed_and_rendered_mode() {
    assert_eq!(
        normalize_skin_hex("\u{FEFF}#abc", BLACK),
        Some([0xaa, 0xbb, 0xcc])
    );
    assert_eq!(
        normalize_skin_hex("#abc\u{FEFF}", BLACK),
        Some([0xaa, 0xbb, 0xcc])
    );
    assert_eq!(
        normalize_skin_hex("\u{FEFF} #abc \u{FEFF}", BLACK),
        Some([0xaa, 0xbb, 0xcc])
    );
    assert_eq!(normalize_skin_hex("#\u{FEFF}abc", BLACK), None);

    let neon = CustomSkinPalette::from_lookup(lookup(&[
        ("background", "#101020"),
        ("ui_accent", "#ff33aa"),
        ("banner_text", "#eeeeee"),
    ]));
    assert_eq!(painted(&neon, "color-primary"), Some(neon.primary));
    assert_eq!(
        painted(&neon, "color-primary-foreground"),
        Some(neon.primary_foreground)
    );

    let mid = CustomSkinPalette::from_lookup(lookup(&[("background", "#707070")]));
    assert!(!mid.is_dark && mid.rendered_is_dark());
    let mid_hi = CustomSkinPalette::from_lookup(lookup(&[("background", "#7f7f7f")]));
    assert!(!mid_hi.is_dark && mid_hi.rendered_is_dark());
    let light_lo = CustomSkinPalette::from_lookup(lookup(&[("background", "#808080")]));
    assert!(!light_lo.is_dark && !light_lo.rendered_is_dark());
    assert!(neon.rendered_is_dark());
}
