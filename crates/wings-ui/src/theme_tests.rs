use super::*;
use std::collections::HashSet;
use wings_tokens::generated::skins;

fn approx_eq(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

fn hsla_to_rgba_bytes(color: Hsla) -> [u8; 4] {
    let rgba: Rgba = color.into();
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a)]
}

#[test]
fn dark_and_light_tokens_are_distinct() {
    let dark = Theme::dark();
    let light = Theme::light();

    assert!(dark.is_dark());
    assert!(!light.is_dark());
    assert_eq!(dark.skin(), ThemeSkin::Portal);
    assert_eq!(light.skin(), ThemeSkin::Portal);
    assert_ne!(dark.canvas(), light.canvas());
    assert_ne!(dark.stage(), light.stage());
    assert_ne!(dark.floating(), light.floating());
    assert_ne!(dark.elevated(), light.elevated());
    assert_ne!(dark.text_primary(), light.text_primary());
    assert_ne!(dark.text_secondary(), light.text_secondary());
    assert_ne!(dark.border_floating_menu(), light.border_floating_menu());
    assert_ne!(dark.scrim(), light.scrim());
    assert_ne!(dark.sidebar_background(), light.sidebar_background());
    assert_ne!(dark.composer_fill(), light.composer_fill());
    assert_ne!(dark.scrollbar_thumb(), light.scrollbar_thumb());
    assert_eq!(dark.shadow_floating().len(), 1);
    assert_eq!(light.shadow_floating().len(), 2);
    assert_eq!(dark.shadow_workspace().len(), 2);
    assert_eq!(light.shadow_workspace().len(), 1);
    assert_eq!(dark.canvas(), hsla_from_u32(0x0606_0aff));
    assert_eq!(
        dark.canvas(),
        hsla_from_u32(colors::PORTAL_ARTWORK_GROUND_VANILLA.dark)
    );
    assert_eq!(light.canvas(), hsla_from_u32(0xf2f2_f2ff));
    assert!(approx_eq(dark.opacity_disabled(), 0.4));
}

#[test]
fn theme_skin_slug_label_and_cycle_round_trip() {
    assert_eq!(ThemeSkin::default(), ThemeSkin::Portal);
    assert_eq!(
        ThemeSkin::ALL.map(|s| s.slug()),
        skins::SKIN_NAMES,
        "ThemeSkin::ALL must match generated SKIN_NAMES"
    );
    assert!(!ThemeSkin::Portal.is_custom_skin());
    assert!(ThemeSkin::Noir.is_custom_skin());
    assert!(ThemeSkin::Mono.is_custom_skin());
    assert_eq!(ThemeSkin::Portal.palette(), None);
    assert!(ThemeSkin::Noir.palette().is_some());
    assert!(ThemeSkin::Mono.palette().is_some());

    for (skin, slug, label, next) in [
        (ThemeSkin::Portal, "portal", "Portal", ThemeSkin::Noir),
        (ThemeSkin::Noir, "noir", "Noir", ThemeSkin::Mono),
        (ThemeSkin::Mono, "mono", "Mono", ThemeSkin::Portal),
    ] {
        assert_eq!(skin.slug(), slug);
        assert_eq!(skin.label(), label);
        assert_eq!(ThemeSkin::from_slug(slug), Some(skin));
        assert_eq!(skin.cycle(), next);
        assert_eq!(skin.next(), next);
    }
    assert_eq!(ThemeSkin::from_slug("unknown"), None);
    assert_eq!(ThemeSkin::from_slug("Noir"), None);

    let mut theme = Theme::default();
    assert_eq!(theme.skin(), ThemeSkin::Portal);
    theme.set_skin(ThemeSkin::Noir);
    assert_eq!(theme.skin(), ThemeSkin::Noir);
    assert_eq!(theme.with_skin(ThemeSkin::Mono).skin(), ThemeSkin::Mono);
}

#[test]
fn noir_and_mono_skins_resolve_generated_neutral_palettes() {
    let noir = Theme::dark().with_skin(ThemeSkin::Noir);
    assert_eq!(noir.canvas(), hsla_from_u32(0x0000_00ff));
    assert_eq!(noir.stage(), hsla_from_u32(0x0909_0bff));
    assert_eq!(noir.sidebar_background(), hsla_from_u32(0x0909_0bff));
    assert_eq!(noir.sidebar_panel_background(), hsla_from_u32(0x0909_0bff));
    assert_eq!(noir.card(), hsla_from_u32(0x1212_14ff));
    assert_eq!(noir.overview_card(), hsla_from_u32(0x1212_14ff));
    assert_eq!(noir.elevated(), hsla_from_u32(0x1515_17ff));
    assert_eq!(noir.floating(), hsla_from_u32(0x1515_17ff));
    assert_eq!(noir.composer_fill(), hsla_from_u32(0x1515_17ff));
    assert_eq!(noir.text_primary(), hsla_from_u32(0xf5f5_f5ff));
    assert_eq!(noir.text_secondary(), hsla_from_u32(0xf5f5_f5b3));
    assert_eq!(noir.text_muted(), hsla_from_u32(0xf5f5_f5a3));
    assert_eq!(noir.text_chrome(), hsla_from_u32(0xf5f5_f599));
    assert_eq!(noir.border_hairline(), hsla_from_u32(0xf5f5_f51a));
    assert_eq!(noir.border_divider(), hsla_from_u32(0xf5f5_f51a));
    assert_eq!(noir.border_control(), hsla_from_u32(0xf5f5_f52e));
    assert_eq!(noir.border_field(), hsla_from_u32(0xf5f5_f53d));
    assert_eq!(noir.border_strong(), hsla_from_u32(0xf5f5_f547));
    assert_eq!(noir.chrome(), hsla_from_u32(0xf5f5_f50d));
    assert_eq!(noir.nav_fill_hover(), hsla_from_u32(0xf5f5_f50d));
    assert_eq!(noir.nav_fill_selected(), hsla_from_u32(0xf5f5_f51a));
    assert_eq!(noir.sidebar_hover(), hsla_from_u32(0xf5f5_f50a));
    assert_eq!(noir.sidebar_row_selected(), hsla_from_u32(0xf5f5_f51a));
    assert_eq!(noir.sidebar_row_selected_rule(), hsla_from_u32(0xf5f5_f52e));
    assert_eq!(noir.switch_track(false), hsla_from_u32(0xf5f5_f524));
    assert_eq!(noir.switch_thumb(false), hsla_from_u32(0xf5f5_f5ff));
    // Brand tile stays Portal cobalt blue (unoverridden in noir::OVERRIDES).
    assert_eq!(noir.brand(), hsla_from_u32(0x0000_f2ff));
    // Non-blue accent keeps its own brand hover while sidebar selection stays neutral.
    let noir_red = noir.with_accent(PortalAccent::Red);
    assert_eq!(noir_red.brand(), hsla_from_u32(0xc40d_0dff));
    assert_ne!(noir_red.brand_hover(), noir.brand_hover());
    assert_eq!(noir_red.sidebar_row_selected(), hsla_from_u32(0xf5f5_f51a));
    assert_eq!(
        noir_red.sidebar_row_selected_rule(),
        hsla_from_u32(0xf5f5_f52e)
    );

    // Pure achromatic tokens have R == G == B; zinc-tinted noir surfaces stay within |B - R| <= 2.
    for color in [
        noir.canvas(),
        noir.text_primary(),
        noir.border_hairline(),
        noir.chrome(),
        noir.sidebar_row_selected(),
    ] {
        let [r, g, b, _] = hsla_to_rgba_bytes(color);
        assert_eq!((r, g), (g, b));
    }
    for color in [
        noir.stage(),
        noir.card(),
        noir.elevated(),
        noir.composer_fill(),
    ] {
        let [r, _, b, _] = hsla_to_rgba_bytes(color);
        assert!(
            r.abs_diff(b) <= 2,
            "expected neutral surface, got r={r} b={b}"
        );
    }

    let noir_light = Theme::light().with_skin(ThemeSkin::Noir);
    assert_eq!(noir_light.canvas(), hsla_from_u32(0xffff_ffff));
    assert_eq!(noir_light.stage(), hsla_from_u32(0xfafa_faff));
    assert_eq!(noir_light.sidebar_background(), hsla_from_u32(0xf4f4_f4ff));

    let mono = Theme::dark().with_skin(ThemeSkin::Mono);
    assert_eq!(mono.canvas(), hsla_from_u32(0x0e0e_0eff));
    assert_eq!(mono.stage(), hsla_from_u32(0x0e0e_0eff));
    assert_eq!(mono.sidebar_background(), hsla_from_u32(0x0a0a_0aff));
    assert_eq!(mono.sidebar_panel_background(), hsla_from_u32(0x0a0a_0aff));
    assert_eq!(mono.card(), hsla_from_u32(0x1717_17ff));
    assert_eq!(mono.composer_fill(), hsla_from_u32(0x1717_18ff));
    assert_eq!(mono.text_primary(), hsla_from_u32(0xeaea_eaff));
    assert_eq!(mono.sidebar_row_selected(), hsla_from_u32(0xeaea_ea1a));
    for color in [
        mono.canvas(),
        mono.stage(),
        mono.sidebar_background(),
        mono.card(),
    ] {
        let [r, g, b, _] = hsla_to_rgba_bytes(color);
        assert_eq!((r, g), (g, b));
    }

    // `token_rgba` matches `skins::color` with or without leading `--`.
    assert_eq!(
        noir.token_rgba("--portal-surface-stage", colors::PORTAL_SURFACE_STAGE),
        rgba_from_u32(0x0909_0bff)
    );
    assert_eq!(
        Theme::dark().token_rgba("portal-surface-stage", colors::PORTAL_SURFACE_STAGE),
        rgba_from_u32(colors::PORTAL_SURFACE_STAGE.dark)
    );
}

#[test]
fn all_eight_accents_resolve_without_panic_and_are_unique() {
    let mut seen_brand = HashSet::new();
    for accent in PortalAccent::ALL {
        assert_eq!(PortalAccent::from_name(accent.name()), Some(accent));
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let theme = Theme::new(mode, accent);
            let _ = (
                theme.brand(),
                theme.brand_hover(),
                theme.brand_pressed(),
                theme.brand_selected(),
                theme.brand_card(),
                theme.brand_chip_hover(),
                theme.brand_tile_hover(),
                theme.brand_tile_pressed(),
                theme.text_brand(),
                theme.text_on_brand(),
                theme.focus_ring(),
                theme.control_toggled(),
                theme.chip_brand_fill(),
                theme.chip_brand_ink(),
                theme.nav_handle_hover(),
                theme.sidebar_row_selected(),
                theme.sidebar_row_selected_rule(),
                theme.sidebar_count_fill(),
            );
            let stops = theme.composer_gradient_stops();
            assert_eq!(stops[0], theme.brand());
            assert_eq!(stops[1], theme.color(colors::PORTAL_SPECTRUM_RED));
            assert_eq!(stops[2], theme.color(colors::PORTAL_SPECTRUM_YELLOW));
        }
        let packed = generated::accent_color("portal-surface-brand", accent.index())
            .expect("accent token present")
            .dark;
        assert!(seen_brand.insert(packed), "duplicate brand for {accent:?}");
    }
    assert_eq!(seen_brand.len(), 8);
    assert_eq!(
        Theme::dark()
            .with_accent(PortalAccent::Yellow)
            .accent_rgba("portal-text-on-brand", colors::PORTAL_TEXT_ON_BRAND),
        rgba_from_u32(0x0b0b_24ff)
    );
    assert_eq!(
        Theme::dark()
            .with_accent(PortalAccent::Blue)
            .accent_rgba("portal-text-on-brand", colors::PORTAL_TEXT_ON_BRAND),
        rgba_from_u32(0xf2f2_f2ff)
    );
    assert_eq!(PortalAccent::from_name("unknown"), None);
}

#[test]
fn packed_u32_to_rgba_and_hsla_round_trip() {
    let cases = [
        0xff00_00ff,
        0x00ff_00ff,
        0x0000_ffff,
        0xffff_ffff,
        0x0000_00ff,
        0x0000_0000,
        0x1717_1980,
        0x2020_33ff,
        0x6d28_d940,
    ];
    for packed in cases {
        let rgba = rgba_from_u32(packed);
        let [r, g, b, a] = packed.to_be_bytes();
        assert!(approx_eq(rgba.r, f32::from(r) / 255.0));
        assert!(approx_eq(rgba.g, f32::from(g) / 255.0));
        assert!(approx_eq(rgba.b, f32::from(b) / 255.0));
        assert!(approx_eq(rgba.a, f32::from(a) / 255.0));

        let hsla = hsla_from_u32(packed);
        let back: Rgba = hsla.into();
        assert!(approx_eq(back.r, rgba.r));
        assert!(approx_eq(back.g, rgba.g));
        assert!(approx_eq(back.b, rgba.b));
        assert!(approx_eq(back.a, rgba.a));
    }

    let red = hsla_from_u32(0xff00_0080);
    assert!(approx_eq(red.h, 0.0));
    assert!(approx_eq(red.s, 1.0));
    assert!(approx_eq(red.l, 0.5));
    assert!(approx_eq(red.a, 128.0 / 255.0));
}

#[test]
fn window_appearance_and_mode_helpers_map_cleanly() {
    assert!(ThemeMode::Light.is_light());
    assert_eq!(Theme::dark().with_mode(ThemeMode::Light), Theme::light());
    assert_eq!(
        ThemeMode::from_window_appearance(WindowAppearance::Dark),
        ThemeMode::Dark
    );
    assert_eq!(
        ThemeMode::from_window_appearance(WindowAppearance::VibrantDark),
        ThemeMode::Dark
    );
    assert_eq!(
        ThemeMode::from_window_appearance(WindowAppearance::Light),
        ThemeMode::Light
    );
    assert_eq!(
        ThemeMode::from_window_appearance(WindowAppearance::VibrantLight),
        ThemeMode::Light
    );
}

#[test]
fn portal_light_stage_blends_grain_and_custom_skins_stay_neutral() {
    let dark = Theme::dark();
    let light = Theme::light();

    // Dark Portal has no stage noise (`portal-artwork.css:41`) and no landing split.
    assert_eq!(dark.stage(), dark.color(colors::PORTAL_SURFACE_STAGE));
    assert_eq!(dark.stage_landing(), dark.stage());
    assert_eq!(dark.overview_background(), dark.stage());
    assert_eq!(hsla_to_rgba_bytes(dark.stage()), [14, 14, 27, 255]);

    // Light Portal blends mean stage grain over conversation `PORTAL_SURFACE_STAGE`
    // (shared with overview) and over landing `canvas().blend(stage_veil())`.
    let grain = light
        .color(colors::PORTAL_RAW_FLOATING_DARK)
        .opacity(6.95 / 255.0);
    let expected_light_stage = light.color(colors::PORTAL_SURFACE_STAGE).blend(grain);
    let expected_light_landing = light.canvas().blend(light.stage_veil()).blend(grain);
    assert_eq!(light.stage(), expected_light_stage);
    assert_eq!(light.stage_landing(), expected_light_landing);
    assert_eq!(light.overview_background(), light.stage());
    assert_eq!(hsla_to_rgba_bytes(light.stage()), [243, 243, 244, 255]);
    assert_eq!(
        hsla_to_rgba_bytes(light.stage_landing()),
        [246, 246, 247, 255]
    );
    assert_ne!(light.stage(), light.stage_landing());

    // Portal light workspace shadow keeps the navy token; custom skins use achromatic SHADOW_8.
    let portal_shadow = light.shadow_workspace();
    assert_eq!(portal_shadow.len(), 1);
    assert_eq!(
        portal_shadow[0].color,
        light.color(colors::PORTAL_RAW_SHADOW_NAVY_10)
    );

    for (skin, want_dark, want_light) in [
        (ThemeSkin::Noir, [8, 8, 10, 255], [250, 250, 250, 255]),
        (ThemeSkin::Mono, [14, 14, 14, 255], [255, 255, 255, 255]),
    ] {
        let custom_dark = dark.with_skin(skin);
        assert_eq!(
            custom_dark.stage_landing(),
            custom_dark.canvas().blend(custom_dark.stage_veil())
        );
        assert_eq!(hsla_to_rgba_bytes(custom_dark.stage_landing()), want_dark);

        let custom_light = light.with_skin(skin);
        assert_eq!(
            custom_light.stage(),
            custom_light.token_color("portal-surface-stage", colors::PORTAL_SURFACE_STAGE)
        );
        assert_eq!(
            custom_light.stage_landing(),
            custom_light.canvas().blend(custom_light.stage_veil())
        );
        assert_eq!(hsla_to_rgba_bytes(custom_light.stage_landing()), want_light);
        assert_eq!(custom_light.overview_background(), custom_light.stage());
        let shadows = custom_light.shadow_workspace();
        assert_eq!(shadows.len(), 1);
        assert_eq!(
            shadows[0].color,
            custom_light.color(colors::PORTAL_RAW_SHADOW_8)
        );
        let [r, g, b, _] = hsla_to_rgba_bytes(shadows[0].color);
        assert_eq!((r, g), (g, b));
    }
    assert_ne!(
        hsla_to_rgba_bytes(Theme::noir_dark().stage_landing()),
        hsla_to_rgba_bytes(Theme::noir_dark().stage())
    );
}

#[test]
fn font_constants_and_skin_convenience_constructors_match_tokens() {
    assert_eq!(FONT_BODY, "Wings Sans");
    assert_eq!(FONT_DISPLAY, "Oswald");
    assert_eq!(FONT_MONO, "JetBrains Mono");
    assert_eq!(Theme::weight_display(), FontWeight(400.0));
    assert_eq!(Theme::weight_regular(), FontWeight(500.0));
    assert_eq!(Theme::weight_medium(), FontWeight(600.0));
    assert_eq!(Theme::weight_semibold(), FontWeight(600.0));
    assert_eq!(font_weight_from_u16(300), FontWeight::LIGHT);
    assert_eq!(font_weight_from_u16(700), FontWeight::BOLD);

    assert_eq!(Theme::noir_dark(), Theme::dark().with_skin(ThemeSkin::Noir));
    assert_eq!(
        Theme::noir_light(),
        Theme::light().with_skin(ThemeSkin::Noir)
    );
    assert_eq!(Theme::mono_dark(), Theme::dark().with_skin(ThemeSkin::Mono));
    assert_eq!(
        Theme::mono_light(),
        Theme::light().with_skin(ThemeSkin::Mono)
    );
}

#[test]
fn neutral_badges_stay_achromatic_on_custom_skins_and_preserve_portal() {
    // Portal keeps its exact generated badge tokens in both modes.
    let portal_dark = Theme::dark();
    assert_eq!(
        portal_dark.badge_neutral_fill(),
        hsla_from_u32(colors::PORTAL_BADGE_NEUTRAL_FILL.dark)
    );
    assert_eq!(
        portal_dark.badge_neutral_ink(),
        hsla_from_u32(colors::PORTAL_BADGE_NEUTRAL_INK.dark)
    );
    let portal_light = Theme::light();
    assert_eq!(
        portal_light.badge_neutral_fill(),
        hsla_from_u32(colors::PORTAL_BADGE_NEUTRAL_FILL.light)
    );
    assert_eq!(
        portal_light.badge_neutral_ink(),
        hsla_from_u32(colors::PORTAL_BADGE_NEUTRAL_INK.light)
    );

    // Noir and Mono route to their palette's achromatic surface_chrome_hover / text_primary.
    for (theme, palette) in [
        (Theme::noir_dark(), &skins::noir::PALETTE),
        (Theme::noir_light(), &skins::noir::PALETTE),
        (Theme::mono_dark(), &skins::mono::PALETTE),
        (Theme::mono_light(), &skins::mono::PALETTE),
    ] {
        let fill = theme.badge_neutral_fill();
        let ink = theme.badge_neutral_ink();
        assert_eq!(fill, theme.color(palette.surface_chrome_hover));
        assert_eq!(ink, theme.color(palette.text_primary));
        let [fr, fg, fb, fa] = hsla_to_rgba_bytes(fill);
        let [ir, ig, ib, ia] = hsla_to_rgba_bytes(ink);
        assert_eq!(
            (fr, fg),
            (fg, fb),
            "expected neutral badge fill for {theme:?}"
        );
        assert_eq!(
            (ir, ig),
            (ig, ib),
            "expected neutral badge ink for {theme:?}"
        );
        assert!(fa > 0, "expected visible badge fill alpha for {theme:?}");
        assert_eq!(ia, u8::MAX, "expected opaque badge ink for {theme:?}");
        assert_ne!(
            fill,
            theme.color(colors::PORTAL_BADGE_NEUTRAL_FILL),
            "custom skin {theme:?} must not inherit Portal's tinted neutral badge fill"
        );
        assert_ne!(
            ink,
            theme.color(colors::PORTAL_BADGE_NEUTRAL_INK),
            "custom skin {theme:?} must not inherit Portal's tinted neutral badge ink"
        );
    }
}

#[test]
fn shadow_blur_radii_convert_css_blur_to_gpui_sigma() {
    assert_eq!(CSS_BLUR_TO_GPUI_SIGMA, 0.5);
    assert_eq!(css_shadow_blur(0.0), px(0.0));
    assert_eq!(css_shadow_blur(12.0), px(6.0));

    let dark_workspace = Theme::dark().shadow_workspace();
    assert_eq!(dark_workspace.len(), 2);
    assert_eq!(dark_workspace[0].offset, point(px(0.0), px(-4.0)));
    assert_eq!(dark_workspace[0].blur_radius, px(15.0));
    assert_eq!(dark_workspace[0].spread_radius, px(0.0));
    assert!(!dark_workspace[0].inset);
    assert_eq!(hsla_to_rgba_bytes(dark_workspace[0].color)[3], 0x33);
    assert_eq!(dark_workspace[1].offset, point(px(0.0), px(1.0)));
    assert_eq!(dark_workspace[1].blur_radius, px(1.0));
    assert_eq!(dark_workspace[1].spread_radius, px(0.0));
    assert!(dark_workspace[1].inset);
    assert_eq!(hsla_to_rgba_bytes(dark_workspace[1].color)[3], 0x0d);

    let light_workspace = Theme::light().shadow_workspace();
    assert_eq!(light_workspace.len(), 1);
    assert_eq!(light_workspace[0].offset, point(px(0.0), px(8.0)));
    assert_eq!(light_workspace[0].blur_radius, px(6.0));
    assert_eq!(light_workspace[0].spread_radius, px(0.0));
    assert!(!light_workspace[0].inset);
    assert_eq!(hsla_to_rgba_bytes(light_workspace[0].color)[3], 0x1a);
    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        let custom = Theme::light().with_skin(skin).shadow_workspace();
        assert_eq!(custom[0].blur_radius, px(6.0));
    }

    let dark_floating = Theme::dark().shadow_floating();
    assert_eq!(dark_floating.len(), 1);
    assert_eq!(dark_floating[0].blur_radius, px(12.0));

    let light_floating = Theme::light().shadow_floating();
    assert_eq!(light_floating.len(), 2);
    assert_eq!(light_floating[0].blur_radius, px(1.0));
    assert_eq!(light_floating[1].blur_radius, px(12.0));
}

fn srgb_to_linear(channel: f32) -> f32 {
    if channel <= 0.03928 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn contrast_over_opaque(fg: Hsla, bg: Hsla) -> f32 {
    let f: Rgba = fg.into();
    let b: Rgba = bg.into();
    let inv = 1.0 - f.a;
    let lum = |r: f32, g: f32, bl: f32| {
        0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(bl)
    };
    let l1 = lum(
        f.r * f.a + b.r * inv,
        f.g * f.a + b.g * inv,
        f.b * f.a + b.b * inv,
    );
    let l2 = lum(b.r, b.g, b.b);
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

#[test]
fn status_info_and_semantic_inks_clear_aa_across_skins_and_modes() {
    for skin in ThemeSkin::ALL {
        let light = Theme::light().with_skin(skin);
        let dark = Theme::dark().with_skin(skin);
        assert_eq!(
            light.status_info(),
            hsla_from_u32(colors::PORTAL_TEXT_BRAND.light)
        );
        assert_eq!(
            dark.status_info(),
            hsla_from_u32(colors::PORTAL_TEXT_BRAND.dark)
        );
        assert_ne!(light.status_info(), dark.status_info());
        // Remains blue across accents so informational glyphs never inherit danger/yellow hues.
        assert_eq!(
            dark.with_accent(PortalAccent::Red).status_info(),
            dark.status_info()
        );

        for theme in [light, dark] {
            for surface in [theme.stage(), theme.floating()] {
                for (name, ink) in [
                    ("status_info", theme.status_info()),
                    ("status_success", theme.status_success()),
                    ("status_working", theme.status_working()),
                    ("status_warning", theme.status_warning()),
                    ("status_danger", theme.status_danger()),
                    ("status_error_ink", theme.status_error_ink()),
                    ("text_primary", theme.text_primary()),
                    ("text_secondary", theme.text_secondary()),
                    ("text_tertiary", theme.text_tertiary()),
                    ("text_quaternary", theme.text_quaternary()),
                ] {
                    let ratio = contrast_over_opaque(ink, surface);
                    assert!(
                        ratio >= 4.5,
                        "{name} contrast {ratio:.2} < 4.5 for {theme:?}"
                    );
                }
            }
        }
    }

    for accent in PortalAccent::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = Theme::new(mode, accent);
            for surface in [theme.stage(), theme.floating()] {
                let ratio = contrast_over_opaque(theme.text_brand(), surface);
                assert!(
                    ratio >= 4.5,
                    "text_brand contrast {ratio:.2} < 4.5 for {theme:?}"
                );
            }
        }
    }
}

#[test]
fn primary_and_text_on_primary_follow_skin_tokens_across_modes() {
    let cases = [
        (Theme::dark(), 0x8585_ffff, 0x0e0e_10ff),
        (Theme::light(), 0x0000_f2ff, 0xf2f2_f2ff),
        (Theme::noir_dark(), 0xfafa_faff, 0x0909_0bff),
        (Theme::noir_light(), 0x1818_18ff, 0xfafa_faff),
        (Theme::mono_dark(), 0xeaea_eaff, 0x0e0e_0eff),
        (Theme::mono_light(), 0x9a9a_9aff, 0x1616_16ff),
    ];
    for (theme, want_bg, want_fg) in cases {
        assert_eq!(theme.primary(), hsla_from_u32(want_bg), "{theme:?}");
        assert_eq!(theme.text_on_primary(), hsla_from_u32(want_fg), "{theme:?}");
        assert_eq!(
            theme.primary(),
            theme.token_color("color-primary", colors::COLOR_PRIMARY)
        );
        assert_eq!(
            theme.text_on_primary(),
            theme.token_color("color-primary-foreground", colors::COLOR_PRIMARY_FOREGROUND)
        );
        let theme_ref: &Theme = &theme;
        assert_eq!(theme_ref.primary(), theme.primary());
        assert_eq!(theme_ref.text_on_primary(), theme.text_on_primary());
        // `color-primary` is skin-owned (`--dt-primary`), not in `ACCENT_COLORS`.
        assert_eq!(
            theme.with_accent(PortalAccent::Red).primary(),
            theme.primary()
        );
        if theme.skin().is_custom_skin() {
            let [br, bg, bb, ba] = hsla_to_rgba_bytes(theme.primary());
            assert_eq!((br, bg), (bg, bb), "achromatic primary for {theme:?}");
            assert_eq!(ba, u8::MAX);
            let [fr, _, fb, fa] = hsla_to_rgba_bytes(theme.text_on_primary());
            assert!(
                fr.abs_diff(fb) <= 2,
                "neutral text_on_primary for {theme:?}"
            );
            assert_eq!(fa, u8::MAX);
        }
    }

    // Portal dark disabled default button (0.4 * #8585ff over #0d0d19 = #3d3d75).
    let dark = Theme::dark();
    assert_ne!(dark.primary(), dark.brand());
    let disabled_fill =
        hsla_from_u32(0x0d0d_19ff).blend(dark.primary().opacity(dark.opacity_disabled()));
    assert_eq!(hsla_to_rgba_bytes(disabled_fill), [0x3d, 0x3d, 0x75, 0xff]);
}

#[test]
fn custom_skin_uses_rendered_is_dark_and_overrides_surface_tokens() {
    use crate::custom_skin::CustomSkinPalette;

    fn assert_copy<T: Copy>() {}
    assert_copy::<Theme>();

    // Mid-gray `#707070` has naive luminance ~0.439: `is_dark` is false (< 0.4),
    // while `rendered_is_dark()` is true (<= 0.5).
    let mid = CustomSkinPalette::from_lookup(|k| match k {
        "background" => Some("#707070"),
        "ui_text" => Some("#112233"),
        _ => None,
    });
    assert!(!mid.is_dark);
    assert!(mid.rendered_is_dark());
    let theme = Theme::light()
        .with_skin(ThemeSkin::Noir)
        .with_custom_skin(mid);
    assert_eq!(theme.skin(), ThemeSkin::Custom);
    assert_eq!(theme.mode, ThemeMode::Dark);
    assert!(theme.has_custom_skin());
    assert_eq!(theme.custom_skin(), Some(&mid.into()));
    let window = theme.custom_skin().expect("custom").window();
    assert_eq!(theme.canvas(), hsla_from_u32(window));
    assert_eq!(theme.stage(), hsla_from_u32(mid.background));
    assert_eq!(
        theme.stage_landing(),
        theme.canvas().blend(theme.stage_veil())
    );
    assert_eq!(
        theme.token_rgba("--portal-surface-card", colors::PORTAL_SURFACE_CARD),
        // `color-mix(in srgb, var(--ui-base) 4%, var(--theme-background-seed))`.
        crate::custom_skin::rgb_to_rgba(crate::custom_skin::mix_srgb(
            [0x70; 3],
            [0x11, 0x22, 0x33],
            0.04
        ))
    );
    // Light custom skin (`#808080`, luminance > 0.5) drops Portal light grain & navy shadow.
    let light_pal = CustomSkinPalette::from_lookup(|k| (k == "background").then_some("#808080"));
    assert!(!light_pal.rendered_is_dark());
    let light = Theme::dark().with_custom_skin(light_pal);
    assert_eq!(light.mode, ThemeMode::Light);
    assert_eq!(light.stage(), hsla_from_u32(light_pal.background));
    assert_eq!(
        light.shadow_workspace()[0].color,
        light.color(colors::PORTAL_RAW_SHADOW_8)
    );
    // Switching back to a built-in skin clears the custom palette.
    let cleared = theme.with_skin(ThemeSkin::Mono);
    assert!(!cleared.has_custom_skin() && cleared.custom_skin().is_none());
    let mut mut_theme = theme;
    mut_theme.set_skin(ThemeSkin::Portal);
    assert!(!mut_theme.has_custom_skin() && mut_theme.custom_skin().is_none());
}

#[test]
fn custom_portal_accent_round_trip_and_token_coverage() {
    use crate::custom_skin::CustomAccentTokens;

    assert_eq!(PortalAccent::ALL.len(), 8);
    let accent = PortalAccent::from_name("#Ae77fF").expect("strict hex");
    assert_eq!(accent, PortalAccent::Custom([0xae, 0x77, 0xff]));
    assert_eq!(accent.name(), "custom");
    assert_eq!(accent.to_slug_string(), "#ae77ff");
    assert_eq!(accent.to_string(), "#ae77ff");
    assert_eq!(PortalAccent::Blue.to_slug_string(), "blue");
    assert_eq!(PortalAccent::Blue.to_string(), "blue");
    for bad in [
        "custom",
        "#fff",
        "#ffffffff",
        "ae77ff",
        " #ae77ff",
        "#ae77ff ",
        "#gggggg",
    ] {
        assert_eq!(PortalAccent::from_name(bad), None, "bad={bad:?}");
    }
    let tokens = CustomAccentTokens::from_rgb([0xae, 0x77, 0xff]);
    let dark = Theme::dark().with_accent(accent);
    let light = Theme::light().with_accent(accent);
    assert_eq!(dark.brand(), tokens.fill_hsla());
    assert_eq!(dark.text_on_brand(), tokens.on_hsla());
    assert_eq!(dark.text_brand(), tokens.dark_hsla());
    assert_eq!(light.text_brand(), tokens.light_hsla());
    for &(key, _) in generated::ACCENT_COLORS {
        assert!(
            variants::custom_accent_pair([0xae, 0x77, 0xff], key).is_some(),
            "missing custom accent token {key}"
        );
    }
    // Brand stays accent-owned on custom skins.
    let pal = crate::custom_skin::CustomSkinPalette::from_lookup(|_| None);
    let custom_dark = Theme::dark().with_custom_skin(pal).with_accent(accent);
    assert_eq!(custom_dark.brand(), tokens.fill_hsla());
}

#[test]
fn selection_tokens_match_desktop_rules_across_modes_accents_and_skins() {
    use gpui::Rgba;

    let bytes = |c: gpui::Hsla| -> [u8; 4] {
        let r = Rgba::from(c);
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [b(r.r), b(r.g), b(r.b), b(r.a)]
    };
    let assert_near = |label: &str, got: gpui::Hsla, want: u32| {
        let (g, w) = (bytes(got), want.to_be_bytes());
        for i in 0..4 {
            assert!(
                g[i].abs_diff(w[i]) <= 1,
                "{label}[{i}]: got {g:?} want {w:?} (#{want:08x})"
            );
        }
    };

    let violet = PortalAccent::from_name("violet").expect("violet");
    let cat_dark = Theme::dark()
        .with_builtin("catppuccin")
        .expect("catppuccin");
    let cat_light = Theme::light()
        .with_builtin("catppuccin")
        .expect("catppuccin");

    // `text_selection` and `code_selection` match Desktop and ignore custom accents/skins.
    for (t, want_text, want_code) in [
        (Theme::dark(), 0xffd2_4a61, 0x388b_fd40),
        (Theme::dark().with_accent(violet), 0xffd2_4a61, 0x388b_fd40),
        (Theme::noir_dark(), 0xffd2_4a61, 0x388b_fd40),
        (Theme::mono_dark(), 0xffd2_4a61, 0x388b_fd40),
        (cat_dark, 0xffd2_4a61, 0x388b_fd40),
        (Theme::light(), 0xffd2_4a8c, 0x54ae_ff47),
        (Theme::light().with_accent(violet), 0xffd2_4a8c, 0x54ae_ff47),
        (Theme::noir_light(), 0xffd2_4a8c, 0x54ae_ff47),
        (Theme::mono_light(), 0xffd2_4a8c, 0x54ae_ff47),
        (cat_light, 0xffd2_4a8c, 0x54ae_ff47),
    ] {
        assert_near("text_selection", t.text_selection(), want_text);
        assert_near("code_selection", t.code_selection(), want_code);
    }

    // `input_selection` tracks `dt-primary` / `dt-primary-foreground` (or readable ink on custom).
    for (t, want_bg, want_fg) in [
        (Theme::dark(), 0x8585_ffff, 0x0e0e_10ff),
        (Theme::light(), 0x0000_f2ff, 0xf2f2_f2ff),
        (Theme::noir_dark(), 0xfafa_faff, 0x0909_0bff),
        (Theme::noir_light(), 0x1818_18ff, 0xfafa_faff),
        (Theme::mono_dark(), 0xeaea_eaff, 0x0e0e_0eff),
        (Theme::mono_light(), 0x9a9a_9aff, 0x1616_16ff),
        (cat_dark, 0xcba6_f7ff, 0x1616_16ff),
        (cat_light, 0x6d2e_bfff, 0xffff_ffff),
    ] {
        let (bg, fg) = t.input_selection();
        assert_near("input_selection.bg", bg, want_bg);
        assert_near("input_selection.fg", fg, want_fg);
    }
}
