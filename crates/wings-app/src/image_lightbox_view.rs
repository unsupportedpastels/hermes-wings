//! Deferred GPUI rendering for the image lightbox stage, toolbar pill, bottom bar, and backdrop.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, BoxShadow, DispatchPhase, Div, ElementId, ImageSource, InteractiveElement,
    IntoElement, MouseButton, ObjectFit, ParentElement, PinchEvent, Pixels, Point, SharedString,
    Stateful, StatefulInteractiveElement, Styled, StyledImage, accesskit::Role, canvas, div, img,
    point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::{design, px};
use wings_ui::theme::css_shadow_blur;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};
use wings_ui::z_order::{LIGHTBOX, LIGHTBOX_BACKDROP, deferred_layer};

use super::controls::{
    self, CONTENT_GAP_PX, DownloadState, MAX_SCALE, MIN_SCALE, SYNC_DECODE_PIXELS, ScrollOutcome,
    StageLayout, TOOLBAR_H_PX, decode_guarded_render_image,
};
use super::{
    CARD_GAP_PX, CARD_PAD_PX, ImageLightboxItem, PLACEHOLDER_MIN_H_PX, PLACEHOLDER_MIN_W_PX, Ws,
    WsCx, build_guarded_image, close, other_modal_open, reset_zoom, resolve_cached_image,
    schedule_decode_if_needed, start_download, step_gallery, zoom_by_button,
};
use crate::image_context_menu;

const TOOL_BTN_PX: f32 = 32.0;
const TOOL_ICON_PX: f32 = 16.0;
/// Corner inset for the overlay Save button at 1x (`right-2 top-2`, `zoomable-image.tsx:354`).
const ACTION_INSET_PX: f32 = 8.0;
/// Hover group pairing the image frame with its corner Save button (`group/lightbox`).
const LIGHTBOX_IMAGE_GROUP: &str = "portal-image-lightbox-group";
/// Backdrop opacity under Portal shell (`portal-floating.css:337` overrides `bg-black/60` in
/// `zoomable-image.tsx:240` to `color-mix(in srgb, var(--portal-raw-black) 70%, transparent)`).
const SCRIM_OPACITY: f32 = 0.70;

fn lightbox_scrim(theme: &Theme) -> gpui::Hsla {
    theme.color(colors::PORTAL_RAW_BLACK).opacity(SCRIM_OPACITY)
}

/// Matches Tailwind `shadow-2xl` on the lightbox `<img>` (`zoomable-image.tsx:250`), scaled with
/// the CSS transform so the shadow stays proportional to the zoomed image.
fn image_shadow(theme: &Theme, scale: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme.color(colors::PORTAL_RAW_BLACK).opacity(0.25),
        offset: point(px(0.0), px(25.0 * scale)),
        blur_radius: css_shadow_blur(50.0 * scale),
        spread_radius: px(-12.0 * scale),
        inset: false,
    }]
}

/// Matches Tailwind `shadow-lg` on the floating toolbar pill (`zoomable-image.tsx:274`).
fn toolbar_shadow(theme: &Theme) -> Vec<BoxShadow> {
    let color = theme.color(colors::PORTAL_RAW_BLACK).opacity(0.10);
    vec![
        BoxShadow {
            color,
            offset: point(px(0.0), px(10.0)),
            blur_radius: css_shadow_blur(15.0),
            spread_radius: px(-3.0),
            inset: false,
        },
        BoxShadow {
            color,
            offset: point(px(0.0), px(4.0)),
            blur_radius: css_shadow_blur(6.0),
            spread_radius: px(-4.0),
            inset: false,
        },
    ]
}

fn tool_btn(
    id: &'static str,
    glyph: AnyElement,
    tooltip: &'static str,
    disabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let (hover_bg, hover_ink, rest_ink) = (
        theme.control_hover(),
        theme.text_primary(),
        theme.text_secondary(),
    );
    let tip_theme = *theme;
    div()
        .id(ElementId::Name(SharedString::new_static(id)))
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(tooltip)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(TOOL_BTN_PX))
        .rounded(px(999.0))
        .text_color(rest_ink)
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        })
        .when(disabled, |el| el.opacity(0.5))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            tooltip_view(tooltip, tip_theme, cx)
        })
        .child(glyph)
}

fn toolbar_pill(ws: &Ws, theme: &Theme, cx: &WsCx<'_>) -> Stateful<Div> {
    let lb = &ws.image_lightbox;
    let has_gallery = lb.gallery.len() > 1;
    let can_prev = has_gallery && lb.gallery_index > 0;
    let can_next = has_gallery && lb.gallery_index + 1 < lb.gallery.len();
    let can_out = lb.view.scale > MIN_SCALE + 1e-4;
    let can_in = lb.view.scale < MAX_SCALE - 1e-4;
    let ink = theme.text_secondary();
    let pct = format!("{}%", (lb.view.scale * 100.0).round() as u32);
    let (hover_bg, hover_ink, tip_theme) = (theme.control_hover(), theme.text_primary(), *theme);

    let weak_prev = cx.entity().downgrade();
    let prev = tool_btn(
        "portal-image-lightbox-prev",
        icon(Icon::ChevronLeft, TOOL_ICON_PX, ink).into_any_element(),
        strings::DESKTOP_PREVIOUS_IMAGE,
        !can_prev,
        theme,
    )
    .on_click(move |_, w, cx| {
        cx.stop_propagation();
        if can_prev {
            let _ = weak_prev.update(cx, |ws, cx| {
                step_gallery(ws, -1, Some(w), cx);
            });
        }
    });

    let weak_out = cx.entity().downgrade();
    let zoom_out = tool_btn(
        "portal-image-lightbox-zoom-out",
        icon(Icon::ZoomOut, TOOL_ICON_PX, ink).into_any_element(),
        strings::DESKTOP_ZOOM_OUT,
        !can_out,
        theme,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        if can_out {
            let _ = weak_out.update(cx, |ws, cx| zoom_by_button(ws, -1, cx));
        }
    });

    let weak_reset = cx.entity().downgrade();
    let reset = div()
        .id("portal-image-lightbox-zoom-reset")
        .debug_selector(|| "portal-image-lightbox-zoom-reset".to_owned())
        .role(Role::Button)
        .aria_label(strings::DESKTOP_RESET_ZOOM)
        .min_w(px(56.0))
        .h(px(TOOL_BTN_PX))
        .px(px(8.0))
        .rounded(px(999.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(ink)
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            tooltip_view(strings::DESKTOP_RESET_ZOOM, tip_theme, cx)
        })
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_reset.update(cx, reset_zoom);
        })
        .child(SharedString::from(pct));

    let weak_in = cx.entity().downgrade();
    let zoom_in = tool_btn(
        "portal-image-lightbox-zoom-in",
        icon(Icon::ZoomIn, TOOL_ICON_PX, ink).into_any_element(),
        strings::DESKTOP_ZOOM_IN,
        !can_in,
        theme,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        if can_in {
            let _ = weak_in.update(cx, |ws, cx| zoom_by_button(ws, 1, cx));
        }
    });

    let weak_next = cx.entity().downgrade();
    let next = tool_btn(
        "portal-image-lightbox-next",
        icon(Icon::ChevronRight, TOOL_ICON_PX, ink).into_any_element(),
        strings::DESKTOP_NEXT_IMAGE,
        !can_next,
        theme,
    )
    .on_click(move |_, w, cx| {
        cx.stop_propagation();
        if can_next {
            let _ = weak_next.update(cx, |ws, cx| {
                step_gallery(ws, 1, Some(w), cx);
            });
        }
    });

    div()
        .id("portal-image-lightbox-toolbar")
        .debug_selector(|| "portal-image-lightbox-toolbar".to_owned())
        .role(Role::Toolbar)
        .h(px(TOOLBAR_H_PX))
        .px(px(4.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(999.0))
        .bg(theme.canvas().opacity(0.85))
        .border_1()
        .border_color(theme.border_floating().opacity(0.70))
        .shadow(toolbar_shadow(theme))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(has_gallery, |el| el.child(prev))
        .child(zoom_out)
        .child(reset)
        .child(zoom_in)
        .when(has_gallery, |el| el.child(next))
}

/// Top-right circular Save button overlaying the image (`ImageActionButton`, `zoomable-image.tsx:263-269`).
/// Rides the scaled image's top-right corner at fixed 32x32 size with `8 * scale` inset (matching
/// `right-2 top-2` inside the scaled wrapper plus `origin-top-right scale(1/scale)`).
fn download_action_btn(
    ws: &Ws,
    item: &ImageLightboxItem,
    scale: f32,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Stateful<Div> {
    let saving = matches!(
        &ws.image_lightbox.download,
        DownloadState::Saving { target } if target == &item.attachment_id
    );
    let glyph = if saving {
        spinner(TOOL_ICON_PX, theme.text_secondary()).into_any_element()
    } else {
        icon(Icon::Updates, TOOL_ICON_PX, theme.text_secondary()).into_any_element()
    };
    let tip = if saving {
        strings::DESKTOP_SAVING_IMAGE
    } else {
        strings::DESKTOP_DOWNLOAD_IMAGE
    };
    let weak_dl = cx.entity().downgrade();
    let inset = ACTION_INSET_PX * scale;
    tool_btn("portal-image-lightbox-download", glyph, tip, saving, theme)
        .absolute()
        .top(px(inset))
        .right(px(inset))
        .bg(theme.canvas().opacity(0.80))
        .border_1()
        .border_color(theme.border_floating().opacity(0.70))
        .shadow(vec![BoxShadow {
            color: theme.color(colors::PORTAL_RAW_BLACK).opacity(0.05),
            offset: point(px(0.0), px(1.0)),
            blur_radius: css_shadow_blur(2.0),
            spread_radius: px(0.0),
            inset: false,
        }])
        .when(!saving, |el| {
            el.opacity(0.0)
                .group_hover(LIGHTBOX_IMAGE_GROUP, |s| s.opacity(1.0))
        })
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            if !saving {
                let _ = weak_dl.update(cx, |ws, cx| start_download(ws, w, cx));
            }
        })
}

fn render_status_body(sel: &'static str, text: &'static str, loading: bool, theme: &Theme) -> Div {
    div()
        .debug_selector(move || sel.to_owned())
        .min_w(px(PLACEHOLDER_MIN_W_PX))
        .min_h(px(PLACEHOLDER_MIN_H_PX))
        .px(px(CARD_PAD_PX))
        .py(px(CARD_PAD_PX))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(CARD_GAP_PX))
        .rounded(px(radius::RADIUS_LG))
        .bg(theme.canvas().opacity(0.90))
        .border_1()
        .border_color(theme.border_floating().opacity(0.70))
        .shadow(image_shadow(theme, 1.0))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_secondary())
        .child(if loading {
            spinner(14.0, theme.text_secondary()).into_any_element()
        } else {
            icon(Icon::Image, 16.0, theme.text_tertiary()).into_any_element()
        })
        .child(SharedString::new_static(text))
}

fn resolve_display(
    ws: &Ws,
    item: &ImageLightboxItem,
) -> (Option<ImageSource>, Option<(u32, u32)>, bool) {
    if let Some(rendered) = item.rendered.as_ref() {
        return (
            Some(ImageSource::Render(Arc::clone(rendered))),
            item.dims,
            false,
        );
    }
    if item.invalid_raster {
        return (None, None, true);
    }
    // Wait for bounded off-thread decode instead of passing the full-resolution encoded image
    // straight to GPUI (which would decode all native pixels on the UI/asset thread).
    if item.decode_fallback
        && let Some(image) = item.image.as_ref()
    {
        return (
            Some(ImageSource::Image(Arc::clone(image))),
            item.dims,
            false,
        );
    }
    if ws.image_lightbox.pending_decode_side.is_none()
        && item.image.is_none()
        && let Some(cached) = resolve_cached_image(
            &ws.workspace.transcript,
            &item.attachment_id,
            item.fallback_key.as_deref(),
        )
    {
        return match build_guarded_image(cached) {
            Some((image, dims)) if u64::from(dims.0) * u64::from(dims.1) <= SYNC_DECODE_PIXELS => {
                let target = controls::target_decode_max_side(
                    dims,
                    ws.image_lightbox.viewport,
                    ws.image_lightbox.effective_scale_factor(),
                    ws.image_lightbox.view.scale,
                );
                let src = decode_guarded_render_image(&image, target).map_or_else(
                    || ImageSource::Image(image),
                    |(r, _)| ImageSource::Render(r),
                );
                (Some(src), Some(dims), false)
            }
            Some((_, dims)) => (None, Some(dims), false),
            None => (None, None, true),
        };
    }
    (None, item.dims, false)
}

fn open_menu(ws: &mut Ws, position: Point<Pixels>, cx: &mut WsCx<'_>) {
    let Some(item) = ws.image_lightbox.open.as_ref() else {
        return;
    };
    let (id, label) = (item.attachment_id.clone(), item.label.clone());
    image_context_menu::open(ws, &id, &label, position, cx);
}

fn render_loaded_stage(
    ws: &Ws,
    item: &ImageLightboxItem,
    source: ImageSource,
    layout: Option<StageLayout>,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Div {
    let scale = if layout.is_some() {
        ws.image_lightbox.view.scale
    } else {
        1.0
    };
    let corner_r = radius::RADIUS_LG * scale;
    let fb_theme = *theme;
    let img_id = ElementId::Name(SharedString::from(format!(
        "portal-image-lightbox-img-{}",
        item.attachment_id
    )));
    let image_el = img(source)
        .object_fit(ObjectFit::Contain)
        .rounded(px(corner_r))
        .debug_selector(|| "portal-image-lightbox-img".to_owned())
        .when(layout.is_some(), |el| el.size_full())
        .when(layout.is_none(), |el| el.max_w_full().max_h_full())
        .with_fallback(move || {
            render_status_body(
                "portal-image-lightbox-error",
                strings::DESKTOP_IMAGE_PREVIEW_FAILED,
                false,
                &fb_theme,
            )
            .into_any_element()
        })
        .id(img_id);
    let dragging = ws.image_lightbox.view.is_dragging();
    let zoomed = ws.image_lightbox.view.scale > 1.0 + 1e-4;
    let (w_r, w_down, w_move, w_up, w_up_out, w_scroll) = (
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
    );
    let stage_center = Rc::clone(&ws.image_lightbox.stage_center);
    let stage = div()
        .id("portal-image-lightbox-stage")
        .debug_selector(|| "portal-image-lightbox-image".to_owned())
        .role(Role::Image)
        .aria_label(item.label.clone())
        .when(layout.is_some(), |el| el.size_full())
        .when(layout.is_none(), |el| el.min_w_0().min_h_0())
        .rounded(px(corner_r))
        .overflow_hidden()
        .when(zoomed && !dragging, Styled::cursor_grab)
        .when(zoomed && dragging, Styled::cursor_grabbing)
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            cx.stop_propagation();
            let _ = w_r.update(cx, |ws, cx| open_menu(ws, ev.position, cx));
        })
        .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
            cx.stop_propagation();
            let _ = w_down.update(cx, |ws, cx| {
                ws.image_lightbox
                    .view
                    .begin_drag(design(ev.position.x), design(ev.position.y));
                cx.notify();
            });
        })
        .on_mouse_move(move |ev, _, cx| {
            if ev.dragging() {
                let _ = w_move.update(cx, |ws, cx| {
                    if ws
                        .image_lightbox
                        .view
                        .move_drag(design(ev.position.x), design(ev.position.y))
                    {
                        cx.notify();
                    }
                });
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            let _ = w_up.update(cx, |ws, cx| {
                if ws.image_lightbox.view.end_drag() {
                    cx.notify();
                }
            });
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            let _ = w_up_out.update(cx, |ws, cx| {
                if ws.image_lightbox.view.end_drag() {
                    cx.notify();
                }
            });
        })
        .on_scroll(move |ev, w, cx| {
            cx.stop_propagation();
            let _ = w_scroll.update(cx, |ws, cx| {
                let center = ws.image_lightbox.fallback_stage_center();
                match ws
                    .image_lightbox
                    .view
                    .handle_scroll(ev, center, Instant::now())
                {
                    ScrollOutcome::None => {}
                    ScrollOutcome::Changed => {
                        schedule_decode_if_needed(ws, cx);
                        cx.notify();
                    }
                    ScrollOutcome::Step(dir) => {
                        step_gallery(ws, dir, Some(w), cx);
                    }
                }
            });
        })
        .child(image_el);
    div()
        .group(LIGHTBOX_IMAGE_GROUP)
        .when_some(layout, |el, l| {
            el.absolute()
                .left(px(l.left))
                .top(px(l.top))
                .w(px(l.draw_w))
                .h(px(l.draw_h))
        })
        .when(layout.is_none(), |el| el.relative().min_w_0().min_h_0())
        .rounded(px(corner_r))
        .shadow(image_shadow(theme, scale))
        .when(layout.is_none(), |el| {
            el.on_children_prepainted(move |bounds, _, _| {
                if let Some(b) = bounds.first() {
                    stage_center.set(Some((
                        design(b.origin.x + b.size.width * 0.5),
                        design(b.origin.y + b.size.height * 0.5),
                    )));
                }
            })
        })
        .child(stage)
        .child(download_action_btn(ws, item, scale, theme, cx))
}

/// Frameless image + floating zoom toolbar (`zoomable-image.tsx:198-200`, `data-variant="media-lightbox"`).
fn lightbox_content(
    ws: &Ws,
    item: &ImageLightboxItem,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Stateful<Div> {
    let dialog_label = if item.label.trim().is_empty() {
        strings::DESKTOP_IMAGE_ATTACH.to_owned()
    } else {
        item.label.clone()
    };
    let root = div()
        .id("portal-image-lightbox")
        .debug_selector(|| "portal-image-lightbox".to_owned())
        .role(Role::Dialog)
        .aria_label(dialog_label)
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular());
    let (image, dims, invalid) = resolve_display(ws, item);
    if let Some(source) = image {
        let layout = dims
            .zip(ws.image_lightbox.viewport)
            .and_then(|(d, v)| controls::stage_layout(d, v, &ws.image_lightbox.view));
        if let Some(l) = layout {
            // Keep the fixed 1x layout center so wheel/pinch zoom never drifts (`zoomable-image.tsx:167-170`).
            ws.image_lightbox.stage_center.set(Some(l.base_center));
            let toolbar_row = div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(l.toolbar_top))
                .flex()
                .justify_center()
                .child(toolbar_pill(ws, theme, cx));
            return root
                .absolute()
                .inset_0()
                .child(render_loaded_stage(ws, item, source, Some(l), theme, cx))
                .child(toolbar_row);
        }
        return root
            .flex()
            .flex_col()
            .items_center()
            .gap(px(CONTENT_GAP_PX))
            .child(render_loaded_stage(ws, item, source, None, theme, cx))
            .child(toolbar_pill(ws, theme, cx));
    }
    let (sel, text, loading) = if invalid {
        (
            "portal-image-lightbox-error",
            strings::DESKTOP_IMAGE_PREVIEW_FAILED,
            false,
        )
    } else if item.image.is_none()
        && ws.group_chats.active_room.is_none()
        && ws
            .live
            .media_viewport
            .tracker
            .is_failed(&item.attachment_id)
    {
        (
            "portal-image-lightbox-download-failed",
            strings::DESKTOP_IMAGE_DOWNLOAD_FAILED,
            false,
        )
    } else {
        (
            "portal-image-lightbox-loading",
            strings::COMMON_LOADING,
            true,
        )
    };
    root.flex()
        .flex_col()
        .items_center()
        .gap(px(CONTENT_GAP_PX))
        .child(render_status_body(sel, text, loading, theme))
        .child(toolbar_pill(ws, theme, cx))
}

/// Mounts the deferred image lightbox (backdrop and centered card) and image menu onto `root`.
/// Does no work when the viewer and image menu are closed.
pub(crate) fn attach_lightbox(ws: &Ws, root: Div, theme: &Theme, cx: &WsCx<'_>) -> Div {
    let root = image_context_menu::attach(ws, root, theme, cx);
    let Some(item) = ws.image_lightbox.open.as_ref() else {
        return root;
    };
    if other_modal_open(ws) {
        return root;
    }
    let weak_bg = cx.entity().downgrade();
    let backdrop = div()
        .id("portal-image-lightbox-backdrop")
        .debug_selector(|| "portal-image-lightbox-backdrop".to_owned())
        .role(Role::Button)
        .aria_label(strings::COMMON_CLOSE)
        .absolute()
        .inset_0()
        .bg(lightbox_scrim(theme))
        .occlude()
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak_bg.update(cx, |ws, cx| close(ws, Some(window), cx));
        });
    let dragging = ws.image_lightbox.view.is_dragging();
    let (weak_move, weak_up, weak_pinch) = (
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
    );
    // Registered via window.on_mouse_event rather than div().on_pinch because GPUI's on_pinch
    // gates on hitbox.is_hovered(), which returns false after any keyboard press (e.g. ArrowRight).
    let pinch_guard = canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let weak = weak_pinch.clone();
            window.on_mouse_event(move |ev: &PinchEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                cx.stop_propagation();
                let _ = weak.update(cx, |ws, cx| {
                    if ws.image_lightbox.open.is_none() || ws.image_lightbox.menu.is_some() {
                        return;
                    }
                    let center = ws.image_lightbox.fallback_stage_center();
                    if ws.image_lightbox.view.handle_pinch(ev, center) {
                        schedule_decode_if_needed(ws, cx);
                        cx.notify();
                    }
                });
            });
        },
    )
    .size_0();
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(pinch_guard)
        .when(dragging, |el| {
            el.on_mouse_move(move |ev, _, cx| {
                if ev.dragging() {
                    let _ = weak_move.update(cx, |ws, cx| {
                        if ws
                            .image_lightbox
                            .view
                            .move_drag(design(ev.position.x), design(ev.position.y))
                        {
                            cx.notify();
                        }
                    });
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                let _ = weak_up.update(cx, |ws, cx| {
                    if ws.image_lightbox.view.end_drag() {
                        cx.notify();
                    }
                });
            })
        })
        .child(lightbox_content(ws, item, theme, cx));
    root.child(deferred_layer(backdrop, LIGHTBOX_BACKDROP))
        .child(deferred_layer(sheet, LIGHTBOX))
}
