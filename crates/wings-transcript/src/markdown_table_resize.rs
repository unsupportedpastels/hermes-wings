//! Drag-resizable markdown table columns with double-click reset to auto layout.
//!
//! Parity target: Hermes Desktop `6ecdb1f` (`components/assistant-ui/markdown-table.tsx`).
//! Mounted inside `markdown_render.rs` so `markdown_table.rs` stays untouched; uses a
//! zero-layout `Element` overlay for seam hitboxes (zero `.absolute()`).

#[path = "table_resize_store.rs"]
mod store;

use store::{
    DragLease, DragOwner, HOVERED_SEAM, LiveDrag, cancel_any_drag, cancel_drag_for_table,
    cancel_drag_in_window, clear_widths, finish_active_drag, has_active_drag_for_id,
    has_active_drag_in_window, is_active_drag_epoch, is_active_drag_owner, live_drag_for,
    read_stored_widths, refresh_drag_for_paint, seed_widths_from_measured, start_drag, update_drag,
};
#[cfg(test)]
use store::{
    MAX_AGE_MS, MAX_ENTRIES, TableWidthStore, active_drag_paint_epoch, commit_widths,
    drag_column_widths, now_ms,
};
pub use store::{
    MIN_COLUMN_PX, TABLE_WIDTHS_STORAGE_KEY, TableWidthsSaver, load_table_widths_json,
    markdown_table_key, serialize_table_widths, set_table_widths_saver,
};
use wings_ui::scale::{chat_px, design, px};

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Div, Element, ElementId, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Window, WindowId, div, fill, point, size,
};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;

use super::markdown_table::{
    self, ColTrack, MAX_MEASURED_COLS, TABLE_BODY_LINE_HEIGHT_PX, TABLE_CELL_PAD_X_PX,
    TABLE_CELL_PAD_Y_PX, TABLE_HEADER_LINE_HEIGHT_PX, TABLE_HEADER_MUTED_OPACITY,
    TABLE_HEADER_ROW_HEIGHT_PX, TABLE_MIN_WIDTH_PX, TableAlign, TableRenderCtx, TableTracks,
    build_body_row, build_header_label, build_ragged_filler, build_table_scroll_wrapper,
    compute_table_tracks, render_table_cell, table_alignments_for, with_table_cell_kind,
};
use crate::markdown::Inline;
use crate::selection_overlay::flatten_inline_plain;

/// A header height given for the default chat text size, grown or shrunk with its line of text.
pub(crate) fn header_height(at_default: f32) -> f32 {
    at_default + wings_ui::scale::chat(markdown_table::TABLE_HEADER_LINE_HEIGHT_PX)
        - markdown_table::TABLE_HEADER_LINE_HEIGHT_PX
}
/// Total horizontal grab-band width straddling each seam (`w-2`, `markdown-table.tsx:203`).
const HANDLE_HIT_WIDTH_PX: f32 = 8.0;
/// Visible hover/active seam hairline thickness (`w-px`, `markdown-table.tsx:206`).
const HANDLE_HAIRLINE_WIDTH_PX: f32 = 1.0;

type LeaseSlot = Rc<RefCell<Option<Rc<DragLease>>>>;

#[derive(Clone, Copy)]
enum DragOverride {
    Track { basis: f32, grow: f32, min_w: f32 },
    MinWidth(f32),
}

struct DragSizedDiv {
    el: Div,
    owner: DragOwner,
    drag_id: u64,
    paint_epoch: u64,
    override_style: DragOverride,
}

impl DragSizedDiv {
    fn from_live(el: Div, drag: &LiveDrag, override_style: DragOverride) -> Self {
        Self {
            el,
            owner: drag.owner.clone(),
            drag_id: drag.id,
            paint_epoch: drag.paint_epoch,
            override_style,
        }
    }

    fn apply_for_window(&mut self, window_id: WindowId) {
        if window_id != self.owner.window_id
            || !is_active_drag_epoch(&self.owner, self.drag_id, self.paint_epoch)
        {
            return;
        }
        let st = self.el.style();
        match self.override_style {
            DragOverride::Track { basis, grow, min_w } => {
                st.flex_basis = Some(px(basis).into());
                st.flex_grow = Some(grow);
                st.min_size.width = Some(px(min_w).into());
            }
            DragOverride::MinWidth(min_w) => {
                st.min_size.width = Some(px(min_w).into());
            }
        }
    }
}

impl Element for DragSizedDiv {
    type RequestLayoutState = <Div as Element>::RequestLayoutState;
    type PrepaintState = <Div as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.el)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.el.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.apply_for_window(window.window_handle().window_id());
        self.el.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.el.prepaint(id, inspector_id, bounds, req, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.el
            .paint(id, inspector_id, bounds, req, prepaint, window, cx);
    }
}

struct CancelDragOverlay {
    child: AnyElement,
    table_id: String,
}

impl Element for CancelDragOverlay {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = cancel_drag_for_table(window.window_handle().window_id(), &self.table_id);
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[derive(Default)]
struct MeasuredHeader {
    cell_widths: Vec<f32>,
    seam_xs: Vec<f32>,
}

struct HeaderResizeOverlay {
    header: AnyElement,
    table_id: String,
    key: String,
    cols: usize,
    measured: Rc<RefCell<MeasuredHeader>>,
    hairline_color: Hsla,
}

impl Element for HeaderResizeOverlay {
    type RequestLayoutState = ();
    type PrepaintState = Vec<(Hitbox, f32)>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.header.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<(Hitbox, f32)> {
        self.header.prepaint(window, cx);
        let row_top = design(bounds.origin.y);
        let row_h = design(bounds.size.height);
        if !row_top.is_finite() || !row_h.is_finite() || row_h <= 0.0 {
            return Vec::new();
        }
        let seam_xs = self.measured.borrow().seam_xs.clone();
        let half = HANDLE_HIT_WIDTH_PX * 0.5;
        let mut hitboxes = Vec::with_capacity(seam_xs.len());
        for sx in seam_xs {
            if !sx.is_finite() {
                continue;
            }
            let rect = Bounds::new(
                point(px(sx - half), px(row_top)),
                size(px(HANDLE_HIT_WIDTH_PX), px(row_h)),
            );
            hitboxes.push((window.insert_hitbox(rect, HitboxBehavior::BlockMouse), sx));
        }
        hitboxes
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut (),
        hitboxes: &mut Vec<(Hitbox, f32)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.header.paint(window, cx);
        let owner = DragOwner::new(
            window.window_handle().window_id(),
            &self.table_id,
            &self.key,
            self.cols,
        );
        let (active_col, lease) = refresh_drag_for_paint(&owner, !hitboxes.is_empty());
        if active_col.is_some() {
            window.set_window_cursor_style(CursorStyle::ResizeColumn);
        }
        let row_top = design(bounds.origin.y);
        let row_h = design(bounds.size.height);
        for (col, (hb, sx)) in hitboxes.iter().enumerate() {
            window.set_cursor_style(CursorStyle::ResizeColumn, hb);
            if active_col == Some(col) || (active_col.is_none() && hb.is_hovered(window)) {
                let line = Bounds::new(
                    point(px(*sx - HANDLE_HAIRLINE_WIDTH_PX * 0.5), px(row_top)),
                    size(px(HANDLE_HAIRLINE_WIDTH_PX), px(row_h)),
                );
                window.paint_quad(fill(line, self.hairline_color));
            }
        }
        if hitboxes.is_empty() {
            return;
        }
        let hbs: Vec<Hitbox> = hitboxes.iter().map(|(hb, _)| hb.clone()).collect();
        let lease_slot: LeaseSlot = Rc::new(RefCell::new(lease));
        register_seam_listeners(owner, hbs, Rc::clone(&self.measured), lease_slot, window);
    }
}

fn register_seam_listeners(
    owner: DragOwner,
    hitboxes: Vec<Hitbox>,
    measured: Rc<RefCell<MeasuredHeader>>,
    lease_slot: LeaseSlot,
    window: &mut Window,
) {
    let (down_owner, down_hbs, down_lease) =
        (owner.clone(), hitboxes.clone(), Rc::clone(&lease_slot));
    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
            return;
        }
        let Some(col) = down_hbs.iter().position(|hb| hb.is_hovered(window)) else {
            return;
        };
        cx.stop_propagation();
        if ev.click_count == 2 {
            let had_drag = cancel_any_drag();
            *down_lease.borrow_mut() = None;
            if clear_widths(&down_owner.key) || had_drag {
                window.refresh();
            }
            return;
        }
        if ev.click_count == 1 {
            let widths_px = measured.borrow().cell_widths.clone();
            let start_x = design(ev.position.x);
            if start_x.is_finite()
                && let Some((start_pcts, table_width)) =
                    seed_widths_from_measured(&widths_px, down_owner.cols)
            {
                let lease = start_drag(down_owner.clone(), col, start_x, table_width, start_pcts);
                *down_lease.borrow_mut() = Some(lease);
                window.refresh();
            }
        }
    });

    let (move_owner, move_hbs, move_lease) = (owner.clone(), hitboxes, Rc::clone(&lease_slot));
    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
        if is_active_drag_owner(&move_owner) {
            if phase != DispatchPhase::Capture {
                return;
            }
            if ev.pressed_button != Some(MouseButton::Left) {
                if finish_active_drag(&move_owner) {
                    *move_lease.borrow_mut() = None;
                    window.refresh();
                }
                return;
            }
            cx.stop_propagation();
            if update_drag(&move_owner, design(ev.position.x)) {
                window.refresh();
            }
            return;
        }
        if phase != DispatchPhase::Bubble {
            return;
        }
        if has_active_drag_in_window(move_owner.window_id) {
            if ev.pressed_button.is_none() && cancel_drag_in_window(move_owner.window_id) {
                window.refresh();
            } else {
                return;
            }
        }
        let hovered = move_hbs.iter().position(|hb| hb.is_hovered(window));
        let changed = HOVERED_SEAM.with(|c| {
            let mut guard = c.borrow_mut();
            let was_ours = guard
                .as_ref()
                .is_some_and(|(w, id, _)| *w == move_owner.window_id && id == &move_owner.table_id);
            match hovered {
                Some(col) => {
                    let next = (move_owner.window_id, move_owner.table_id.clone(), col);
                    if guard.as_ref() != Some(&next) {
                        *guard = Some(next);
                        true
                    } else {
                        false
                    }
                }
                None if was_ours => {
                    *guard = None;
                    true
                }
                None => false,
            }
        });
        if changed {
            window.refresh();
        }
    });

    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, _| {
        if phase == DispatchPhase::Capture
            && ev.button == MouseButton::Left
            && finish_active_drag(&owner)
        {
            *lease_slot.borrow_mut() = None;
            window.refresh();
        }
    });
}

fn apply_header_align(el: Div, align: TableAlign) -> Div {
    match align {
        TableAlign::None | TableAlign::Left => el.text_left().justify_start(),
        TableAlign::Center => el.text_center().justify_center(),
        TableAlign::Right => el.text_right().justify_end(),
    }
}

struct TableLayoutSpec<'a> {
    tracks: &'a TableTracks,
    stored: Option<&'a [f32]>,
    live: Option<&'a LiveDrag>,
    alignments: &'a [TableAlign],
}

fn wrap_live_track(el: Div, live: Option<&LiveDrag>, grow: Option<f32>, min_w: f32) -> AnyElement {
    if let (Some(drag), Some(grow)) = (live, grow) {
        DragSizedDiv::from_live(
            el,
            drag,
            DragOverride::Track {
                basis: 0.0,
                grow,
                min_w,
            },
        )
        .into_any_element()
    } else {
        el.into_any_element()
    }
}

fn build_resizable_header(
    id_prefix: &str,
    key: &str,
    headers: &[Vec<Inline>],
    spec: &TableLayoutSpec<'_>,
    ctx: TableRenderCtx<'_>,
) -> AnyElement {
    let header_bg = ctx
        .theme
        .token_color("color-muted", colors::COLOR_MUTED)
        .opacity(TABLE_HEADER_MUTED_OPACITY);
    let mut row = div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .h(px(header_height(TABLE_HEADER_ROW_HEIGHT_PX)))
        .bg(header_bg)
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(TABLE_HEADER_LINE_HEIGHT_PX))
        .text_color(ctx.theme.text_secondary())
        .font_weight(Theme::weight_medium());
    for (c, content) in headers.iter().enumerate() {
        let align = spec.alignments.get(c).copied().unwrap_or(TableAlign::None);
        let (basis, grow, min_w) = match spec.stored.and_then(|p| p.get(c).copied()) {
            Some(pct) => (0.0, pct, MIN_COLUMN_PX),
            None => {
                let t = spec.tracks.get(c);
                (t.min_w, t.grow, t.min_w)
            }
        };
        let cell = div()
            .flex()
            .items_center()
            .h_full()
            .flex_basis(px(basis))
            .flex_grow(grow)
            .flex_shrink_0()
            .min_w(px(min_w))
            .overflow_hidden()
            .px(px(TABLE_CELL_PAD_X_PX))
            .py(px(TABLE_CELL_PAD_Y_PX));
        let inner = with_table_cell_kind(0, c, || {
            build_header_label(content, &format!("{id_prefix}-th{c}"), align, ctx)
        });
        let cell = apply_header_align(cell, align).child(inner);
        let live_grow = spec.live.and_then(|d| d.pcts.get(c).copied());
        row = row.child(wrap_live_track(cell, spec.live, live_grow, MIN_COLUMN_PX));
    }
    let cols = headers.len();
    let measured = Rc::new(RefCell::new(MeasuredHeader::default()));
    let sink = Rc::clone(&measured);
    let row = row.on_children_prepainted(move |children, _, _| {
        let mut guard = sink.borrow_mut();
        guard.cell_widths.clear();
        guard.seam_xs.clear();
        if children.len() != cols {
            return;
        }
        for (idx, b) in children.iter().enumerate() {
            guard.cell_widths.push(design(b.size.width));
            if idx + 1 < cols {
                guard.seam_xs.push(design(b.origin.x + b.size.width));
            }
        }
    });
    HeaderResizeOverlay {
        header: row.into_any_element(),
        table_id: id_prefix.to_owned(),
        key: key.to_owned(),
        cols,
        measured,
        hairline_color: ctx
            .theme
            .token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY),
    }
    .into_any_element()
}

fn build_resized_body_row(
    id_prefix: &str,
    row_idx: usize,
    row: &[Vec<Inline>],
    cols: usize,
    spec: &TableLayoutSpec<'_>,
    ctx: TableRenderCtx<'_>,
) -> Div {
    let mut tr = div()
        .flex()
        .w_full()
        .min_w_0()
        // Only the header is set off by a line (`redesign.css`).
        .when(row_idx == 0, |el| {
            el.border_t_1().border_color(ctx.theme.border_hairline())
        })
        .text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(chat_px(TABLE_BODY_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular());
    for (c, content) in row.iter().take(cols).enumerate() {
        let align = spec.alignments.get(c).copied().unwrap_or(TableAlign::None);
        let (track, zero_basis) = match spec.stored.and_then(|p| p.get(c).copied()) {
            Some(pct) => (
                ColTrack {
                    min_w: MIN_COLUMN_PX,
                    max_w: MIN_COLUMN_PX,
                    grow: pct,
                },
                true,
            ),
            None => (spec.tracks.get(c), false),
        };
        let mut cell = with_table_cell_kind(row_idx + 1, c, || {
            render_table_cell(
                &format!("{id_prefix}-td{row_idx}-{c}"),
                content,
                track,
                align,
                false,
                ctx,
            )
        });
        if zero_basis {
            cell = cell.flex_basis(px(0.0));
        }
        let live_grow = spec.live.and_then(|d| d.pcts.get(c).copied());
        tr = tr.child(wrap_live_track(cell, spec.live, live_grow, MIN_COLUMN_PX));
    }
    if row.len() < cols {
        let rem_cols = (cols - row.len()) as f32;
        let filler = match spec.stored {
            Some(p) => {
                let rem_pct: f32 = p[row.len()..].iter().sum();
                build_ragged_filler(rem_cols * MIN_COLUMN_PX, rem_pct).flex_basis(px(0.0))
            }
            None => {
                let (min_w, grow) = spec.tracks.trailing_filler(row.len());
                build_ragged_filler(min_w, grow)
            }
        };
        let live_rem = spec.live.map(|d| d.pcts[row.len()..].iter().sum());
        tr = tr.child(wrap_live_track(
            filler,
            spec.live,
            live_rem,
            rem_cols * MIN_COLUMN_PX,
        ));
    }
    tr
}

/// Renders a markdown table with drag-resizable column seams (2..=64 columns) and double-click
/// reset to intrinsic auto layout, delegating 1-column and oversized tables to `markdown_table`.
pub(crate) fn render_resizable_table(
    id_prefix: &str,
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let cols = headers.len();
    if !(2..=MAX_MEASURED_COLS).contains(&cols) {
        let table = markdown_table::render_table(id_prefix, headers, rows, ctx);
        if has_active_drag_for_id(id_prefix) {
            return div().w_full().min_w_0().child(CancelDragOverlay {
                child: table.into_any_element(),
                table_id: id_prefix.to_owned(),
            });
        }
        return table;
    }
    let alignments = table_alignments_for(headers, rows);
    let labels: Vec<String> = headers
        .iter()
        .map(|cell| flatten_inline_plain(cell).trim().to_owned())
        .collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let key = markdown_table_key(&label_refs);
    let stored = read_stored_widths(&key, cols);
    let live = live_drag_for(id_prefix, &key, cols);
    let tracks = compute_table_tracks(headers, rows);
    let spec = TableLayoutSpec {
        tracks: &tracks,
        stored: stored.as_deref(),
        live: live.as_ref(),
        alignments: &alignments,
    };
    let resized_min_w = ((cols as f32) * MIN_COLUMN_PX).max(TABLE_MIN_WIDTH_PX);
    let base_min_w = if stored.is_some() {
        resized_min_w
    } else {
        tracks.min_table_width()
    };
    let mut inner = div()
        .flex()
        .flex_col()
        .flex_1()
        .flex_shrink_0()
        .min_w(px(base_min_w))
        .child(build_resizable_header(id_prefix, &key, headers, &spec, ctx));
    let use_custom_rows = stored.is_some() || live.is_some();
    for (r, row) in rows.iter().enumerate() {
        let tr = if use_custom_rows {
            build_resized_body_row(id_prefix, r, row, cols, &spec, ctx)
        } else {
            build_body_row(id_prefix, r, row, &tracks, &alignments, ctx)
        };
        inner = inner.child(tr);
    }
    let scroller = match live {
        Some(drag) => {
            let scroll_id =
                ElementId::Name(SharedString::from(format!("{id_prefix}-table-scroll")));
            crate::find::marks::track_sub_scroll(
                id_prefix,
                div()
                    .id(scroll_id)
                    .flex()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(DragSizedDiv::from_live(
                        inner,
                        &drag,
                        DragOverride::MinWidth(resized_min_w),
                    )),
            )
        }
        None => build_table_scroll_wrapper(id_prefix, inner),
    };
    div()
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(ctx.theme.border_hairline())
        .overflow_hidden()
        .child(scroller)
}

pub(crate) fn is_wide_glyph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115f
            | 0x2600..=0x27bf
            | 0x2e80..=0x303e
            | 0x3041..=0x33ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe6f
            | 0xff01..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f000..=0x1fbff
    )
}

#[cfg(test)]
#[path = "table_resize_tests.rs"]
mod tests;
