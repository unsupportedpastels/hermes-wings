//! Regression and pixel-coverage tests for [`super::webview_corner_clip`] and
//! [`super::frame_spandrels_opaque`].

use wings_ui::{Backdrop, Frost, Glass, GlassScope, Theme, WindowLook};
use wings_webview::events::CornerMask;

use super::{FRAME_BORDER_PT, frame_spandrels_opaque, webview_corner_clip};

fn rrect_sdf(px: f32, py: f32, x0: f32, y0: f32, r: f32) -> f32 {
    let (qx, qy) = ((x0 + r) - px, (y0 + r) - py);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[test]
fn webview_corner_clip_drops_clip_behind_opaque_spandrels_and_insets_glass() {
    let with_glass = |base: Theme, scope, tint| {
        let look = WindowLook {
            glass: Some(Glass {
                tint,
                scope,
                frost: Frost::UnderWindow,
            }),
            fade: 0,
        };
        base.with_backdrop(Backdrop {
            artwork: None,
            dark: look,
            light: look,
        })
    };
    for base in [Theme::dark(), Theme::light()] {
        assert_eq!(frame_spandrels_opaque(base, false, true), (true, true));
        assert_eq!(frame_spandrels_opaque(base, true, true), (true, true));
        let sb = with_glass(base, GlassScope::Sidebar, 29);
        assert_eq!(frame_spandrels_opaque(sb, false, true), (true, true));
        assert_eq!(frame_spandrels_opaque(sb, true, false), (true, true));
        assert_eq!(frame_spandrels_opaque(sb, true, true), (true, false));
        let sb0 = with_glass(base, GlassScope::Sidebar, 0);
        assert_eq!(frame_spandrels_opaque(sb0, true, true), (true, true));
        let win = with_glass(base, GlassScope::Window, 35);
        assert_eq!(frame_spandrels_opaque(win, false, true), (false, false));
        let win0 = with_glass(base, GlassScope::Window, 0);
        assert_eq!(frame_spandrels_opaque(win0, false, true), (true, true));
    }
    assert_eq!(
        webview_corner_clip(14.0, CornerMask::ALL, true),
        (0.0, CornerMask::NONE)
    );
    assert_eq!(
        webview_corner_clip(14.0, CornerMask::ALL, false),
        (13.5, CornerMask::ALL)
    );
    assert_eq!(
        webview_corner_clip(17.75, CornerMask::BOTTOM_LEFT, false),
        (17.25, CornerMask::BOTTOM_LEFT)
    );
    assert_eq!(
        webview_corner_clip(0.25, CornerMask::ALL, false),
        (0.0, CornerMask::NONE)
    );
    assert_eq!(
        webview_corner_clip(14.0, CornerMask::NONE, false),
        (0.0, CornerMask::NONE)
    );
}

#[test]
fn corner_pixel_model_has_zero_seam_behind_opaque_spandrels_and_zero_outer_page_bleed() {
    for sf in [1.0f32, 1.5, 2.0] {
        for r_pt in [10.0f32, 12.0, 15.0, 18.75] {
            let (r_out, bw) = (r_pt * sf, FRAME_BORDER_PT * sf);
            let r_in = r_out - bw;
            let pad = r_out.ceil();
            let inset = (bw * 0.5).ceil().min(r_out);
            let mid = (r_out - inset).max(0.0);
            let bx = -(pad - inset).round();
            let (glass_r, _) = webview_corner_clip(r_pt - FRAME_BORDER_PT, CornerMask::ALL, false);
            let (mut glass_before, mut glass_after) = (0.0f32, 0.0f32);
            for y in (bw.floor() as i32)..=(pad as i32) {
                for x in (bw.floor() as i32)..=(pad as i32) {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    if px < bw || py < bw {
                        continue;
                    }
                    let f_out = rrect_sdf(px, py, 0.0, 0.0, r_out);
                    let f_in = f_out + bw;
                    let a_b = (0.5 - f_out).clamp(0.0, 1.0) * (0.5 + f_in).clamp(0.0, 1.0);
                    let a_sp = if (x as f32) < pad && (y as f32) < pad {
                        (0.5 + rrect_sdf(px, py, bx, bx, pad + mid) + pad).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    // Opaque spandrel + unclipped web layer (both opaque frame & 0.12 modal border):
                    // zero wallpaper weight everywhere (a_w=1) and zero page outside r_out.
                    for b_alpha in [1.0f32, 0.12] {
                        let a_gpui = a_b * b_alpha + a_sp * (1.0 - a_b * b_alpha);
                        if f_out >= 0.0 {
                            assert_eq!(1.0 - a_gpui, 0.0, "sf={sf} r={r_pt} ({x},{y})");
                        }
                    }
                    // Translucent glass spandrel (worst case a_sp=0 outside, 0.65 inside,
                    // diagonal Core Animation coverage ca_aa=0.75): zero page outside r_out.
                    let web_a = |rw: f32| {
                        let (qx, qy) = ((bw + rw) - px, (bw + rw) - py);
                        let ws = if qx > 0.0 && qy > 0.0 {
                            qx.hypot(qy) - rw
                        } else {
                            -10.0
                        };
                        (0.5 - ws / 1.5).clamp(0.0, 1.0)
                    };
                    let aw_after = web_a(glass_r * sf);
                    if f_out >= 0.0 {
                        assert_eq!((1.0 - a_b) * aw_after, 0.0, "glass sf={sf} r={r_pt}");
                    }
                    if f_in <= 0.5 {
                        let a_g = a_b + a_sp * 0.65 * (1.0 - a_b);
                        glass_before = glass_before.max((1.0 - a_g) * (1.0 - web_a(r_in)));
                        glass_after = glass_after.max((1.0 - a_g) * (1.0 - aw_after));
                    }
                }
            }
            assert!(glass_after <= glass_before, "sf={sf} r={r_pt}");
        }
    }
}
