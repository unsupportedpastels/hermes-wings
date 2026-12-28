use super::*;

fn close(got: Rgb, want: [u8; 3]) {
    let got = got.map(|v| (v * 255.0).round() as i32);
    let far = got
        .iter()
        .zip(want)
        .any(|(g, w)| (g - i32::from(w)).abs() > 1);
    assert!(!far, "{got:?} is not {want:?}");
}

#[test]
fn unknown_and_missing_choices_paint_nothing() {
    use ArtworkChoice as C;
    assert_eq!(C::parse(None), C::None);
    for raw in ["none", "", "Ascend", "sunset", "null"] {
        assert_eq!(C::parse(Some(raw)), C::None, "{raw}");
    }
    assert_eq!(C::parse(Some("rotate")), C::Rotate);
    for art in Artwork::ALL {
        assert_eq!(C::parse(Some(art.name())), C::One(art));
    }
}

#[test]
fn light_mode_moves_on_to_an_artwork_it_draws() {
    use Artwork::{Ascend, Cathedral, Karborn, Vanilla};
    assert_eq!(Cathedral.for_mode(ThemeMode::Dark), Cathedral);
    assert_eq!(Cathedral.for_mode(ThemeMode::Light), Vanilla);
    assert_eq!(Ascend.for_mode(ThemeMode::Light), Ascend);
    assert_eq!(Artwork::next(None, ThemeMode::Dark), Ascend);
    assert_eq!(Artwork::next(Some(Ascend), ThemeMode::Dark), Cathedral);
    assert_eq!(Artwork::next(Some(Karborn), ThemeMode::Dark), Vanilla);
    assert_eq!(Artwork::next(Some(Vanilla), ThemeMode::Light), Ascend);
}

#[test]
fn placement_scales_like_cover_and_shifts_only_in_wide_windows() {
    // Figma's own window: one frame pixel is one window pixel.
    let at = Artwork::Cathedral.placed(1280.0, 880.0);
    assert_eq!((at.x, at.y, at.w, at.h), (0.0, -200.0, 1280.0, 1280.0));
    // Twice as wide crops the height instead of leaving bands.
    let wide = Artwork::Cathedral.placed(2560.0, 880.0);
    assert_eq!((wide.x, wide.w), (0.0, 2560.0));
    let docked = Artwork::Angel.placed(1280.0, 880.0).x;
    let narrow = Artwork::Angel.placed(1000.0, 880.0).x;
    let (docked, narrow) = (docked - 640.0, narrow - 500.0);
    assert!((docked - narrow - 166.43).abs() < 0.01);
}

#[test]
fn blends_match_the_css_formulas() {
    let (dark, light) = ([0.2, 0.4, 0.6], [0.5, 0.5, 0.5]);
    close(Blend::Difference.lay(dark, light, 1.0), [77, 26, 26]);
    close(Blend::Screen.lay(dark, light, 1.0), [153, 179, 204]);
    close(Blend::Lighten.lay(dark, light, 1.0), [128, 128, 153]);
    close(Blend::Normal.lay(dark, light, 0.5), [89, 115, 140]);
    // Gray has no saturation, so what is under it turns gray at its own brightness.
    close(Blend::Saturation.lay(dark, light, 1.0), [92, 92, 92]);
    // Hue keeps brightness and saturation and takes only the color.
    let hued = Blend::Hue.lay(dark, [1.0, 0.0, 0.0], 1.0);
    assert!((luminosity(hued) - luminosity(dark)).abs() < 0.001);
    assert!(hued[0] > hued[1] && (hued[1] - hued[2]).abs() < 0.001);
}

#[test]
fn accents_recolor_the_plates_but_not_the_engravings() {
    let blue = Theme::dark();
    let violet = blue.with_accent(PortalAccent::Violet);
    for art in Artwork::ALL {
        let same = Recipe::new(art, &blue) == Recipe::new(art, &violet);
        let engraving = matches!(art, Artwork::Vanilla | Artwork::Karborn);
        assert_eq!(same, engraving, "{art:?}");
    }
}

#[test]
fn every_plate_decodes_to_an_opaque_picture() {
    std::thread::scope(|scope| {
        for art in Artwork::ALL {
            scope.spawn(move || {
                let recipe = Recipe::new(art, &Theme::dark());
                let image = bake_plate(art, &recipe).expect("a bundled plate decodes");
                let pixels = image.as_bytes(0).expect("one frame").as_chunks::<4>().0;
                assert!(pixels.iter().all(|p| p[3] == 255), "{art:?}");
                assert!(pixels.iter().any(|p| *p != pixels[0]), "{art:?}");
            });
        }
    });
}
