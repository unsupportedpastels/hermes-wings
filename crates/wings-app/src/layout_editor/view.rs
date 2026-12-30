//! Floating, draggable "Layouts" card for picking presets, toggling panes, and saving templates.

use gpui::{
    AnyElement, Bounds, Context, Deferred, Div, InteractiveElement, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Window, anchored, canvas, div, fill, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_shell::model::ShellAction;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::workspace::WingsWorkspace;

use super::grid::node_boxes;
use super::presets::{LayoutPreset, builtin};
use super::{
    CardDrag, State, apply_preset, begin_save_current, cancel_save_current, close,
    commit_save_current, delete_preset, open_zone_editor, reset_layout, right_panel_visible,
};

type Ws = WingsWorkspace;

const CARD_WIDTH: f32 = 416.0;
const CARD_EST_HEIGHT: f32 = 420.0;
const MARGIN: f32 = 16.0;

fn clamp_pos(pos: Option<(f32, f32)>, vw: f32, vh: f32, w: f32) -> (f32, f32) {
    let max_x = (vw - w - MARGIN).max(MARGIN);
    let max_y = (vh - 120.0).max(MARGIN);
    let (x, y) = pos.unwrap_or(((vw - w) * 0.5, ((vh - CARD_EST_HEIGHT) * 0.35).max(56.0)));
    (x.clamp(MARGIN, max_x), y.clamp(MARGIN, max_y))
}

fn render_thumb(preset: &LayoutPreset, active: bool, theme: &Theme) -> AnyElement {
    let p = preset.clone();
    let bg = theme.canvas_fill();
    let border = if active {
        theme.focus_ring()
    } else {
        theme.border_divider()
    };
    let pane_fill = theme.control();
    let side_fill = theme.control_hover();
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let pad = 3.0_f32;
            let gap = 2.0_f32;
            let ox = design(bounds.origin.x) + pad;
            let oy = design(bounds.origin.y) + pad;
            let mut w = (design(bounds.size.width) - pad * 2.0).max(4.0);
            let h = (design(bounds.size.height) - pad * 2.0).max(4.0);
            let mut x = ox;
            let side_w = (w * 0.24).clamp(6.0, 14.0);
            let right_w = (w * 0.24).clamp(6.0, 14.0);
            let paint_box = |bx: f32, by: f32, bw: f32, bh: f32, color, win: &mut Window| {
                win.paint_quad(fill(
                    Bounds::new(
                        point(px(bx), px(by)),
                        size(px(bw.max(1.0)), px(bh.max(1.0))),
                    ),
                    color,
                ));
            };
            let left_slot = if p.flipped {
                p.right_open
            } else {
                p.sidebar_open
            };
            let right_slot = if p.flipped {
                p.sidebar_open
            } else {
                p.right_open
            };
            if left_slot {
                paint_box(x, oy, side_w, h, side_fill, window);
                x += side_w + gap;
                w = (w - side_w - gap).max(4.0);
            }
            if right_slot {
                w = (w - right_w - gap).max(4.0);
                paint_box(x + w + gap, oy, right_w, h, side_fill, window);
            }
            for (l, t, r, b) in node_boxes(p.grid.as_ref()) {
                let bx = x + l * w;
                let by = oy + t * h;
                let bw = (r - l) * w - if r < 0.999 { gap } else { 0.0 };
                let bh = (b - t) * h - if b < 0.999 { gap } else { 0.0 };
                paint_box(bx, by, bw, bh, pane_fill, window);
            }
        },
    )
    .w_full()
    .h(px(40.0))
    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
    .bg(bg)
    .border_1()
    .border_color(border)
    .into_any_element()
}

fn preset_tile(
    preset: LayoutPreset,
    active: bool,
    removable: bool,
    theme: &Theme,
    cx: &Context<Ws>,
) -> AnyElement {
    let id = preset.id.clone();
    let label = preset.name.clone();
    let apply_p = preset.clone();
    let del_id = preset.id.clone();
    let ring = theme.focus_ring();
    let hover = theme.control_hover();
    let mut row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(2.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.0))
                .text_color(if active {
                    theme.text_primary()
                } else {
                    theme.text_secondary()
                })
                .child(label),
        );
    if removable {
        row = row.child(
            div()
                .id(SharedString::from(format!("layout-del-{id}")))
                .flex_none()
                .px(px(2.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .hover(move |st| st.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    delete_preset(ws, &del_id, cx);
                }))
                .child(icon(Icon::Close, 10.0, theme.text_tertiary())),
        );
    }
    let tile_id = format!("portal-layout-preset-{id}");
    div()
        .id(SharedString::from(tile_id.clone()))
        .debug_selector(move || tile_id.clone())
        .flex()
        .flex_col()
        .gap(px(4.0))
        .p(px(6.0))
        .w(px(90.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(if active { ring } else { theme.border_divider() })
        .bg(if active {
            theme.control_hover()
        } else {
            theme.control()
        })
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .on_click(cx.listener(move |ws, _, w, cx| apply_preset(ws, &apply_p, w, cx)))
        .child(render_thumb(&preset, active, theme))
        .child(row)
        .into_any_element()
}

fn pane_chip(
    id: &'static str,
    label: &'static str,
    on: bool,
    theme: &Theme,
    on_click: impl Fn(&mut Ws, &mut Window, &mut Context<Ws>) + 'static,
    cx: &Context<Ws>,
) -> AnyElement {
    let hover = theme.control_hover();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(if on {
            theme.focus_ring()
        } else {
            theme.border_divider()
        })
        .bg(if on {
            theme.control_hover()
        } else {
            theme.control()
        })
        .text_size(px(11.0))
        .text_color(if on {
            theme.text_primary()
        } else {
            theme.text_secondary()
        })
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .on_click(cx.listener(move |ws, _, w, cx| on_click(ws, w, cx)))
        .child(label)
        .into_any_element()
}

fn section_label(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_tertiary())
        .child(text)
}

fn drag_listener(dragging: bool, card_w: f32, cx: &Context<Ws>) -> Option<AnyElement> {
    if !dragging {
        return None;
    }
    let weak = cx.weak_entity();
    Some(
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let wm = weak.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, _, w, cx| {
                    let vw = design(w.viewport_size().width);
                    let vh = design(w.viewport_size().height);
                    let mx = design(ev.position.x);
                    let my = design(ev.position.y);
                    let _ = wm.update(cx, |ws, cx| {
                        if let Some(st) = ws.live.layout_editor.as_mut()
                            && let Some(d) = st.drag.as_ref()
                        {
                            let raw = (mx - d.offset_x, my - d.offset_y);
                            st.pos = Some(clamp_pos(Some(raw), vw, vh, card_w));
                            cx.notify();
                        }
                    });
                });
                let wu = weak.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                    let _ = wu.update(cx, |ws, cx| {
                        if let Some(st) = ws.live.layout_editor.as_mut()
                            && st.drag.take().is_some()
                        {
                            cx.notify();
                        }
                    });
                });
            },
        )
        .w(px(0.0))
        .h(px(0.0))
        .into_any_element(),
    )
}

pub(super) fn render(
    ws: &Ws,
    state: &State,
    theme: &Theme,
    window: &Window,
    cx: &Context<Ws>,
) -> Deferred {
    let vw = design(window.viewport_size().width);
    let vh = design(window.viewport_size().height);
    let card_w = CARD_WIDTH.min((vw - MARGIN * 2.0).max(260.0));
    let (x, y) = clamp_pos(state.pos, vw, vh, card_w);
    let simple = crate::interface_mode::is_simple(cx);
    let line = theme.border_divider();
    let quiet = theme.text_tertiary();
    let hover = theme.control_hover();

    let shortcut = crate::keymap_glue::with_keymap(cx, |m| {
        m.combos("layout.editMode")
            .into_iter()
            .next()
            .unwrap_or_default()
    });
    let shortcut = if cfg!(target_os = "macos") {
        shortcut.replace("mod+", "Cmd+").replace("shift+", "Shift+")
    } else {
        shortcut
            .replace("mod+", "Ctrl+")
            .replace("shift+", "Shift+")
    };
    let reset_btn = button(
        "portal-layout-editor-reset",
        s::ZONES_RESET,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-layout-editor-reset".to_owned())
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(|ws, _, w, cx| reset_layout(ws, w, cx)));

    let done_btn = button(
        "portal-layout-editor-done",
        s::COMMON_DONE,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-layout-editor-done".to_owned())
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(|ws, _, w, cx| close(ws, w, cx)));

    let head = div()
        .id("portal-layout-editor-drag")
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(14.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(line)
        .cursor_grab()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |ws, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let mx = design(ev.position.x);
                let my = design(ev.position.y);
                if let Some(st) = ws.live.layout_editor.as_mut() {
                    st.pos = Some((x, y));
                    st.drag = Some(CardDrag {
                        offset_x: mx - x,
                        offset_y: my - y,
                    });
                    cx.notify();
                }
            }),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                                .font_weight(Theme::weight_semibold())
                                .child(s::ZONES_EDIT_TITLE),
                        )
                        .when(!shortcut.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(theme.control())
                                    .border_1()
                                    .border_color(line)
                                    .text_size(px(10.0))
                                    .text_color(quiet)
                                    .child(shortcut),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(quiet)
                        .truncate()
                        .child("Pick a layout, or drag tabs between panes."),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(reset_btn)
                .child(done_btn),
        );

    let mode_card = |id: &'static str, title: &'static str, desc: &'static str, target: bool| {
        let on = simple == target;
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(if on { theme.focus_ring() } else { line })
            .bg(if on {
                theme.control_hover()
            } else {
                theme.control()
            })
            .cursor_pointer()
            .hover(move |st| st.bg(hover))
            .on_click(cx.listener(move |ws, _, _, cx| {
                crate::interface_mode::set_simple(ws, target, cx);
            }))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(Theme::weight_semibold())
                    .child(title),
            )
            .child(div().text_size(px(11.0)).text_color(quiet).child(desc))
    };

    let mode_section = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_label(s::INTERFACE_MODE_TITLE, theme))
        .child(
            div()
                .flex()
                .gap(px(8.0))
                .child(mode_card(
                    "portal-layout-mode-simple",
                    s::INTERFACE_MODE_SIMPLE_LABEL,
                    s::INTERFACE_MODE_SIMPLE_DESCRIPTION,
                    true,
                ))
                .child(mode_card(
                    "portal-layout-mode-advanced",
                    s::INTERFACE_MODE_ADVANCED_LABEL,
                    s::INTERFACE_MODE_ADVANCED_DESCRIPTION,
                    false,
                )),
        );

    let panes_row = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_label("Panes", theme))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .child(pane_chip(
                    "portal-layout-pane-sidebar",
                    "Chats",
                    ws.shell.sidebar_open,
                    theme,
                    |ws, _, cx| ws.toggle_sidebar(cx),
                    cx,
                ))
                .when(!simple, |el| {
                    el.child(pane_chip(
                        "portal-layout-pane-overview",
                        "Right panel",
                        right_panel_visible(ws),
                        theme,
                        |ws, _, cx| {
                            let next = !right_panel_visible(ws);
                            super::set_right_panel(ws, next, cx);
                            ws.persist_ui_prefs();
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(pane_chip(
                        "portal-layout-pane-status",
                        "Status bar",
                        ws.shell.status_bar_open,
                        theme,
                        |ws, w, cx| ws.handle_shell_action(ShellAction::ToggleStatusBar, w, cx),
                        cx,
                    ))
                })
                .child(pane_chip(
                    "portal-layout-pane-flip",
                    "Flip sides",
                    ws.shell.panes_flipped,
                    theme,
                    |ws, _, cx| crate::interface_mode::dock_order::flip(ws, cx),
                    cx,
                )),
        );

    let builtins: Vec<AnyElement> = builtin(simple)
        .into_iter()
        .map(|p| {
            let active = state.active_preset.as_deref() == Some(p.id.as_str());
            preset_tile(p, active, false, theme, cx)
        })
        .collect();
    let templates_section = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_label(s::ZONES_TEMPLATES, theme))
        .child(div().flex().flex_wrap().gap(px(8.0)).children(builtins));

    let custom_section = (!simple).then(|| {
        let mut tiles: Vec<AnyElement> = state
            .custom
            .iter()
            .cloned()
            .map(|p| {
                let active = state.active_preset.as_deref() == Some(p.id.as_str());
                preset_tile(p, active, true, theme, cx)
            })
            .collect();
        tiles.push(
            div()
                .id("portal-layout-editor-new-grid")
                .debug_selector(|| "portal-layout-editor-new-grid".to_owned())
                .w(px(90.0))
                .h(px(72.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .p(px(6.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .border_1()
                .border_dashed()
                .border_color(line)
                .cursor_pointer()
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener(|ws, _, w, cx| open_zone_editor(ws, w, cx)))
                .child(icon(Icon::Plus, 14.0, theme.text_secondary()))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme.text_secondary())
                        .child(s::ZONES_NEW_GRID_LAYOUT),
                )
                .into_any_element(),
        );
        let save_row: AnyElement = if let Some(field) = state.saving.as_ref() {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                        .border_1()
                        .border_color(theme.border_field())
                        .bg(theme.control())
                        .child(field.input.clone()),
                )
                .child(
                    button(
                        "portal-layout-save-confirm",
                        s::COMMON_SAVE,
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        theme,
                    )
                    .on_click(cx.listener(|ws, _, w, cx| commit_save_current(ws, w, cx))),
                )
                .child(
                    icon_button("portal-layout-save-cancel", Icon::Close, 12.0, 24.0, theme)
                        .on_click(cx.listener(|ws, _, w, cx| cancel_save_current(ws, w, cx))),
                )
                .into_any_element()
        } else {
            div()
                .id("portal-layout-save-current")
                .debug_selector(|| "portal-layout-save-current".to_owned())
                .text_size(px(11.0))
                .text_color(theme.text_secondary())
                .cursor_pointer()
                .hover(|st| st.underline())
                .on_click(cx.listener(|ws, _, w, cx| begin_save_current(ws, w, cx)))
                .child("Save current layout")
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(section_label(s::ZONES_CUSTOM, theme))
            .child(div().flex().flex_wrap().gap(px(8.0)).children(tiles))
            .child(save_row)
    });

    let body = div()
        .id("portal-layout-editor-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .child(mode_section)
        .child(panes_row)
        .child(templates_section)
        .children(custom_section);

    let card = div()
        .debug_selector(|| "portal-layout-editor".to_owned())
        .w(px(card_w))
        .max_h(px((vh - MARGIN * 2.0).max(200.0)))
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(head)
        .child(body)
        .children(drag_listener(state.drag.is_some(), card_w, cx));

    let placed = anchored().position(point(px(x), px(y))).child(card);
    z_order::deferred_layer(placed, z_order::MODAL_CONTENT)
}
