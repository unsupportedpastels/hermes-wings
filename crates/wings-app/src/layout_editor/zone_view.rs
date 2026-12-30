//! Full-window interactive zone grid editor: click to split, Shift flips, drag to merge,
//! drag shared edges to resize, and save as a reusable guillotine split template.

use gpui::{
    AnyElement, BorderStyle, Bounds, Context, Deferred, InteractiveElement, IntoElement,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun,
    Window, anchored, canvas, div, fill, outline, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::workspace::WingsWorkspace;

use super::grid::{
    GridLayout, MULTIPLIER, Orientation, drag_resizer, init_columns, init_grid, init_priority,
    init_rows, is_tree_expressible, merge_closure, model_to_resizers, model_to_zones,
    resizer_geometry, snap, split_zone,
};
use super::{
    DragResizer, DragSelect, SplitPreview, ZoneEditorState, close_zone_editor,
    merge_selected_zones, save_and_apply_zone,
};

type Ws = WingsWorkspace;

const RESIZER_HIT_PX: f32 = 10.0;
const DRAG_THRESHOLD: i32 = 80;

fn to_grid(pos: gpui::Point<Pixels>, bounds: Bounds<Pixels>) -> (i32, i32) {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let gx = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / w * MULTIPLIER as f32).round();
    let gy = ((f32::from(pos.y) - f32::from(bounds.origin.y)) / h * MULTIPLIER as f32).round();
    (
        (gx as i32).clamp(0, MULTIPLIER),
        (gy as i32).clamp(0, MULTIPLIER),
    )
}

fn hit_resizer(
    model: &GridLayout,
    pos: gpui::Point<Pixels>,
    bounds: Bounds<Pixels>,
) -> Option<usize> {
    let zones = model_to_zones(model)?;
    let resizers = model_to_resizers(model);
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let mx = f32::from(pos.x);
    let my = f32::from(pos.y);
    let scale = MULTIPLIER as f32;
    for (i, r) in resizers.iter().enumerate() {
        let Some(g) = resizer_geometry(r, &zones) else {
            continue;
        };
        match r.orientation {
            Orientation::Vertical => {
                let rx = ox + g.at as f32 / scale * w;
                let y0 = oy + g.from as f32 / scale * h;
                let y1 = oy + g.to as f32 / scale * h;
                if (mx - rx).abs() <= RESIZER_HIT_PX && my >= y0 - 4.0 && my <= y1 + 4.0 {
                    return Some(i);
                }
            }
            Orientation::Horizontal => {
                let ry = oy + g.at as f32 / scale * h;
                let x0 = ox + g.from as f32 / scale * w;
                let x1 = ox + g.to as f32 / scale * h;
                if (my - ry).abs() <= RESIZER_HIT_PX && mx >= x0 - 4.0 && mx <= x1 + 4.0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

fn set_template(ws: &mut Ws, next: GridLayout, cx: &mut Context<Ws>) {
    if let Some(z) = ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut()) {
        z.model = next;
        z.selection.clear();
        z.preview = None;
        z.drag_select = None;
        z.drag_resizer = None;
        cx.notify();
    }
}

fn render_canvas(zone: &ZoneEditorState, theme: &Theme, cx: &Context<Ws>) -> AnyElement {
    let model = zone.model.clone();
    let selection = zone.selection.clone();
    let preview = zone.preview;
    let drag_select = zone.drag_select;
    let slot = zone.canvas_bounds.clone();
    let slot_paint = zone.canvas_bounds.clone();
    let weak = cx.weak_entity();
    let zone_bg = theme.control();
    let sel_bg = theme.focus_ring().opacity(0.24);
    let border_col = theme.border_field();
    let ring = theme.focus_ring();
    let label_col = theme.text_primary();
    let thumb_col = theme.floating();

    div()
        .debug_selector(|| "portal-zone-editor-canvas".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_divider())
        .child(
            canvas(
                move |bounds, _, _| {
                    slot.set(Some(bounds));
                    bounds
                },
                move |bounds, _, window, cx| {
                    let ox = design(bounds.origin.x);
                    let oy = design(bounds.origin.y);
                    let w = design(bounds.size.width).max(1.0);
                    let h = design(bounds.size.height).max(1.0);
                    let scale = MULTIPLIER as f32;
                    let gap = 4.0_f32;
                    let zones = model_to_zones(&model).unwrap_or_default();
                    let font = gpui::font(wings_ui::faces::body());
                    let run_size = px(20.0);
                    for z in &zones {
                        let bx = ox + z.left as f32 / scale * w + gap;
                        let by = oy + z.top as f32 / scale * h + gap;
                        let bw = ((z.right - z.left) as f32 / scale * w - gap * 2.0).max(2.0);
                        let bh = ((z.bottom - z.top) as f32 / scale * h - gap * 2.0).max(2.0);
                        let rect = Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh)));
                        let chosen = selection.contains(&z.index);
                        window.paint_quad(fill(rect, if chosen { sel_bg } else { zone_bg }));
                        window.paint_quad(outline(
                            rect,
                            if chosen { ring } else { border_col },
                            BorderStyle::Solid,
                        ));
                        let text = SharedString::from(format!("{}", z.index + 1));
                        let run = TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: label_col,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let shaped = window
                            .text_system()
                            .shape_line(text, run_size, &[run], None);
                        let lx = px(bx) + (px(bw) - shaped.width) * 0.5;
                        let ly = px(by) + (px(bh) - run_size) * 0.5;
                        let _ = shaped.paint(
                            point(lx, ly),
                            run_size,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    if let Some(p) = preview
                        && let Some(z) = zones.get(p.zone)
                    {
                        let rect = match p.orientation {
                            Orientation::Vertical => {
                                let lx = ox + p.position as f32 / scale * w - 1.0;
                                let by = oy + z.top as f32 / scale * h + gap;
                                let bh =
                                    ((z.bottom - z.top) as f32 / scale * h - gap * 2.0).max(2.0);
                                Bounds::new(point(px(lx), px(by)), size(px(2.0), px(bh)))
                            }
                            Orientation::Horizontal => {
                                let ly = oy + p.position as f32 / scale * h - 1.0;
                                let bx = ox + z.left as f32 / scale * w + gap;
                                let bw =
                                    ((z.right - z.left) as f32 / scale * w - gap * 2.0).max(2.0);
                                Bounds::new(point(px(bx), px(ly)), size(px(bw), px(2.0)))
                            }
                        };
                        window.paint_quad(fill(rect, ring));
                    }
                    for r in model_to_resizers(&model) {
                        let Some(g) = resizer_geometry(&r, &zones) else {
                            continue;
                        };
                        let mid = (g.from + g.to) as f32 * 0.5 / scale;
                        let rect = match r.orientation {
                            Orientation::Vertical => {
                                let rx = ox + g.at as f32 / scale * w - 4.0;
                                let ry = oy + mid * h - 16.0;
                                Bounds::new(point(px(rx), px(ry)), size(px(8.0), px(32.0)))
                            }
                            Orientation::Horizontal => {
                                let rx = ox + mid * w - 16.0;
                                let ry = oy + g.at as f32 / scale * h - 4.0;
                                Bounds::new(point(px(rx), px(ry)), size(px(32.0), px(8.0)))
                            }
                        };
                        window.paint_quad(fill(rect, thumb_col));
                        window.paint_quad(outline(rect, ring, BorderStyle::Solid));
                    }
                    if let Some(ds) = drag_select.filter(|d| d.dragged) {
                        let l = ds.start.0.min(ds.current.0) as f32 / scale * w + ox;
                        let t = ds.start.1.min(ds.current.1) as f32 / scale * h + oy;
                        let rw = (ds.start.0 - ds.current.0).abs() as f32 / scale * w;
                        let rh = (ds.start.1 - ds.current.1).abs() as f32 / scale * h;
                        let rect = Bounds::new(point(px(l), px(t)), size(px(rw), px(rh)));
                        window.paint_quad(fill(rect, ring.opacity(0.14)));
                        window.paint_quad(outline(rect, ring, BorderStyle::Dashed));
                    }
                    let _ = &bounds;

                    let sb = slot_paint.clone();
                    let wd = weak.clone();
                    window.on_mouse_event(move |ev: &MouseDownEvent, _, _, cx| {
                        if ev.button != MouseButton::Left {
                            return;
                        }
                        let Some(b) = sb.get() else { return };
                        if !b.contains(&ev.position) {
                            return;
                        }
                        let pos = ev.position;
                        let shift = ev.modifiers.shift;
                        let _ = wd.update(cx, |ws, cx| {
                            let Some(z) =
                                ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                            else {
                                return;
                            };
                            z.shift = shift;
                            if let Some(idx) = hit_resizer(&z.model, pos, b) {
                                let resizers = model_to_resizers(&z.model);
                                let start_px = match resizers[idx].orientation {
                                    Orientation::Vertical => f32::from(pos.x),
                                    Orientation::Horizontal => f32::from(pos.y),
                                };
                                z.drag_resizer = Some(DragResizer {
                                    index: idx,
                                    start_px,
                                    applied: 0,
                                });
                                z.preview = None;
                                z.selection.clear();
                            } else {
                                let g = to_grid(pos, b);
                                z.drag_select = Some(DragSelect {
                                    start: g,
                                    current: g,
                                    dragged: false,
                                });
                            }
                            cx.notify();
                        });
                    });

                    let sb = slot_paint.clone();
                    let wm = weak.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, _, _, cx| {
                        let Some(b) = sb.get() else { return };
                        let pos = ev.position;
                        let shift = ev.modifiers.shift;
                        let _ = wm.update(cx, |ws, cx| {
                            let Some(z) =
                                ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                            else {
                                return;
                            };
                            z.shift = shift;
                            if let Some(dr) = z.drag_resizer.as_mut() {
                                let resizers = model_to_resizers(&z.model);
                                let Some(r) = resizers.get(dr.index) else {
                                    return;
                                };
                                let (cur_px, span) = match r.orientation {
                                    Orientation::Vertical => {
                                        (f32::from(pos.x), f32::from(b.size.width).max(1.0))
                                    }
                                    Orientation::Horizontal => {
                                        (f32::from(pos.y), f32::from(b.size.height).max(1.0))
                                    }
                                };
                                let total = snap(
                                    ((cur_px - dr.start_px) / span * MULTIPLIER as f32).round()
                                        as i32,
                                );
                                let step = total - dr.applied;
                                if step != 0 {
                                    let next = drag_resizer(&z.model, dr.index, step);
                                    if next != z.model {
                                        z.model = next;
                                        dr.applied = total;
                                        cx.notify();
                                    }
                                }
                                return;
                            }
                            if let Some(ds) = z.drag_select.as_mut() {
                                let g = to_grid(pos, b);
                                ds.current = g;
                                if (g.0 - ds.start.0).abs() > DRAG_THRESHOLD
                                    || (g.1 - ds.start.1).abs() > DRAG_THRESHOLD
                                {
                                    ds.dragged = true;
                                    let l = ds.start.0.min(g.0);
                                    let r = ds.start.0.max(g.0);
                                    let t = ds.start.1.min(g.1);
                                    let bot = ds.start.1.max(g.1);
                                    let hits: Vec<usize> = model_to_zones(&z.model)
                                        .unwrap_or_default()
                                        .into_iter()
                                        .filter(|zn| {
                                            zn.left < r
                                                && zn.right > l
                                                && zn.top < bot
                                                && zn.bottom > t
                                        })
                                        .map(|zn| zn.index)
                                        .collect();
                                    z.selection = merge_closure(&z.model, &hits);
                                    z.preview = None;
                                }
                                cx.notify();
                                return;
                            }
                            if !b.contains(&pos) || hit_resizer(&z.model, pos, b).is_some() {
                                if z.preview.take().is_some() {
                                    cx.notify();
                                }
                                return;
                            }
                            let (gx, gy) = to_grid(pos, b);
                            let orient = if shift {
                                Orientation::Horizontal
                            } else {
                                Orientation::Vertical
                            };
                            let next = model_to_zones(&z.model).and_then(|zs| {
                                let hit = zs.into_iter().find(|zn| {
                                    gx >= zn.left
                                        && gx <= zn.right
                                        && gy >= zn.top
                                        && gy <= zn.bottom
                                })?;
                                let p = match orient {
                                    Orientation::Vertical => snap(gx),
                                    Orientation::Horizontal => snap(gy),
                                };
                                Some(SplitPreview {
                                    zone: hit.index,
                                    orientation: orient,
                                    position: p,
                                })
                            });
                            z.preview = next;
                            cx.notify();
                        });
                    });

                    let sb = slot_paint;
                    let wu = weak;
                    window.on_mouse_event(move |ev: &MouseUpEvent, _, _, cx| {
                        let Some(b) = sb.get() else { return };
                        let pos = ev.position;
                        let _ = wu.update(cx, |ws, cx| {
                            let Some(z) =
                                ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                            else {
                                return;
                            };
                            if z.drag_resizer.take().is_some() {
                                cx.notify();
                                return;
                            }
                            if let Some(ds) = z.drag_select.take() {
                                if !ds.dragged && b.contains(&pos) {
                                    let (gx, gy) = to_grid(pos, b);
                                    let orient = if z.shift {
                                        Orientation::Horizontal
                                    } else {
                                        Orientation::Vertical
                                    };
                                    if let Some(hit) = model_to_zones(&z.model).and_then(|zs| {
                                        zs.into_iter().find(|zn| {
                                            gx >= zn.left
                                                && gx <= zn.right
                                                && gy >= zn.top
                                                && gy <= zn.bottom
                                        })
                                    }) {
                                        let p = match orient {
                                            Orientation::Vertical => snap(gx),
                                            Orientation::Horizontal => snap(gy),
                                        };
                                        z.model = split_zone(&z.model, hit.index, p, orient);
                                        z.selection.clear();
                                    }
                                }
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .size_full(),
        )
        .into_any_element()
}

pub(super) fn render(
    zone: &ZoneEditorState,
    theme: &Theme,
    window: &Window,
    cx: &Context<Ws>,
) -> Deferred {
    let vw = design(window.viewport_size().width);
    let vh = design(window.viewport_size().height);
    let line = theme.border_divider();
    let quiet = theme.text_tertiary();
    let expressible = is_tree_expressible(&zone.model);
    let count = zone.template_count;
    let zone_len = model_to_zones(&zone.model).map_or(0, |z| z.len());
    let sel_len = zone.selection.len();

    let tpl = |id: &'static str, label: &'static str, build: fn(usize) -> GridLayout| {
        button(id, label, ButtonVariant::Secondary, ButtonSize::Sm, theme)
            .on_click(cx.listener(move |ws, _, _, cx| set_template(ws, build(count), cx)))
    };

    let head = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                        .font_weight(Theme::weight_semibold())
                        .child("Draw layout"),
                )
                .child(div().text_size(px(11.0)).text_color(quiet).child(
                    "Click to split · Shift turns the line · Drag across panes to merge · Drag edges to resize",
                )),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(tpl(
                    "portal-zone-tpl-cols",
                    s::ZONES_TEMPLATE_COLUMNS,
                    init_columns,
                ))
                .child(tpl(
                    "portal-zone-tpl-rows",
                    s::ZONES_TEMPLATE_ROWS,
                    init_rows,
                ))
                .child(tpl(
                    "portal-zone-tpl-grid",
                    s::ZONES_TEMPLATE_GRID,
                    init_grid,
                ))
                .child(tpl(
                    "portal-zone-tpl-prio",
                    "Main + side",
                    init_priority,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            button(
                                "portal-zone-count-dec",
                                "-",
                                ButtonVariant::Ghost,
                                ButtonSize::Sm,
                                theme,
                            )
                            .on_click(cx.listener(|ws, _, _, cx| {
                                if let Some(z) =
                                    ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                                {
                                    z.template_count = z.template_count.saturating_sub(1).max(1);
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            div()
                                .min_w(px(20.0))
                                .text_center()
                                .text_size(px(12.0))
                                .child(format!("{count}")),
                        )
                        .child(
                            button(
                                "portal-zone-count-inc",
                                "+",
                                ButtonVariant::Ghost,
                                ButtonSize::Sm,
                                theme,
                            )
                            .on_click(cx.listener(|ws, _, _, cx| {
                                if let Some(z) =
                                    ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                                {
                                    z.template_count = (z.template_count + 1).min(8);
                                    cx.notify();
                                }
                            })),
                        ),
                ),
        );

    let save_btn = button(
        "portal-zone-editor-save",
        s::ZONES_SAVE_APPLY,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-zone-editor-save".to_owned())
    .when(!expressible, |el| el.opacity(theme.opacity_disabled()))
    .when(expressible, |el| {
        el.on_click(cx.listener(|ws, _, w, cx| save_and_apply_zone(ws, w, cx)))
    });

    let foot = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(if expressible {
                            quiet
                        } else {
                            theme.badge_error_ink()
                        })
                        .child(if expressible {
                            if zone_len == 1 {
                                "1 pane".to_owned()
                            } else {
                                format!("{zone_len} panes")
                            }
                        } else {
                            "This shape cannot be saved — adjust it so every split runs straight across."
                                .to_owned()
                        }),
                )
                .when(sel_len > 1, |el| {
                    el.child(
                        button(
                            "portal-zone-editor-merge",
                            format!("Merge {sel_len} panes"),
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            theme,
                        )
                        .debug_selector(|| "portal-zone-editor-merge".to_owned())
                        .on_click(cx.listener(|ws, _, _, cx| merge_selected_zones(ws, cx))),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(220.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                        .border_1()
                        .border_color(line)
                        .bg(theme.control())
                        .child(zone.name_input.clone()),
                )
                .child(
                    button(
                        "portal-zone-editor-cancel",
                        s::COMMON_CANCEL,
                        ButtonVariant::Ghost,
                        ButtonSize::Sm,
                        theme,
                    )
                    .debug_selector(|| "portal-zone-editor-cancel".to_owned())
                    .on_click(cx.listener(|ws, _, w, cx| close_zone_editor(ws, w, cx))),
                )
                .child(save_btn),
        );

    let weak_mod = cx.weak_entity();
    let overlay = div()
        .debug_selector(|| "portal-zone-editor".to_owned())
        .w(px(vw))
        .h(px(vh))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(20.0))
        .pt(px(36.0))
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary())
        .bg(theme.canvas_fill().opacity(0.96))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_modifiers_changed(move |ev: &ModifiersChangedEvent, _, cx| {
            let shift = ev.modifiers.shift;
            let _ = weak_mod.update(cx, |ws, cx| {
                if let Some(z) = ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
                    && z.shift != shift
                {
                    z.shift = shift;
                    cx.notify();
                }
            });
        })
        .child(head)
        .child(render_canvas(zone, theme, cx))
        .child(foot);

    let placed = anchored().position(point(px(0.0), px(0.0))).child(overlay);
    z_order::deferred_layer(placed, z_order::MODAL_CONTENT + 5)
}
