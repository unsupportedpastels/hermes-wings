use super::*;
use crate::theme::ThemeSkin;

fn art(theme: Theme, artwork: Artwork) -> Theme {
    theme.with_backdrop(Backdrop {
        artwork: Some(artwork),
        ..Backdrop::NONE
    })
}

fn glazed(theme: Theme, scope: GlassScope) -> Theme {
    let look = WindowLook {
        glass: Some(Glass {
            tint: 29,
            scope,
            ..Glass::default()
        }),
        fade: 0,
    };
    let backdrop = theme.backdrop();
    theme.with_backdrop(Backdrop {
        dark: look,
        ..backdrop
    })
}

#[test]
fn no_backdrop_leaves_every_fill_as_it_was() {
    for theme in [Theme::dark(), Theme::light()] {
        assert!(!theme.has_backdrop());
        assert_eq!(theme.stage_fill(), theme.stage());
        assert_eq!(theme.canvas_fill(), theme.canvas());
    }
}

#[test]
fn artwork_changes_the_ground_and_clears_the_fills() {
    let plain = Theme::dark();
    let theme = art(plain, Artwork::Karborn);
    assert_ne!(theme.canvas(), plain.canvas());
    assert_eq!(theme.stage_fill().a, 0.0);
    // Other themes own their surfaces.
    let noir = theme.with_skin(ThemeSkin::Noir);
    assert_eq!(noir.painted_artwork(), None);
    assert!(!noir.has_backdrop());
}

#[test]
fn glass_belongs_to_one_mode() {
    let theme = glazed(Theme::dark(), GlassScope::Sidebar);
    assert!(theme.glass().is_some());
    assert!(theme.with_mode(ThemeMode::Light).glass().is_none());
}

#[test]
fn fades_and_plates_go_only_where_the_whole_window_is_glass() {
    let theme = art(Theme::dark(), Artwork::Wing);
    let (side, whole) = (
        glazed(theme, GlassScope::Sidebar),
        glazed(theme, GlassScope::Window),
    );
    assert_eq!(side.fade_over(side.stage()), side.stage());
    assert_eq!(whole.fade_over(whole.stage()).a, 0.0);
    assert!(PlateKey::of(&side).is_some() && PlateKey::of(&whole).is_none());
}

#[test]
fn window_fade_keeps_a_readable_floor() {
    let at = |fade| WindowLook { glass: None, fade }.opacity();
    assert_eq!(at(0), 1.0);
    assert!((at(50) - 0.825).abs() < 1e-6);
    assert!((at(100) - 0.3).abs() < 1e-6);
}

#[test]
fn light_ascend_is_quieter_beside_a_docked_sidebar() {
    let theme = art(Theme::light(), Artwork::Ascend);
    let veil = |sidebar, width| Panel::Landing { sidebar }.veil(theme, width).a;
    assert!(veil(true, 1280.0) > veil(false, 1280.0));
    assert_eq!(veil(true, 1000.0), veil(false, 1280.0));
}

#[test]
fn laying_one_color_over_another_follows_source_over() {
    let half = |v| {
        Hsla::from(Rgba {
            r: v,
            g: v,
            b: v,
            a: 0.5,
        })
    };
    let out = Rgba::from(over(half(0.0), half(1.0)));
    assert!((out.a - 0.75).abs() < 1e-5);
    assert!((out.r - 2.0 / 3.0).abs() < 1e-3);
}
