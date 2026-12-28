//! GPUI elements, off-thread render scheduling, inline card controls, and deferred
//! zoom/copy modal overlay for native Mermaid and sanitized SVG fenced blocks.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use wings_ui::scale::{design, device_scale, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    App, AvailableSpace, Bounds, Corners, CursorStyle, Div, Element, ElementId, GlobalElementId,
    Hitbox, HitboxBehavior, InspectorElementId, InteractiveElement, LayoutId, MouseButton,
    ParentElement, Pixels, SharedString, Size, Stateful, StatefulInteractiveElement, Style, Styled,
    Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::hover::conversation_fill;
use crate::markdown::parse_cache::is_syntax_cache_enabled;
use crate::message_actions::action_tooltip_view;
use crate::model::{ActionHandler, TranscriptAction, on_click_action};
use crate::selection::{self, SelectionBinding, SpanMetric, VisualSpan};

use super::cache::{
    CacheEntry, DiagramCacheKey, MAX_TIMEOUTS, RenderTicket, RenderedDiagram, SlotLookup,
    dequantize_scale, global_cache, quantize_scale,
};
pub(crate) use super::modal::{close_modal, is_modal_open, render_modal};
use super::modal::{open_modal, refresh_modal};
use super::model::{DiagramError, FenceKind, MAX_SOURCE_BYTES, RenderLimits, classify_fence};
use super::raster::decode_png_to_render_image;
use super::{DiagramOpenHandler, DiagramOpenRequest, is_fence_unclosed, render_diagram_to_png};

/// Fallback inline max height when viewport height is not yet known (matches `EMBED_MAX_H_PX`).
const DEFAULT_INLINE_MAX_H_PX: f32 = 264.0;
/// Minimum inline max height (`33dvh` floor so diagrams remain legible in tiny windows).
const MIN_INLINE_MAX_H_PX: f32 = 160.0;
/// Viewport height ratio for inline diagrams (matches Desktop `max-h-[33dvh]`).
const INLINE_VIEWPORT_H_RATIO: f32 = 0.33;
/// Maximum number of tracked source-toggled block keys.
const MAX_SOURCE_TOGGLES: usize = 256;
/// Stack of the drawing thread; worker threads of the app may have far less.
const RENDER_STACK_BYTES: usize = 16 * 1024 * 1024;
const WAKE_MARGIN: Duration = Duration::from_millis(50);

thread_local! {
    static LAST_SCALE_Q4: Cell<u8> = const { Cell::new(4) };
    static SOURCE_SHOWN: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static OPEN_HANDLER: RefCell<Option<DiagramOpenHandler>> = const { RefCell::new(None) };
}

pub(crate) fn set_open_handler(handler: Option<DiagramOpenHandler>) {
    OPEN_HANDLER.with(|h| *h.borrow_mut() = handler);
}

fn open_modal_or_host(
    key: &str,
    source: &str,
    kind: FenceKind,
    diag: &Arc<RenderedDiagram>,
    window: &mut Window,
    cx: &mut App,
) {
    let custom = OPEN_HANDLER.with(|h| h.borrow().clone());
    if let Some(handler) = custom {
        handler(
            DiagramOpenRequest {
                key: key.to_owned(),
                source: source.to_owned(),
                kind,
                png_bytes: Arc::clone(&diag.png_bytes),
                logical_width: diag.logical_width,
                logical_height: diag.logical_height,
                pixel_width: diag.pixel_width,
                pixel_height: diag.pixel_height,
            },
            window,
            cx,
        );
        return;
    }
    open_modal(key, source, diag, window);
}

fn is_source_shown(key: &str) -> bool {
    SOURCE_SHOWN.with(|s| s.borrow().contains(key))
}

fn toggle_source_shown(key: &str, window: &mut Window) {
    SOURCE_SHOWN.with(|s| {
        let mut set = s.borrow_mut();
        if !set.remove(key) {
            if set.len() >= MAX_SOURCE_TOGGLES
                && let Some(oldest) = set.iter().next().cloned()
            {
                set.remove(&oldest);
            }
            set.insert(key.to_owned());
        }
    });
    window.refresh();
}

fn last_scale_q4() -> u8 {
    LAST_SCALE_Q4.with(Cell::get).clamp(4, 12)
}

fn is_group_message(id_prefix: &str, block_key: &str) -> bool {
    id_prefix.starts_with("group-msg-") || block_key.starts_with("group-msg-")
}

/// Computes the fitted logical `(width, height)` preserving aspect ratio without upscaling.
pub(crate) fn fit_diagram_size(
    logical_w: f32,
    logical_h: f32,
    max_w: f32,
    max_h: f32,
) -> (f32, f32) {
    let lw = logical_w.max(1.0);
    let lh = logical_h.max(1.0);
    let mw = max_w.max(1.0);
    let mh = max_h.max(1.0);
    let scale = (mw / lw).min(mh / lh).min(1.0);
    ((lw * scale).max(1.0), (lh * scale).max(1.0))
}

/// Renders a Mermaid or SVG fenced code block, or falls back to `fallback`.
pub(crate) fn render_fence(
    id_prefix: &str,
    block_key: &str,
    lang: Option<&str>,
    code: &str,
    theme: &Theme,
    handler: &ActionHandler,
    fallback: impl FnOnce() -> Div,
) -> Div {
    let Some(kind) = classify_fence(lang) else {
        return fallback();
    };
    if is_group_message(id_prefix, block_key) || code.len() > MAX_SOURCE_BYTES {
        return fallback();
    }
    let streaming = !is_syntax_cache_enabled();
    if streaming || is_fence_unclosed(code) {
        return fallback().when(streaming, |el| el.opacity(0.7));
    }
    if is_source_shown(block_key) {
        return render_source_with_toggle(id_prefix, block_key, theme, fallback());
    }
    let scale_q4 = last_scale_q4();
    let key = DiagramCacheKey::new(kind, code, *theme, scale_q4);
    let cached = global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key);

    match cached {
        Some(CacheEntry::Failed) => fallback(),
        Some(CacheEntry::Ready(diag)) => {
            render_diagram_card(id_prefix, block_key, kind, code, diag, theme, handler)
        }
        None | Some(CacheEntry::TimedOut) => {
            // Show muted syntax-highlighted source while parsing and rasterizing off-thread.
            let kick = DiagramKick {
                slot_key: block_key.to_owned(),
                kind,
                source: Arc::from(code),
                theme: *theme,
            };
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .debug_selector(|| "transcript-diagram-pending".to_owned())
                .child(fallback().opacity(0.7))
                .child(kick)
        }
    }
}

fn render_source_with_toggle(id_prefix: &str, block_key: &str, theme: &Theme, body: Div) -> Div {
    let group = SharedString::new_static("transcript-diag-src");
    let toggle_key = block_key.to_owned();
    let btn = small_icon_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-preview"))),
        group.clone(),
        Icon::Eye,
        strings::PREVIEW_TAB,
        theme,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        toggle_source_shown(&toggle_key, window);
    });
    div()
        .group(group)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .w_full()
        .min_w_0()
        .child(div().flex().justify_end().w_full().child(btn))
        .child(body)
}

fn small_icon_btn(
    id: ElementId,
    group_name: SharedString,
    glyph: Icon,
    tooltip: &'static str,
    theme: &Theme,
) -> Stateful<Div> {
    let btn_group = SharedString::new_static("transcript-diag-btn");
    let rest_ink = theme.text_tertiary();
    let hover_ink = theme.text_primary();
    let hover_bg = theme.control_hover();
    let tip_theme = *theme;
    div()
        .id(id)
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(22.0))
        .rounded(px(radius::RADIUS_MD))
        .text_color(rest_ink)
        .invisible()
        .opacity(0.0)
        .group_hover(group_name, |s| s.visible().opacity(1.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink).opacity(1.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            action_tooltip_view(tooltip, tip_theme, cx)
        })
        .child(icon(glyph, 12.0, rest_ink).group_hover(btn_group, move |s| s.text_color(hover_ink)))
}

fn render_diagram_card(
    id_prefix: &str,
    block_key: &str,
    kind: FenceKind,
    code: &str,
    diag: Arc<RenderedDiagram>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    // Keep selection block ordinals aligned with the fallback code block's line count,
    // binding the first slot atomically to the original raw fence source for drag-copy.
    let mut lines_iter = code.split('\n');
    let first_binding = lines_iter.next().and_then(|_| selection::take_binding());
    for _ in lines_iter {
        let _ = selection::take_binding();
    }

    let group = SharedString::new_static("transcript-diag");
    let copy_btn = small_icon_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-copy"))),
        group.clone(),
        Icon::Copy,
        strings::ASSISTANT_TOOL_COPY_CODE,
        theme,
    )
    .on_click(on_click_action(
        handler,
        TranscriptAction::CopyCode(code.to_owned()),
    ));

    let src_key = block_key.to_owned();
    let src_btn = small_icon_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-src"))),
        group.clone(),
        Icon::Code,
        strings::CATALOG_SOURCE,
        theme,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        toggle_source_shown(&src_key, window);
    });

    let open_key = block_key.to_owned();
    let open_src = code.to_owned();
    let open_diag = Arc::clone(&diag);
    let open_btn = small_icon_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-open"))),
        group.clone(),
        Icon::ExternalLink,
        strings::PREVIEW_OPEN_PREVIEW,
        theme,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        open_modal_or_host(&open_key, &open_src, kind, &open_diag, window, cx);
    });

    let click_key = block_key.to_owned();
    let click_src = code.to_owned();
    let click_diag = Arc::clone(&diag);
    let canvas = DiagramCanvas {
        slot_key: block_key.to_owned(),
        kind,
        source: Arc::from(code),
        theme: *theme,
        diag: Arc::clone(&diag),
        binding: first_binding,
    };

    let stage = div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-diag-stage"
        ))))
        .w_full()
        .min_w_0()
        .flex()
        .justify_center()
        .items_center()
        .px(px(12.0))
        .pb(px(12.0))
        .pt(px(2.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, crate::model::stop_selection_press)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            open_modal_or_host(&click_key, &click_src, kind, &click_diag, window, cx);
        })
        .child(canvas);

    let toolbar = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(2.0))
        .w_full()
        .px(px(6.0))
        .pt(px(4.0))
        .child(copy_btn)
        .child(src_btn)
        .child(open_btn);

    refresh_modal(block_key, code, &diag);

    div()
        .group(group)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(conversation_fill(theme))
        .border_1()
        .border_color(theme.border_hairline())
        .overflow_hidden()
        .debug_selector(|| "transcript-diagram-card".to_owned())
        .child(toolbar)
        .child(stage)
}

fn drain_evicted_images(window: &mut Window, cx: &mut App) {
    let evicted = global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain_evicted();
    for img in evicted {
        cx.drop_image(img, Some(window));
    }
}

fn schedule_render(
    slot_key: &str,
    kind: FenceKind,
    source: Arc<str>,
    theme: Theme,
    window: &mut Window,
    cx: &mut App,
) {
    drain_evicted_images(window, cx);
    let scale_q4 = quantize_scale(device_scale(window));
    LAST_SCALE_Q4.with(|c| c.set(scale_q4));
    let key = DiagramCacheKey {
        kind,
        source,
        theme,
        scale_q4,
    };
    let lookup = global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin_slot(slot_key, key);
    match lookup {
        SlotLookup::Hit => {
            window.defer(cx, |window, _| window.refresh());
        }
        SlotLookup::Pending => {}
        SlotLookup::Wait(delay) => {
            window
                .spawn(cx, async move |cx| {
                    // A little longer than asked, so the wait is over when the window redraws.
                    let timer = cx.background_executor().timer(delay + WAKE_MARGIN);
                    timer.await;
                    let _ = cx.update(|window, _| window.refresh());
                })
                .detach();
        }
        SlotLookup::Spawn(ticket) => {
            let scale = dequantize_scale(ticket.key.scale_q4);
            window
                .spawn(cx, async move |cx| {
                    let task_ticket = ticket.clone();
                    let outcome = cx
                        .background_executor()
                        .spawn(async move { execute_render(&task_ticket, scale) })
                        .await;
                    global_cache()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .complete(&ticket, outcome);
                    drop(ticket);
                    // Also after a dropped result: another diagram may be waiting for its turn.
                    let _ = cx.update(|window, _| window.refresh());
                })
                .detach();
        }
    }
}

pub(crate) fn execute_render(ticket: &RenderTicket, scale: f32) -> CacheEntry {
    let mut limits = RenderLimits::default();
    // Each retry gets twice the time, for a machine that is busy with something else.
    limits.max_time *= 2u32.pow(ticket.timeouts.min(MAX_TIMEOUTS));
    execute_render_within(ticket, scale, &limits)
}

/// Draws on a thread of its own: chat content decides how deep the SVG libraries recurse, and a
/// panic inside them must not reach the app.
pub(crate) fn execute_render_within(
    ticket: &RenderTicket,
    scale: f32,
    limits: &RenderLimits,
) -> CacheEntry {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("diagram".to_owned())
            .stack_size(RENDER_STACK_BYTES)
            .spawn_scoped(scope, || draw_and_decode(ticket, scale, limits))
            .map_or(CacheEntry::TimedOut, |thread| {
                thread.join().unwrap_or(CacheEntry::Failed)
            })
    })
}

fn draw_and_decode(ticket: &RenderTicket, scale: f32, limits: &RenderLimits) -> CacheEntry {
    let png = match render_diagram_to_png(
        ticket.key.kind,
        &ticket.key.source,
        &ticket.key.theme,
        scale,
        limits,
    ) {
        Ok(png) => png,
        Err(DiagramError::Timeout) => return CacheEntry::TimedOut,
        Err(_) => return CacheEntry::Failed,
    };
    let Some(image) = decode_png_to_render_image(&png.png_bytes) else {
        return CacheEntry::Failed;
    };
    CacheEntry::Ready(Arc::new(RenderedDiagram {
        image,
        png_bytes: png.png_bytes,
        logical_width: png.logical_width,
        logical_height: png.logical_height,
        pixel_width: png.pixel_width,
        pixel_height: png.pixel_height,
        scale_q4: ticket.key.scale_q4,
    }))
}

/// Zero-size element that triggers an off-thread diagram render during `prepaint`.
struct DiagramKick {
    slot_key: String,
    kind: FenceKind,
    source: Arc<str>,
    theme: Theme,
}

impl Element for DiagramKick {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(0.0).into();
        style.size.height = px(0.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        schedule_render(
            &self.slot_key,
            self.kind,
            Arc::clone(&self.source),
            self.theme,
            window,
            cx,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Aspect-fitted inline diagram element respecting narrow panes, `33dvh` cap, and HiDPI scale.
struct DiagramCanvas {
    slot_key: String,
    kind: FenceKind,
    source: Arc<str>,
    theme: Theme,
    diag: Arc<RenderedDiagram>,
    binding: Option<SelectionBinding>,
}

struct CanvasPrepaint {
    hitbox: Hitbox,
}

impl Element for DiagramCanvas {
    type RequestLayoutState = ();
    type PrepaintState = CanvasPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        let lw = self.diag.logical_width;
        let lh = self.diag.logical_height;
        let style = Style::default();
        let id = window.request_measured_layout(style, move |_, avail, window, _| {
            let max_w = match avail.width {
                AvailableSpace::Definite(w) => design(w),
                _ => lw,
            };
            let vh = design(window.viewport_size().height);
            let max_h = if vh > 0.0 {
                (vh * INLINE_VIEWPORT_H_RATIO).max(MIN_INLINE_MAX_H_PX)
            } else {
                DEFAULT_INLINE_MAX_H_PX
            };
            let (w, h) = fit_diagram_size(lw, lh, max_w, max_h);
            Size {
                width: px(w),
                height: px(h),
            }
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> CanvasPrepaint {
        drain_evicted_images(window, cx);
        let scale_q4 = quantize_scale(device_scale(window));
        if scale_q4 != self.diag.scale_q4 {
            LAST_SCALE_Q4.with(|c| c.set(scale_q4));
            schedule_render(
                &self.slot_key,
                self.kind,
                Arc::clone(&self.source),
                self.theme,
                window,
                cx,
            );
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(binding) = self.binding.take()
            && binding.can_register()
        {
            let clip = window.content_mask().bounds;
            let span = VisualSpan {
                origin: bounds.origin,
                line_height: bounds.size.height,
                width: bounds.size.width,
                text_range: 0..self.source.len(),
                metric: SpanMetric::Atomic,
            };
            binding.register(
                Arc::clone(&self.source),
                bounds,
                clip,
                hitbox.clone(),
                vec![span],
                Vec::new(),
            );
        }
        CanvasPrepaint { hitbox }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut CanvasPrepaint,
        window: &mut Window,
        _: &mut App,
    ) {
        window.set_cursor_style(CursorStyle::PointingHand, &prepaint.hitbox);
        let _ = window.paint_image(
            bounds,
            bounds,
            Corners::default(),
            Arc::clone(&self.diag.image),
            0,
            false,
        );
    }
}
