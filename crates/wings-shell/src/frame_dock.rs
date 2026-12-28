//! Resolve physical positions only after selecting the tool/viewer and removing sheets.
//! The budget, visibility, and resize sinks always stay in logical owner order.
use super::*;

#[derive(Clone, Copy)]
pub(crate) struct Dock {
    pub(super) panes: PaneBudget,
    pub(super) custom: bool,
    pub(super) flipped: bool,
}

pub(super) struct Column {
    sidebar_menu: Option<ShellActionHandler>,
    body: AnyElement,
}

// Resolve keyboard handles before descending into either column. GPUI's
// element state includes the parent path; the two owners can trade parents.
#[derive(IntoElement)]
pub(super) struct Row {
    pub dock: Dock,
    pub frame: Div,
    pub center: Div,
    pub start: Option<Column>,
    pub end: Option<Column>,
    pub left_sash: Option<sash::Handle>,
    pub right_sash: Option<sash::Handle>,
    pub theme: Theme,
    pub landing: bool,
    pub framed: bool,
    pub is_native: bool,
    pub mask_corners: wings_ui::backdrop::corners::CornerSet,
}

impl RenderOnce for Row {
    fn render(self, w: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let mut dock = self.dock;
        let theme = &self.theme;
        (dock.panes.sidebar_w, dock.panes.overview_w) =
            budgeted_slot_widths(design(w.viewport_size().width), dock.panes, dock.custom);
        let stops = sash::Stops::for_row(w, cx);
        let mut mount = |sash: sash::Handle| sash.mount(w, cx, &stops).into_any_element();
        let left = self.left_sash.map(&mut mount);
        let right = self.right_sash.map(mount);
        let center = self.center.when(self.start.is_some(), |el| {
            el.child(render_pane_sash(theme.border_divider()).children(left))
        });
        let center = behind::stage(center, self.landing, dock.panes.has_sidebar, theme);
        let frame = self
            .frame
            .children(self.start.map(|p| dock.panel(p, false, None, theme)))
            .child(center)
            .children(self.end.map(|p| dock.panel(p, true, right, theme)));
        if self.framed && !self.mask_corners.is_empty() {
            let theme = *theme;
            let is_native = self.is_native;
            return wings_ui::backdrop::corners::wrap_rounded_frame_corners(
                frame,
                px(radius::PORTAL_RADIUS_FRAME),
                gpui::Pixels::from(1.0),
                self.mask_corners,
                move |cx_pt, anchor, viewport, cx| {
                    let edge = px(dock.glass_edge(design(viewport.width), is_native));
                    wings_ui::backdrop::corners::window_spandrel_color(
                        &theme, edge, cx_pt, anchor, viewport, cx,
                    )
                },
            );
        }
        frame.into_any_element()
    }
}

impl Dock {
    fn ordered<T>(self, sidebar: T, tools: T) -> (T, T) {
        if self.flipped {
            (tools, sidebar)
        } else {
            (sidebar, tools)
        }
    }

    pub(super) fn columns(
        self,
        sidebar: Option<AnyElement>,
        tools: ActiveRightSlot,
        state: &ShellState,
        handler: &ShellActionHandler,
    ) -> (Option<Column>, Option<Column>) {
        let tools = match tools {
            ActiveRightSlot::None => None,
            ActiveRightSlot::RightPane(el, _) | ActiveRightSlot::Overview(el, _) => Some(el),
        };
        let (start, end) = self.ordered(
            sidebar.map(|body| Column {
                body,
                sidebar_menu: Some(handler.clone()),
            }),
            tools.map(|body| Column {
                body,
                sidebar_menu: None,
            }),
        );
        (
            start,
            end.map(|col| Column {
                body: below_window_controls(col.body, state),
                ..col
            }),
        )
    }

    pub(super) fn sashes(
        self,
        state: &ShellState,
        resize: Option<ToolResize>,
        theme: &Theme,
        handler: &ShellActionHandler,
    ) -> (Option<sash::Handle>, Option<sash::Handle>) {
        let p = self.panes;
        let sidebar = pane_resize_sash_for_slot(
            SashEdge::Sidebar,
            p,
            self.custom,
            state,
            p.has_sidebar,
            theme,
            handler,
        );
        let tools = if self.custom {
            resize.map(|sink| {
                sash::tool_handle(self.flipped, *theme, sink, move |vw| {
                    budgeted_slot_widths(vw, p, true).1
                })
            })
        } else {
            pane_resize_sash_for_slot(
                SashEdge::Overview,
                p,
                false,
                state,
                p.has_overview,
                theme,
                handler,
            )
        };
        self.ordered(sidebar, tools)
    }

    pub(super) fn panel(
        self,
        col: Column,
        trailing: bool,
        sash: Option<AnyElement>,
        theme: &Theme,
    ) -> AnyElement {
        let divider = theme.border_divider();
        if let Some(handler) = col.sidebar_menu {
            let pane = render_sidebar_slot(col.body, self.panes.sidebar_w).when(trailing, |el| {
                el.relative()
                    .child(render_pane_sash(divider).children(sash))
            });
            let pane = crate::empty_menu::opens(pane, EmptyPlace::ChatList, &handler);
            return pane.into_any_element();
        }
        let width = self.panes.overview_w;
        let pane = if !trailing {
            let id = if self.custom {
                "portal-right-pane-slot"
            } else {
                "portal-overview-slot"
            };
            side_slot(id, col.body, width)
        } else if !self.custom {
            render_overview_slot(col.body, width, divider, sash)
        } else if sash.is_some() {
            render_right_slot("portal-right-pane-slot", col.body, width, divider, sash)
        } else {
            render_right_pane_slot(col.body, width, divider)
        };
        if self.custom {
            behind::tool_pane(pane, theme)
        } else {
            behind::side_pane(pane, theme)
        }
    }

    pub(crate) fn end_width(self, vw: f32) -> f32 {
        let (sw, tw) = budgeted_slot_widths(vw, self.panes, self.custom);
        self.ordered(sw, tw).1
    }

    pub(super) fn toast_insets(self, vw: f32, open: bool, floor: Option<f32>) -> (f32, f32) {
        if !self.flipped {
            return toast_insets_for_slot(vw, open, floor, self.panes, self.custom);
        }
        toast_region_insets(open, self.panes.has_sidebar, self.end_width(vw), floor)
    }

    pub(super) fn glass_edge(self, vw: f32, native: bool) -> f32 {
        // The glass gradient ends at the sidebar's far edge. Stage and tools
        // paint their own opaque grounds over it in sidebar-only glass mode.
        if self.flipped && self.panes.has_sidebar {
            return vw - spacing::PORTAL_WORKSPACE_INSET_END - 1.0;
        }
        let (sw, _) = budgeted_slot_widths(vw, self.panes, self.custom);
        behind::glass_edge(self.panes.rail_w, sw, native)
    }
}
#[cfg(test)]
#[path = "frame_flip_tests.rs"]
mod flip_tests;
