use wings_tokens::generated::colors;
use wings_tokens::themes::{generated::THEMES, seed};

use super::*;
use crate::custom_skin::contrast_ratio;
use crate::{Theme, ThemeMode, ThemeSkin};

type Colors = &'static [(&'static str, &'static str)];

fn of(colors: Colors) -> impl Fn(&str) -> Option<&'static str> {
    move |key| colors.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn read(colors: Colors, dark: Option<Colors>, base: Option<&str>) -> Option<CustomSkin> {
    CustomSkin::from_desktop_theme(of(colors), dark.map(of), base)
}

const PLAIN: Colors = &[
    ("background", "#101820"), // wings:allow-color: installed-theme input
    ("foreground", "#e0e8f0"), // wings:allow-color: installed-theme input
    ("primary", "#40a0ff"),    // wings:allow-color: installed-theme input
];

/// Every built-in theme changes the native surfaces, in both modes, and differs from Portal.
#[test]
fn every_builtin_theme_paints_its_own_surfaces() {
    for theme in THEMES {
        for (mode, seeds) in [
            (ThemeMode::Light, theme.light),
            (ThemeMode::Dark, theme.dark),
        ] {
            let plain = Theme::new(mode, PortalAccent::Blue);
            let painted = plain.with_builtin(theme.name).expect(theme.name);
            assert_ne!(painted.stage(), plain.stage(), "{}", theme.name);
            let stage = painted.token_rgba("portal-surface-stage", colors::PORTAL_SURFACE_STAGE);
            assert_eq!(
                stage,
                crate::theme::rgba_from_u32(seeds.colors[seed::BACKGROUND]),
                "{} {mode:?}",
                theme.name
            );
            assert_eq!(painted.mode, mode, "{} paints {mode:?}", theme.name);
        }
    }
    assert!(Theme::dark().with_builtin("portal").is_some());
    assert_eq!(Theme::dark().with_builtin("Nope"), None);
}

/// Body text of each theme stays readable on the surfaces the native views draw it on.
#[test]
fn builtin_themes_keep_body_text_readable() {
    for theme in THEMES {
        for seeds in [theme.light, theme.dark].map(SkinSeeds::from) {
            let rgb = |token| {
                let packed = seeds.token(token, PortalAccent::Blue).expect(token);
                rgb_from_packed(packed)
            };
            for surface in ["portal-surface-stage", "portal-composer-fill"] {
                let ratio = contrast_ratio(rgb("portal-text-primary"), rgb(surface));
                assert!(ratio >= 4.5, "{} on {surface}: {ratio:.2}", theme.name);
            }
        }
    }
}

/// `classic` is converted by the generator; the pushed-skin converter must agree with it.
#[test]
fn classic_theme_equals_the_converted_cli_skin() {
    let classic = CustomSkin::builtin("classic").expect("built-in");
    let palette = CustomSkinPalette::from_lookup(of(&[
        ("status_bar_bg", "#1a1a2e"),
        ("banner_text", "#FFF8DC"),
        ("ui_accent", "#FFBF00"),
        ("banner_border", "#CD7F32"),
        ("banner_dim", "#B8860B"),
        ("ui_error", "#ef5350"),
        ("completion_menu_bg", "#1a1a2e"),
    ]));
    assert_eq!(classic.dark, SkinSeeds::from(palette));
}

#[test]
fn installed_theme_needs_its_three_main_colors() {
    assert!(read(PLAIN, None, None).is_some());
    for (skipped, _) in PLAIN {
        let get = |key: &str| of(PLAIN)(key).filter(|_| key != *skipped);
        let none = None::<fn(&str) -> Option<&'static str>>;
        assert_eq!(CustomSkin::from_desktop_theme(get, none, None), None);
    }
    for bad in ["", "blue", "#12", "rgb(1,2)", "rgb(1,2,3,4,5)", "var(--x)"] {
        let get = |key: &str| {
            if key == "background" {
                Some(bad)
            } else {
                of(PLAIN)(key)
            }
        };
        let none = None::<fn(&str) -> Option<&'static str>>;
        assert_eq!(
            CustomSkin::from_desktop_theme(get, none, None),
            None,
            "{bad:?}"
        );
    }
}

#[test]
fn missing_and_translucent_colors_follow_the_desktop_rules() {
    let skin = read(
        &[
            ("background", "#000000"),
            ("foreground", "#ffffff"),
            ("primary", "#40a0ff"),
            ("ring", "#8080ff"),
            ("border", "#ffffff80"),
            ("card", "rgba(255, 255, 255, 0.5)"),
            ("input", "not a color"),
        ],
        Some(PLAIN),
        None,
    )
    .expect("valid");
    let light = &skin.light;
    assert_eq!(light.color(seed::BORDER), 0x8080_80ff);
    assert_eq!(light.color(seed::CARD), 0x8080_80ff);
    assert_eq!(light.color(seed::INPUT), light.color(seed::BORDER));
    // The midground follows the ring, and the composer ring follows the midground.
    assert_eq!(light.color(seed::MIDGROUND), 0x8080_ffff);
    assert_eq!(light.color(seed::COMPOSER_RING), 0x8080_ffff);
    assert_eq!(
        light.color(seed::SIDEBAR_BACKGROUND),
        light.color(seed::BACKGROUND)
    );
    assert_eq!(skin.dark.color(seed::BACKGROUND), 0x1018_20ff);
}

/// A theme with one palette keeps it for dark and gets a white one with its accent for light.
#[test]
fn single_palette_theme_gets_a_light_side() {
    let skin = read(PLAIN, None, None).expect("valid");
    assert!(skin.dark.is_dark() && !skin.light.is_dark());
    assert_eq!(skin.light.color(seed::BACKGROUND), 0xffff_ffff);
    assert_eq!(skin.light.color(seed::PRIMARY), 0x40a0_ffff);
    // The same rule, checked on a built-in whose light side Desktop makes the same way.
    let ember = CustomSkin::builtin("ember").expect("built-in");
    assert_eq!(ember.dark.synthesized_light(), ember.light);
}

/// The chosen mode survives a theme that paints the other one.
#[test]
fn a_bright_dark_palette_paints_light_and_remembers_the_choice() {
    let bright: Colors = &[
        ("background", "#fafafa"),
        ("foreground", "#101010"),
        ("primary", "#0040ff"),
    ];
    let skin = read(PLAIN, Some(bright), None).expect("valid");
    let dark = Theme::dark().with_custom_skin(skin);
    assert_eq!(
        (dark.mode, dark.chosen_mode()),
        (ThemeMode::Light, ThemeMode::Dark)
    );
    let light = dark.with_mode(ThemeMode::Light);
    assert_eq!(
        (light.mode, light.chosen_mode()),
        (ThemeMode::Dark, ThemeMode::Light)
    );
    assert_eq!(dark.with_skin(ThemeSkin::Portal).mode, ThemeMode::Dark);
    assert!(light.with_system_mode(ThemeMode::Dark).follows_system());
}

/// The Portal accent keeps painting the brand on every theme.
#[test]
fn portal_accent_owns_the_brand_on_custom_themes() {
    for accent in [
        PortalAccent::Blue,
        PortalAccent::Yellow,
        PortalAccent::Custom([0xae, 0x77, 0xff]),
    ] {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let portal = Theme::new(mode, accent);
            let github = portal.with_builtin("github").expect("built-in");
            assert_eq!(github.brand(), portal.brand());
            assert_eq!(github.text_on_brand(), portal.text_on_brand());
            assert_eq!(github.text_brand(), portal.text_brand());
            assert_eq!(github.focus_ring(), portal.focus_ring());
            assert_ne!(github.primary(), portal.primary());
        }
    }
}

/// An accent copy of Noir keeps Noir's pure window canvas.
#[test]
fn accent_copy_keeps_the_window_of_its_base() {
    let skin = read(PLAIN, Some(PLAIN), Some("noir")).expect("valid");
    assert_eq!(skin.dark.window(), 0x0000_00ff);
    assert_eq!(skin.light.window(), 0xffff_ffff);
    let own = read(PLAIN, Some(PLAIN), None).expect("valid");
    assert_ne!(own.dark.window(), 0x0000_00ff);
}

#[test]
fn saved_palette_round_trips() {
    let skin = CustomSkin::builtin("solarized").expect("built-in");
    for seeds in [skin.light, skin.dark] {
        assert_eq!(
            SkinSeeds::from_saved(*seeds.colors(), seeds.window()),
            seeds
        );
    }
}

/// The surface of approval and code cards over the chat, measured in Desktop.
#[test]
fn cards_have_the_surface_desktop_paints() {
    for (name, dark, light) in [
        ("portal", 0x19_1925, 0xf5_f5f5),
        ("noir", 0x15_1517, 0xf5_f5f5),
        ("mono", 0x19_1919, 0xfa_fafa),
        ("everforest", 0x35_3c41, 0xfa_f3e1),
        ("solarized", 0x07_303b, 0xf9_f2df),
        ("nous-alt", 0x19_3889, 0xf4_f5fa),
    ] {
        for (mode, want) in [(ThemeMode::Dark, dark), (ThemeMode::Light, light)] {
            let theme = Theme::new(mode, PortalAccent::Blue);
            let theme = theme.with_builtin(name).expect("built-in");
            let got = gpui::Rgba::from(theme.stage().blend(theme.card_inline()));
            for (shift, part) in [(16, got.r), (8, got.g), (0, got.b)] {
                let want = ((want >> shift) & 0xff) as f32;
                let off = (part * 255.0 - want).abs();
                assert!(off <= 2.0, "{name} {mode:?} {got:?} {want}");
            }
        }
    }
}
