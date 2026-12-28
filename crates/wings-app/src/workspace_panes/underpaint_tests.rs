//! Regression checks for omitting duplicate opaque workspace canvas and stage underpaint quads
//! while preserving fallbacks for startup, empty, loading, secondary routes, backdrops, fade, and
//! non-opaque colors in both themes and both pane orientations.

use gpui::{
    Bounds, Hsla, Quad, ScaledPixels, Styled, TestAppContext, VisualTestContext, WindowHandle, div,
    point, px, size,
};
use wings_shell::frame::center_slot_background;
use wings_shell::model::NavDestination;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::artwork::Artwork;
use wings_ui::{Backdrop, CustomSkin, Glass, GlassScope, ThemeMode, ThemeSkin, WindowLook};

use super::{bg_unless_covered, shell_covers_chat};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn open_golden(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.transcript.has_session = true;
    loaded.transcript.messages.push(TranscriptMessage {
        id: "m1".to_owned(),
        role: MessageRole::User,
        content: "hello".to_owned(),
        ..TranscriptMessage::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "m2".to_owned(),
        role: MessageRole::Assistant,
        content: "world".to_owned(),
        ..TranscriptMessage::default()
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1360.0), px(761.0)));
    vcx.run_until_parked();
    (win, vcx)
}

fn is_plain_solid(q: &Quad, color: Hsla) -> bool {
    q.background.as_solid() == Some(color)
        && q.corner_radii == Default::default()
        && q.border_widths == Default::default()
}

fn rect_approx(a: Bounds<ScaledPixels>, b: Bounds<ScaledPixels>) -> bool {
    (a.origin.x.0 - b.origin.x.0).abs() <= 1.0
        && (a.origin.y.0 - b.origin.y.0).abs() <= 1.0
        && (a.size.width.0 - b.size.width.0).abs() <= 1.0
        && (a.size.height.0 - b.size.height.0).abs() <= 1.0
}

fn count_full_canvas(vcx: &mut VisualTestContext, color: Hsla) -> usize {
    vcx.update(|w, _| {
        let full = Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            w.viewport_size().scale(w.scale_factor()),
        );
        w.painted_quads()
            .iter()
            .filter(|q| {
                if !is_plain_solid(q, color) {
                    return false;
                }
                let clip = q.bounds.intersect(&q.content_mask.bounds);
                clip.origin.x <= full.origin.x
                    && clip.origin.y <= full.origin.y
                    && clip.right() >= full.right()
                    && clip.bottom() >= full.bottom()
            })
            .count()
    })
}

fn count_stage_wrapper(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    color: Hsla,
) -> usize {
    let center = vcx.debug_bounds("portal-center-slot").expect("center slot");
    let scroll = win
        .read_with(vcx, |ws, _| ws.transcript_scroll.bounds())
        .expect("transcript scroll bounds");
    vcx.update(|w, _| {
        let target = Bounds::new(
            point(scroll.left(), scroll.top()),
            size(scroll.size.width, center.bottom() - scroll.top()),
        )
        .scale(w.scale_factor());
        w.painted_quads()
            .iter()
            .filter(|q| {
                is_plain_solid(q, color)
                    && rect_approx(q.bounds.intersect(&q.content_mask.bounds), target)
            })
            .count()
    })
}

fn render_with(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    f: impl FnOnce(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>),
) {
    win.update(vcx, |ws, _, cx| {
        f(ws, cx);
        ws.theme.set_global(cx);
        cx.notify();
    })
    .expect("update workspace");
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn plain_chat_omits_duplicate_canvas_and_stage_in_both_themes_and_orientations(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = open_golden(cx);
    for (w, h) in [(1360.0, 761.0), (560.0, 800.0)] {
        vcx.simulate_resize(size(px(w), px(h)));
        vcx.run_until_parked();
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            for flipped in [false, true] {
                render_with(win, &mut vcx, |ws, _| {
                    ws.shell.active_nav = NavDestination::Chats;
                    ws.shell.panes_flipped = flipped;
                    ws.workspace.transcript.session_loading = false;
                    ws.theme = ws
                        .theme
                        .with_skin(ThemeSkin::Portal)
                        .with_mode(mode)
                        .with_backdrop(Backdrop::NONE);
                });
                let (canvas, stage, covered) = win
                    .read_with(&vcx, |ws, _| {
                        assert!(!ws.workspace.transcript.messages.is_empty());
                        (
                            ws.theme.canvas_fill(),
                            center_slot_background(false, &ws.theme),
                            shell_covers_chat(ws, &ws.theme),
                        )
                    })
                    .expect("read theme");
                assert!(covered, "{w}x{h} {mode:?} flipped={flipped}");
                assert_eq!(
                    count_full_canvas(&mut vcx, canvas),
                    1,
                    "expected 1 canvas quad: {w}x{h} {mode:?} flipped={flipped}"
                );
                assert_eq!(
                    count_stage_wrapper(win, &mut vcx, stage),
                    0,
                    "expected 0 stage-wrapper quads: {w}x{h} {mode:?} flipped={flipped}"
                );
                let plain_total = vcx.update(|win, _| win.painted_quads().len());

                // Enabling non-zero fade disables the elision and restores both exact quads.
                let faded = WindowLook {
                    glass: None,
                    fade: 1,
                };
                render_with(win, &mut vcx, |ws, _| {
                    ws.theme = ws.theme.with_backdrop(Backdrop {
                        artwork: None,
                        dark: faded,
                        light: faded,
                    });
                });
                assert_eq!(
                    count_full_canvas(&mut vcx, canvas),
                    2,
                    "expected 2 canvas quads with fade: {w}x{h} {mode:?} flipped={flipped}"
                );
                assert_eq!(
                    count_stage_wrapper(win, &mut vcx, stage),
                    1,
                    "expected 1 stage-wrapper quad with fade: {w}x{h} {mode:?} flipped={flipped}"
                );
                let faded_total = vcx.update(|win, _| win.painted_quads().len());
                assert_eq!(
                    faded_total - plain_total,
                    2,
                    "expected exactly 2 restored quads: {w}x{h} {mode:?} flipped={flipped}"
                );
            }
        }
    }
}

#[gpui::test]
fn underpaint_guards_keep_fills_for_fallbacks_and_non_opaque_colors(cx: &mut TestAppContext) {
    let opaque = Hsla {
        h: 0.5,
        s: 0.2,
        l: 0.3,
        a: 1.0,
    };
    let semi = Hsla { a: 0.99, ..opaque };
    let clear = Hsla { a: 0.0, ..opaque };
    assert!(
        bg_unless_covered(div(), opaque, true)
            .style()
            .background
            .is_none()
    );
    assert!(
        bg_unless_covered(div(), opaque, false)
            .style()
            .background
            .is_some()
    );
    assert!(
        bg_unless_covered(div(), semi, true)
            .style()
            .background
            .is_some()
    );
    assert!(
        bg_unless_covered(div(), clear, true)
            .style()
            .background
            .is_some()
    );

    let (win, mut vcx) = open_golden(cx);
    let read_covered = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| shell_covers_chat(ws, &ws.theme))
            .expect("read covered")
    };

    // Sidebar glass, window glass, artwork on Portal, and non-zero fade disable elision.
    for look in [
        WindowLook {
            glass: Some(Glass {
                tint: 50,
                scope: GlassScope::Sidebar,
                ..Default::default()
            }),
            fade: 0,
        },
        WindowLook {
            glass: Some(Glass {
                tint: 50,
                scope: GlassScope::Window,
                ..Default::default()
            }),
            fade: 0,
        },
        WindowLook {
            glass: None,
            fade: 30,
        },
    ] {
        render_with(win, &mut vcx, |ws, _| {
            ws.theme = ws
                .theme
                .with_skin(ThemeSkin::Portal)
                .with_backdrop(Backdrop {
                    artwork: None,
                    dark: look,
                    light: look,
                });
        });
        assert!(!read_covered(&vcx), "look={look:?}");
    }

    render_with(win, &mut vcx, |ws, _| {
        ws.theme = ws
            .theme
            .with_skin(ThemeSkin::Portal)
            .with_backdrop(Backdrop {
                artwork: Some(Artwork::Ascend),
                dark: WindowLook::SOLID,
                light: WindowLook::SOLID,
            });
    });
    assert!(!read_covered(&vcx), "portal artwork must fall back");

    // Noir and custom skins suppress artwork (`owns_surfaces`) and keep elision when opaque.
    render_with(win, &mut vcx, |ws, _| {
        ws.theme = ws.theme.with_skin(ThemeSkin::Noir);
    });
    assert!(read_covered(&vcx), "noir owns surfaces");
    let noir_canvas = win
        .read_with(&vcx, |ws, _| ws.theme.canvas_fill())
        .expect("noir canvas");
    assert_eq!(count_full_canvas(&mut vcx, noir_canvas), 1);

    render_with(win, &mut vcx, |ws, _| {
        ws.theme = ws
            .theme
            .with_custom_skin(CustomSkin::builtin("classic").expect("classic skin"))
            .with_backdrop(Backdrop::NONE);
    });
    assert!(read_covered(&vcx), "classic custom skin owns surfaces");

    // Secondary route, loading, and empty transcript restore both canvas quads.
    render_with(win, &mut vcx, |ws, _| {
        ws.theme = ws
            .theme
            .with_skin(ThemeSkin::Portal)
            .with_mode(ThemeMode::Dark)
            .with_backdrop(Backdrop::NONE);
        ws.shell.active_nav = NavDestination::Settings;
    });
    assert!(!read_covered(&vcx));
    let canvas = win
        .read_with(&vcx, |ws, _| ws.theme.canvas_fill())
        .expect("canvas");
    assert_eq!(count_full_canvas(&mut vcx, canvas), 2);

    render_with(win, &mut vcx, |ws, _| {
        ws.shell.active_nav = NavDestination::Chats;
        ws.workspace.transcript.session_loading = true;
    });
    assert!(!read_covered(&vcx));
    assert_eq!(count_full_canvas(&mut vcx, canvas), 2);

    render_with(win, &mut vcx, |ws, _| {
        ws.workspace.transcript.session_loading = false;
        ws.workspace.transcript.messages.clear();
    });
    assert!(!read_covered(&vcx));
    assert_eq!(count_full_canvas(&mut vcx, canvas), 2);
}
