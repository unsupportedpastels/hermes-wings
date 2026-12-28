//! Trigger-row bounds tracking and diagonal pointer-grace ("safe triangle") for sidebar
//! context-menu submenus (`Appearance`, `Move to project`).
//!
//! - Row 5: submenus attach beside their trigger row (aligned to its top edge minus
//!   `MENU_PADDING`), flipping sides via [`deferred_attached_menu`] when the right lacks room.
//! - Row 4: moving onto another parent row closes the open submenu immediately unless the
//!   pointer is moving diagonally inside the aim triangle toward the submenu, in which case
//!   it stays open for up to [`AIM_GRACE`] or until the pointer leaves the triangle.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, App, Bounds, Deferred, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, Stateful, StatefulInteractiveElement, Task, Window, div, point,
};
use wings_ui::menu::{MENU_PADDING, deferred_attached_menu};
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::model::{ContextSubmenu, SidebarAction, SidebarActionHandler};

/// Horizontal gap between the parent menu edge and its submenu (`px`).
const SUBMENU_GAP_PX: f32 = 4.0;
/// Vertical padding around the submenu's near edge for the diagonal aim polygon (matches Radix).
const AIM_SLOP_PX: f32 = 5.0;
/// Maximum time a submenu stays open while the pointer lingers inside the aim triangle.
pub(super) const AIM_GRACE: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct SubmenuAim {
    appearance_row: Bounds<Pixels>,
    move_row: Bounds<Pixels>,
    menu_bounds: Bounds<Pixels>,
    submenu_bounds: Bounds<Pixels>,
    submenu_kind: Option<ContextSubmenu>,
    /// Pointer position last seen inside the active trigger row (or when exiting toward submenu).
    exit_origin: Option<(ContextSubmenu, Point<Pixels>)>,
    pending_close: Option<Task<()>>,
}

impl SubmenuAim {
    pub(super) fn use_state(window: &mut Window, cx: &mut App) -> Entity<Self> {
        window.use_keyed_state("sidebar-ctx-submenu-aim", cx, |_, _| Self::default())
    }

    pub(super) fn sync_open(&mut self, active: Option<ContextSubmenu>) {
        if self.submenu_kind != active {
            self.submenu_kind = active;
            self.pending_close = None;
            if active.is_none() {
                self.submenu_bounds = Bounds::default();
                self.exit_origin = None;
            }
        }
    }

    pub(super) fn row_bounds(&self, kind: ContextSubmenu) -> Bounds<Pixels> {
        match kind {
            ContextSubmenu::Appearance => self.appearance_row,
            ContextSubmenu::MoveToProject => self.move_row,
        }
    }

    pub(super) fn set_row_bounds(&mut self, kind: ContextSubmenu, bounds: Bounds<Pixels>) -> bool {
        let slot = match kind {
            ContextSubmenu::Appearance => &mut self.appearance_row,
            ContextSubmenu::MoveToProject => &mut self.move_row,
        };
        if *slot == bounds {
            return false;
        }
        *slot = bounds;
        true
    }

    pub(super) fn submenu_contains(&self, pos: Point<Pixels>) -> bool {
        !self.submenu_bounds.is_empty() && self.submenu_bounds.contains(&pos)
    }

    pub(super) fn note_trigger_hover(&mut self, kind: ContextSubmenu, pos: Point<Pixels>) {
        self.pending_close = None;
        self.exit_origin = Some((kind, pos));
    }

    pub(super) fn note_trigger_leave(&mut self, kind: ContextSubmenu, pos: Point<Pixels>) {
        if self.submenu_kind == Some(kind) && self.exit_origin.is_none_or(|(k, _)| k != kind) {
            self.exit_origin = Some((kind, pos));
        }
    }

    pub(super) fn note_submenu_enter(&mut self) {
        self.pending_close = None;
    }

    pub(super) fn should_hold_open(&self, kind: ContextSubmenu, cursor: Point<Pixels>) -> bool {
        if self.row_bounds(kind).contains(&cursor) || self.submenu_contains(cursor) {
            return true;
        }
        let Some((origin_kind, origin)) = self.exit_origin else {
            return false;
        };
        origin_kind == kind && in_aim_triangle(origin, cursor, self.submenu_bounds)
    }
}

/// Returns `true` when `cursor` lies inside the diagonal triangle from `origin` to `target`'s
/// near vertical edge (expanded by [`AIM_SLOP_PX`]) and has not moved away from `target`.
pub(super) fn in_aim_triangle(
    origin: Point<Pixels>,
    cursor: Point<Pixels>,
    target: Bounds<Pixels>,
) -> bool {
    if target.is_empty() {
        return false;
    }
    let (ox, oy) = (design(origin.x), design(origin.y));
    let (cx, cy) = (design(cursor.x), design(cursor.y));
    let (left, right) = (design(target.origin.x), design(target.right()));
    let (top, bottom) = (
        design(target.origin.y) - AIM_SLOP_PX,
        design(target.bottom()) + AIM_SLOP_PX,
    );
    let edge_x = if left >= ox {
        if cx <= ox {
            return false;
        }
        left
    } else if right <= ox {
        if cx >= ox {
            return false;
        }
        right
    } else {
        return false;
    };
    let sign = |px_: f32, py_: f32, ax: f32, ay: f32, bx: f32, by: f32| {
        (px_ - bx) * (ay - by) - (ax - bx) * (py_ - by)
    };
    let d1 = sign(cx, cy, ox, oy, edge_x, top);
    let d2 = sign(cx, cy, edge_x, top, edge_x, bottom);
    let d3 = sign(cx, cy, edge_x, bottom, ox, oy);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Handles moving onto a non-submenu row (or across the parent menu) while `active` is open.
pub(super) fn on_leave_active(
    aim: &Entity<SubmenuAim>,
    active: ContextSubmenu,
    cursor: Point<Pixels>,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    let hold = aim.read(cx).should_hold_open(active, cursor);
    if !hold {
        aim.update(cx, |s, _| s.pending_close = None);
        handler(SidebarAction::SetContextSubmenu(None), window, cx);
        return;
    }
    let already_pending = aim.read(cx).pending_close.is_some();
    if already_pending {
        return;
    }
    let weak = aim.downgrade();
    let cb = Rc::clone(handler);
    let task = window.spawn(cx, async move |cx| {
        cx.background_executor().timer(AIM_GRACE).await;
        let _ = cx.update(|window, cx| {
            let Some(aim) = weak.upgrade() else {
                return;
            };
            let pos = window.mouse_position();
            let close = aim.update(cx, |s, _| {
                s.pending_close = None;
                s.submenu_kind == Some(active)
                    && !s.row_bounds(active).contains(&pos)
                    && !s.submenu_contains(pos)
            });
            if close {
                cb(SidebarAction::SetContextSubmenu(None), window, cx);
            }
        });
    });
    aim.update(cx, |s, _| s.pending_close = Some(task));
}

/// Wraps a sibling row so hovering it closes any open submenu (respecting diagonal aim grace).
pub(super) fn close_on_hover<E: StatefulInteractiveElement>(
    row: E,
    active: Option<ContextSubmenu>,
    aim: Option<&Entity<SubmenuAim>>,
    handler: &SidebarActionHandler,
) -> E {
    let (Some(open), Some(aim)) = (active, aim) else {
        return row;
    };
    let aim = aim.clone();
    let handler = Rc::clone(handler);
    row.on_hover(move |hovered, window, cx| {
        if *hovered {
            on_leave_active(&aim, open, window.mouse_position(), &handler, window, cx);
        }
    })
}

/// Wraps a submenu trigger row to record its rendered bounds and keep aim origin fresh.
pub(super) fn track_trigger(
    kind: ContextSubmenu,
    is_open: bool,
    aim: Option<&Entity<SubmenuAim>>,
    row: Stateful<gpui::Div>,
    handler: &SidebarActionHandler,
) -> gpui::Div {
    let Some(aim) = aim.cloned() else {
        let hover_handler = Rc::clone(handler);
        return div().child(row.on_hover(move |hovered, window, cx| {
            if *hovered && !is_open {
                hover_handler(SidebarAction::SetContextSubmenu(Some(kind)), window, cx);
            }
        }));
    };
    let aim_hover = aim.clone();
    let aim_move = aim.clone();
    let aim_bounds = aim;
    let hover_handler = Rc::clone(handler);
    let wired = row
        .on_hover(move |hovered, window, cx| {
            let pos = window.mouse_position();
            if *hovered {
                aim_hover.update(cx, |s, _| s.note_trigger_hover(kind, pos));
                if !is_open {
                    hover_handler(SidebarAction::SetContextSubmenu(Some(kind)), window, cx);
                }
            } else {
                aim_hover.update(cx, |s, _| s.note_trigger_leave(kind, pos));
            }
        })
        .on_mouse_move(move |ev, _, cx| {
            if is_open {
                aim_move.update(cx, |s, _| s.note_trigger_hover(kind, ev.position));
            }
        });
    div()
        .on_children_prepainted(move |drawn, window, cx| {
            if let Some(&bounds) = drawn.first() {
                let changed = aim_bounds.update(cx, |s, _| {
                    let was_open = s.submenu_kind == Some(kind);
                    s.set_row_bounds(kind, bounds) && was_open
                });
                if changed {
                    window.refresh();
                }
            }
        })
        .child(wired)
}

/// Records the parent menu's bounds so the submenu has a clean fallback horizontal span.
pub(super) fn wrap_main(
    aim: &Entity<SubmenuAim>,
    active: Option<ContextSubmenu>,
    main_surface: gpui::Div,
    handler: &SidebarActionHandler,
) -> gpui::Div {
    let aim_bounds = aim.clone();
    let aim_move = aim.clone();
    let handler = Rc::clone(handler);
    div()
        .on_mouse_move(move |ev, window, cx| {
            if let Some(open) = active {
                let pending = aim_move.read(cx).pending_close.is_some();
                if pending && !aim_move.read(cx).should_hold_open(open, ev.position) {
                    aim_move.update(cx, |s, _| s.pending_close = None);
                    handler(SidebarAction::SetContextSubmenu(None), window, cx);
                }
            }
        })
        .on_children_prepainted(move |drawn, window, cx| {
            if let Some(&bounds) = drawn.first() {
                let changed = aim_bounds.update(cx, |s, _| {
                    let diff = s.menu_bounds != bounds;
                    s.menu_bounds = bounds;
                    diff && s.submenu_kind.is_some()
                });
                if changed {
                    window.refresh();
                }
            }
        })
        .child(main_surface)
}

/// Attaches `content` beside `kind`'s trigger row on `z_order::POPOVER`.
pub(super) fn attach_submenu(
    kind: ContextSubmenu,
    aim: &Entity<SubmenuAim>,
    fallback_anchor: Point<Pixels>,
    content: impl IntoElement,
    cx: &App,
) -> Deferred {
    let state = aim.read(cx);
    let row = state.row_bounds(kind);
    let target = if !row.is_empty() {
        let mut b = row;
        if !state.menu_bounds.is_empty() {
            b.origin.x = state.menu_bounds.origin.x;
            b.size.width = state.menu_bounds.size.width;
        }
        b
    } else if !state.menu_bounds.is_empty() {
        state.menu_bounds
    } else {
        Bounds {
            origin: fallback_anchor,
            size: gpui::size(px(0.0), px(0.0)),
        }
    };
    let selector = match kind {
        ContextSubmenu::Appearance => "sidebar-ctx-appearance-submenu",
        ContextSubmenu::MoveToProject => "sidebar-ctx-move-submenu",
    };
    let aim_hover = aim.clone();
    let aim_bounds = aim.clone();
    let inner = div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_hover(move |hovered, _, cx| {
            if *hovered {
                aim_hover.update(cx, |s, _| s.note_submenu_enter());
            }
        })
        .child(content);
    let measured = div()
        .on_children_prepainted(move |drawn, _, cx| {
            if let Some(&bounds) = drawn.first() {
                aim_bounds.update(cx, |s, _| s.submenu_bounds = bounds);
            }
        })
        .child(inner);
    deferred_attached_menu(
        target,
        Anchor::TopRight,
        Anchor::TopLeft,
        Some(point(px(SUBMENU_GAP_PX), px(-MENU_PADDING))),
        measured,
        z_order::POPOVER,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, Styled, TestAppContext, VisualTestContext, size};
    use wings_ui::Theme;

    use crate::context_menu::render_context_menu_with_state;
    use crate::model::{SidebarContextMenu, SidebarState};

    #[test]
    fn aim_triangle_handles_right_left_and_away_moves() {
        let right = Bounds::new(point(px(300.0), px(200.0)), size(px(160.0), px(120.0)));
        let origin = point(px(200.0), px(220.0));
        assert!(in_aim_triangle(origin, point(px(250.0), px(240.0)), right));
        assert!(in_aim_triangle(origin, point(px(280.0), px(300.0)), right));
        assert!(!in_aim_triangle(origin, point(px(200.0), px(100.0)), right));
        assert!(!in_aim_triangle(origin, point(px(200.0), px(260.0)), right));
        assert!(!in_aim_triangle(origin, point(px(180.0), px(220.0)), right));

        let left = Bounds::new(point(px(40.0), px(200.0)), size(px(120.0), px(120.0)));
        let origin_r = point(px(240.0), px(220.0));
        assert!(in_aim_triangle(origin_r, point(px(200.0), px(250.0)), left));
        assert!(!in_aim_triangle(
            origin_r,
            point(px(260.0), px(220.0)),
            left
        ));
    }

    struct Host {
        state: SidebarState,
        theme: Theme,
    }

    impl Render for Host {
        fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity().clone();
            let handler: SidebarActionHandler = Rc::new(move |action, _, cx| {
                entity.update(cx, |host, cx| {
                    if host.state.apply(action) {
                        cx.notify();
                    }
                });
            });
            let menu = self.state.context_menu.clone();
            div().size_full().children(
                menu.map(|m| {
                    render_context_menu_with_state(&self.state, &m, &self.theme, &handler)
                }),
            )
        }
    }

    fn open_host(cx: &mut TestAppContext) -> (gpui::WindowHandle<Host>, VisualTestContext) {
        let win = cx.add_window(|_, _| {
            let state = SidebarState {
                context_menu: Some(SidebarContextMenu {
                    session_id: "s1".into(),
                    pinned: false,
                    archived: false,
                    anchor: point(px(40.0), px(40.0)),
                }),
                ..SidebarState::default()
            };
            Host {
                state,
                theme: Theme::dark(),
            }
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        (win, vcx)
    }

    #[gpui::test]
    fn submenu_aligns_beside_trigger_row_and_closes_on_other_row(cx: &mut TestAppContext) {
        let (win, mut vcx) = open_host(cx);
        let menu_box = vcx.debug_bounds("sidebar-context-menu").expect("menu");
        let app_row = vcx.debug_bounds("sidebar-ctx-appearance").expect("row");
        let rename_row = vcx.debug_bounds("sidebar-ctx-rename").expect("rename");
        assert!(design(app_row.origin.y) - design(menu_box.origin.y) > 80.0);

        vcx.simulate_mouse_move(app_row.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            win.read_with(&vcx, |h, _| h.state.active_submenu).unwrap(),
            Some(ContextSubmenu::Appearance)
        );
        let sub_box = vcx
            .debug_bounds("sidebar-ctx-appearance-submenu")
            .expect("submenu");
        let dy = (design(sub_box.origin.y) - (design(app_row.origin.y) - MENU_PADDING)).abs();
        assert!(dy <= 4.0, "expected submenu aligned to row, dy={dy}");

        // Moving straight up to Rename closes immediately without waiting for grace.
        vcx.simulate_mouse_move(rename_row.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            win.read_with(&vcx, |h, _| h.state.active_submenu).unwrap(),
            None
        );

        // Reopen, move diagonally inside aim triangle toward bottom of submenu -> stays open.
        vcx.simulate_mouse_move(app_row.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        let copy_row = vcx
            .debug_bounds("sidebar-ctx-copy-id")
            .or_else(|| vcx.debug_bounds("sidebar-ctx-branch"))
            .expect("below row");
        let diag = point(
            app_row.right() - px(4.0),
            copy_row.center().y.min(sub_box.bottom()),
        );
        if in_aim_triangle(app_row.center(), diag, sub_box) {
            vcx.simulate_mouse_move(diag, None, gpui::Modifiers::none());
            vcx.run_until_parked();
            assert_eq!(
                win.read_with(&vcx, |h, _| h.state.active_submenu).unwrap(),
                Some(ContextSubmenu::Appearance)
            );
            // Moving straight into the submenu keeps it open past grace.
            vcx.simulate_mouse_move(sub_box.center(), None, gpui::Modifiers::none());
            vcx.background_executor.advance_clock(AIM_GRACE);
            vcx.run_until_parked();
            assert_eq!(
                win.read_with(&vcx, |h, _| h.state.active_submenu).unwrap(),
                Some(ContextSubmenu::Appearance)
            );
        }
    }
}
