//! User-bubble 4-line clamp bottom fade, user-row layout tracking, and sticky pinned
//! user prompt (`top: 1px` + `2.8rem` curtain fade) without `.absolute()` calls.
//!
//! `28e866ada7`: `thread/user-message.tsx:488-507,544,678-688`, `thread/redesign.css:36,586-622`,
//! `thread/use-sticky-prompt-clip.ts:23,51,92,111-129`, `styles.css:2005-2008,2057-2066`.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{chat, chat_px, design, px};

use gpui::{
    AnyElement, App, AvailableSpace, Background, Bounds, ContentMask, Div, Element, ElementId,
    GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    ParentElement, Pixels, Style, Styled, Window, auto, div, fill, linear_color_stop,
    linear_gradient, point, prelude::FluentBuilder, relative, size,
};
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::backdrop::{backed, paint_stage_mask};
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::reveal::{RevealBar, TabSlot};
use wings_ui::z_order;

use crate::hover::conversation_fill;
use crate::message_actions::action_slot::Slot;
use crate::message_actions::user_message_group_name;
use crate::model::{ActionHandler, AttachmentImage, MessageAttachment, TranscriptMessage};
use crate::prompt_editor::{render_editor, take_editor};
use crate::reply_header::render_message_reply_header;
use crate::view::attachment_thumb::render_user_attachments_slot;
use crate::view::{
    TRANSCRIPT_MAX_WIDTH, USER_BUBBLE_CLAMP_MAX_HEIGHT, USER_BUBBLE_MIN_MAX_WIDTH,
    build_user_bubble, editor_bubble,
};
use crate::widgets::MessageBottoms;

/// Fractional position inside the 4-line clamp where the bottom fade begins (`styles.css:2064`).
pub(crate) const USER_BUBBLE_CLAMP_FADE_START: f32 = 0.55;
/// Overflow tolerance before enabling the clamp fade (`user-message.tsx:544`: `clampHeight + 1`).
pub(crate) const USER_BUBBLE_CLAMP_TOLERANCE_PX: f32 = 1.0;
/// Resting top offset of a pinned user prompt (`styles.css:2006`: `--sticky-human-top + 1px`).
pub(crate) const STICKY_HUMAN_OFFSET_PX: f32 = 1.0;
/// Height of `[data-slot='aui_sticky-prompt-edge']` (`2.8rem` / `44.8px`, `redesign.css:608`).
pub(crate) const STICKY_EDGE_FADE_HEIGHT_PX: f32 = 44.8;
/// Midpoint stop opacity of the sticky edge curtain (`redesign.css:613`: `80%` at `50%`).
pub(crate) const STICKY_EDGE_MID_OPACITY: f32 = 0.8;
/// Minimum visible strip below a pinned prompt to show the edge curtain (`9rem`, `use-sticky-prompt-clip.ts:23`).
pub(crate) const STICKY_EDGE_MIN_VISIBLE_PX: f32 = 144.0;
/// Half-pixel straddle margin (`use-sticky-prompt-clip.ts:66,92`).
const STICKY_STRADDLE_MARGIN_PX: f32 = 0.5;

/// Opaque composited user-bubble fill (`stage` blended with `--portal-conversation-fill`).
pub(crate) fn user_bubble_surface_fill(theme: &Theme) -> Hsla {
    theme
        .stage()
        .blend(theme.bubble_fill(conversation_fill(theme)))
}

/// Returns `true` when unclamped body height exceeds the 4-line clamp limit by `> 1px`.
pub(crate) fn user_body_is_clamped(unclamped_height_px: f32) -> bool {
    unclamped_height_px.is_finite()
        && unclamped_height_px > chat(USER_BUBBLE_CLAMP_MAX_HEIGHT) + USER_BUBBLE_CLAMP_TOLERANCE_PX
}

fn sanitize_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Finite bounds with positive size. Check `f32` since `Pixels::cmp` orders NaN above zero.
pub(crate) fn is_valid_viewport(bounds: Bounds<Pixels>) -> bool {
    let (x, y, w, h, r, b) = (
        design(bounds.origin.x),
        design(bounds.origin.y),
        design(bounds.size.width),
        design(bounds.size.height),
        design(bounds.right()),
        design(bounds.bottom()),
    );
    x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && r.is_finite()
        && b.is_finite()
        && w > 0.0
        && h > 0.0
}

/// Computes the bottom fade strip rectangle covering `55%..100%` of the clamped box.
pub(crate) fn clamp_fade_bounds(
    body_bounds: Bounds<Pixels>,
    clamp_height_px: f32,
) -> Bounds<Pixels> {
    let clamp_h = sanitize_non_negative(clamp_height_px);
    let top_offset = clamp_h * USER_BUBBLE_CLAMP_FADE_START;
    Bounds::new(
        point(body_bounds.origin.x, body_bounds.origin.y + px(top_offset)),
        size(body_bounds.size.width, px(clamp_h - top_offset)),
    )
}

/// Linear gradient fading from opaque `surface` at the bottom to transparent at the top.
pub(crate) fn user_clamp_fade_gradient(surface: Hsla) -> Background {
    linear_gradient(
        0.0,
        linear_color_stop(surface, 0.0),
        linear_color_stop(surface.opacity(0.0), 1.0),
    )
}

/// Wraps a user-bubble text element inside `max-h: 92px; overflow: hidden` and paints a
/// `55%..100%` bottom fade only when the child overflows the clamp.
pub(crate) struct ClampedBodyFade {
    child: AnyElement,
    fade_surface: Hsla,
}

impl ClampedBodyFade {
    pub(crate) fn new(child: impl IntoElement, fade_surface: Hsla) -> Self {
        Self {
            child: child.into_any_element(),
            fade_surface,
        }
    }
}

impl Element for ClampedBodyFade {
    type RequestLayoutState = LayoutId;
    type PrepaintState = bool;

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
    ) -> (LayoutId, LayoutId) {
        let child_id = self.child.request_layout(window, cx);
        let style = Style {
            size: size(relative(1.0).into(), auto()),
            min_size: size(px(0.0).into(), auto()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [child_id], cx), child_id)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_id: &mut LayoutId,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.child.prepaint(window, cx);
        let child_h = design(window.layout_bounds(*child_id).size.height);
        user_body_is_clamped(child_h.max(design(bounds.size.height)))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut LayoutId,
        clamped: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        let width = design(bounds.size.width);
        if *clamped
            && width.is_finite()
            && width > 0.0
            && design(bounds.origin.x).is_finite()
            && design(bounds.origin.y).is_finite()
        {
            let rect = clamp_fade_bounds(bounds, chat(USER_BUBBLE_CLAMP_MAX_HEIGHT));
            window.paint_quad(fill(rect, user_clamp_fade_gradient(self.fade_surface)));
        }
    }
}

/// Measured natural height of a user row when paired with an outer attachment strip.
pub(crate) type UserRowHeightCell = Rc<Cell<Option<f32>>>;

// An unpinned bubble with outer attachments still contributes its own height on re-pin.
const MEASURE_ONLY: usize = usize::MAX;

/// Metadata stored per direct child of the transcript column for frame-1 prepaint tracking.
pub(crate) struct ColumnChildMeta {
    pub(crate) weight: usize,
    pub(crate) sticky_entry: Option<(usize, Option<UserRowHeightCell>)>,
}

impl ColumnChildMeta {
    pub(crate) const fn plain(weight: usize) -> Self {
        Self {
            weight,
            sticky_entry: None,
        }
    }
}

/// Snapshot of a user message eligible to render pinned at the top of the scroll viewport.
pub(crate) struct StickyUserEntry {
    pub(crate) sticky_prefix: String,
    pub(crate) msg: TranscriptMessage,
    /// Set while the pinned copy is drawn over the prompt in the flow.
    pub(crate) covered: Rc<Cell<bool>>,
}

/// Per-frame measured child span used by [`resolve_sticky_prompt`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StickyChildSample {
    pub(crate) top: f32,
    pub(crate) bottom: f32,
    pub(crate) entry_index: Option<usize>,
    pub(crate) row_height: f32,
}

/// Shared per-frame samples written during `column` prepaint and read by [`StickyPromptOverlay`].
pub(crate) type StickySamples = Rc<RefCell<Vec<StickyChildSample>>>;

/// Computed sticky overlay geometry in logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StickyPromptPlacement {
    pub(crate) entry_index: usize,
    pub(crate) pinned_top: f32,
    pub(crate) pinned_bottom: f32,
    pub(crate) show_edge_fade: bool,
}

fn user_aligned_row(slot: Div) -> Div {
    // thread/redesign.css:655-669: `max-width: min(100%, max(380px, 60%))`.
    div()
        .flex()
        .justify_end()
        .w_full()
        .min_w_0()
        .child(
            div()
                .flex_basis(relative(0.4))
                .flex_shrink(10_000.0)
                .min_w_0(),
        )
        .child(slot)
}

/// Returns true for a file-only user turn (no prose, at least one attachment, none an
/// image), matching `519585b` `thread/user-message.tsx:265-271` (`isChipOnlyTurn`).
pub(crate) fn is_chip_only_turn(has_body: bool, attachments: &[MessageAttachment]) -> bool {
    let chip =
        |a: &MessageAttachment| !a.is_image && crate::media_player::attachment_item(a).is_none();
    !has_body && !attachments.is_empty() && attachments.iter().all(chip)
}

/// Renders the right-aligned user bubble row (without outer attachments).
#[cfg(test)]
pub(crate) fn render_user_row(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    build_user_row(prefix, msg, theme, handler, |bar| bar)
}

fn build_user_row(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
    order_tabs: impl Fn(RevealBar) -> RevealBar + 'static,
) -> Div {
    let has_body = !msg.content.trim().is_empty();
    let chip_only = is_chip_only_turn(has_body, &msg.attachments);
    let editor = msg.facts.editing.then(|| take_editor(&msg.id)).flatten();
    let editing = editor.is_some();
    let show_hover = !msg.streaming && (has_body || !msg.attachments.is_empty()) && !editing;
    let mut controls = show_hover.then(Slot::prompt);
    let position = controls.clone();
    let bubble = ((has_body || chip_only) && !editing).then(|| {
        let bubble = build_user_bubble(prefix, msg, has_body, chip_only, theme, handler);
        // Beside the bubble, not in it: a pinned prompt hands on its Tab stops, which only fit where
        // no element id lies between.
        div()
            .relative()
            .flex()
            .flex_col()
            .max_w_full()
            .min_w_0()
            .child(bubble)
            .children(controls.take())
    });
    let slot = div()
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .flex_basis(px(USER_BUBBLE_MIN_MAX_WIDTH))
        .min_w_0()
        .flex()
        .flex_col()
        .items_end()
        .when_some(msg.branch_label.as_ref(), |el, branch| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .max_w_full()
                    .min_w_0()
                    .mb(px(8.0))
                    .gap(px(6.0))
                    .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(chat_px(16.8))
                    .text_color(theme.text_tertiary())
                    .child(badge(
                        branch.clone(),
                        BadgeTone::Neutral,
                        BadgeStyle::Outline,
                        theme,
                    )),
            )
        })
        .when_some(msg.reply_to.as_ref(), |el, reply| {
            el.child(render_message_reply_header(prefix, reply, theme, handler))
        })
        .when_some(editor, |el, slot| {
            let bubble = editor_bubble(theme);
            el.child(render_editor(prefix, slot, bubble, theme, handler))
        })
        .children(bubble)
        .when_some(controls, |el, controls| {
            el.child(div().relative().w_full().h_0().child(controls))
        });
    let row = if editing {
        // The editor takes the whole column (`redesign.css:677`).
        div().flex().w_full().min_w_0().child(slot)
    } else {
        user_aligned_row(slot)
    };
    // The whole row shows the controls (`group/user-message`), also on the way to them.
    let row = row.py(px(spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE));
    if let Some(slot) = position {
        let row = row.group(user_message_group_name(prefix));
        return slot.attach(row, prefix, msg, theme, handler, order_tabs);
    }
    row
}

pub(crate) fn prompt_pins(msg: &TranscriptMessage) -> bool {
    !msg.facts.unpinned && !msg.facts.editing
}

/// Renders a user turn in normal flow and records its sticky entry when pinnable.
pub(crate) fn render_user_tracked(
    prefix: &str,
    msg: &TranscriptMessage,
    images: &HashMap<String, AttachmentImage>,
    theme: &Theme,
    handler: &ActionHandler,
    sticky_entries: &mut Vec<StickyUserEntry>,
) -> (Div, Option<(usize, Option<UserRowHeightCell>)>) {
    let has_body = !msg.content.trim().is_empty();
    let chip_only = is_chip_only_turn(has_body, &msg.attachments);
    let has_outer = !msg.attachments.is_empty() && !chip_only;
    let covered = Rc::new(Cell::new(false));
    let cover = covered.clone();
    let order = move |bar: RevealBar| bar.covered_by(cover.clone());
    let user_row = build_user_row(prefix, msg, theme, handler, order);
    let (el, cell) = if has_outer {
        // thread/user-message.tsx:58-76,703-714: outer attachments scroll away beneath the pinned row.
        let cell = UserRowHeightCell::default();
        let cell_ref = Rc::clone(&cell);
        let atts = render_user_attachments_slot(prefix, &msg.attachments, images, theme, handler);
        let wrapped = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .child(user_row)
            .child(user_aligned_row(atts))
            .on_children_prepainted(move |children, _, _| {
                cell_ref.set(children.first().map(|b| design(b.size.height)));
            });
        (wrapped, Some(cell))
    } else {
        (user_row, None)
    };
    let tracked = if prompt_pins(msg) && (has_body || chip_only) {
        let entry_idx = sticky_entries.len();
        sticky_entries.push(StickyUserEntry {
            sticky_prefix: format!("sticky-{prefix}-{entry_idx}"),
            msg: msg.clone(),
            covered,
        });
        Some((entry_idx, cell))
    } else {
        cell.map(|c| (MEASURE_ONLY, Some(c)))
    };
    (el, tracked)
}

/// Resolves which (if any) user prompt pins against `viewport_top` and whether to show the
/// `2.8rem` curtain fade (`styles.css:2006`, `use-sticky-prompt-clip.ts:23-129`).
pub(crate) fn resolve_sticky_prompt(
    samples: &[StickyChildSample],
    viewport_top: f32,
    viewport_bottom: f32,
) -> Option<StickyPromptPlacement> {
    if !viewport_top.is_finite() || !viewport_bottom.is_finite() || viewport_bottom <= viewport_top
    {
        return None;
    }
    let sticky_top = viewport_top + STICKY_HUMAN_OFFSET_PX;
    if !sticky_top.is_finite() {
        return None;
    }
    let is_valid_user = |s: &StickyChildSample| {
        s.entry_index.is_some()
            && s.top.is_finite()
            && s.row_height.is_finite()
            && s.row_height > 0.0
    };
    let (active_pos, active) = samples
        .iter()
        .enumerate()
        .rev()
        .find(|(_, s)| is_valid_user(s) && s.top < sticky_top)?;
    let entry_index = active.entry_index?;
    let next_user_top = samples[active_pos + 1..]
        .iter()
        .find(|s| is_valid_user(s))
        .map(|s| s.top);
    let mut pinned_top = sticky_top;
    if let Some(next_top) = next_user_top
        && next_top < sticky_top + active.row_height
    {
        pinned_top = next_top - active.row_height;
    }
    let pinned_bottom = pinned_top + active.row_height;
    if !pinned_top.is_finite()
        || !pinned_bottom.is_finite()
        || !(pinned_top - viewport_top).is_finite()
        || !(pinned_bottom - viewport_top).is_finite()
        || pinned_bottom <= viewport_top
    {
        return None;
    }
    let scrolled_past = active.top < viewport_top - STICKY_STRADDLE_MARGIN_PX;
    let at_rest = (pinned_top - sticky_top).abs() <= STICKY_STRADDLE_MARGIN_PX;
    let has_straddling = samples.iter().enumerate().any(|(idx, s)| {
        let (top, bottom) = if idx == active_pos {
            (s.top + s.row_height, s.bottom)
        } else {
            (s.top, s.bottom)
        };
        top.is_finite()
            && bottom.is_finite()
            && bottom > top
            && (pinned_bottom - top).is_finite()
            && pinned_bottom - top > STICKY_STRADDLE_MARGIN_PX
            && bottom > pinned_bottom + STICKY_STRADDLE_MARGIN_PX
    });
    let show_edge_fade = scrolled_past
        && at_rest
        && has_straddling
        && (viewport_bottom - pinned_bottom) >= STICKY_EDGE_MIN_VISIBLE_PX;
    Some(StickyPromptPlacement {
        entry_index,
        pinned_top,
        pinned_bottom,
        show_edge_fade,
    })
}

/// Two-segment `2.8rem` curtain fade (`100% -> 80% @ 50% -> 0%`, `thread/redesign.css:602-615`).
pub(crate) fn build_sticky_edge_fade(stage: Hsla) -> Div {
    let half = STICKY_EDGE_FADE_HEIGHT_PX * 0.5;
    let mid = stage.opacity(STICKY_EDGE_MID_OPACITY);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .child(div().flex_none().w_full().h(px(half)).bg(linear_gradient(
            180.0,
            linear_color_stop(stage, 0.0),
            linear_color_stop(mid, 1.0),
        )))
        .child(div().flex_none().w_full().h(px(half)).bg(linear_gradient(
            180.0,
            linear_color_stop(mid, 0.0),
            linear_color_stop(stage.opacity(0.0), 1.0),
        )))
}

/// Attaches a single `on_children_prepainted` listener updating scroll-pill bottoms and
/// sticky-prompt row bounds (GPUI overwrites `prepaint_listener` on repeated calls).
pub(crate) fn attach_transcript_trackers(
    column: Div,
    metas: Vec<ColumnChildMeta>,
    bottoms: Option<&MessageBottoms>,
    sticky: Option<&StickySamples>,
    layout: super::resize_column::ReadingColumn,
) -> Div {
    let row_tops = crate::reply_header::take_active_row_tops();
    let (window_plan, fallback_sticky) = crate::windowing::take_window_plan(sticky.is_some());
    let sticky = sticky.cloned().or(fallback_sticky);
    if bottoms.is_none() && sticky.is_none() && row_tops.is_none() && window_plan.is_none() {
        return column;
    }
    let bottoms = bottoms.map(Rc::clone);
    column.on_children_prepainted(move |children, window, cx| {
        if let Some(sink) = &bottoms {
            let mut out = sink.borrow_mut();
            out.clear();
            for (bounds, meta) in children.iter().zip(&metas) {
                let height = design(bounds.size.height);
                if meta.weight > 0
                    && height.is_finite()
                    && height > 0.0
                    && design(bounds.bottom()).is_finite()
                {
                    out.push((bounds.bottom(), meta.weight));
                }
            }
        }
        if let Some(sink) = &sticky {
            let mut out = sink.borrow_mut();
            out.clear();
            for (bounds, meta) in children.iter().zip(&metas) {
                let (top, bottom) = (design(bounds.origin.y), design(bounds.bottom()));
                let entry_index = match meta.sticky_entry {
                    Some((i, _)) if i != MEASURE_ONLY => Some(i),
                    _ => None,
                };
                out.push(StickyChildSample {
                    top,
                    bottom,
                    entry_index,
                    row_height: meta.sticky_height(bottom - top),
                });
            }
        }
        let vp = window.content_mask().bounds;
        if let Some(plan) = &window_plan {
            let cap = layout.capped(vp.size.width, wings_ui::scale::device_scale(window));
            let tops = row_tops.as_ref();
            if plan.record_prepaint(&children, &metas, bottoms.as_ref(), tops, vp, cap) {
                window.defer(cx, |w, _| w.refresh());
            }
        } else if let Some(tops) = &row_tops {
            crate::reply_header::record_row_tops(tops, &children, tops.matches_metas(&metas), vp);
        }
    })
}

/// Zero-size sentinel that defers drawing the active sticky user prompt at
/// [`z_order::STAGE_OVERLAY`] (strictly below [`z_order::POPOVER`]) clipped to the
/// enclosing scroll viewport — zero `.absolute()` calls and no `wings-app` scroll wiring.
pub(crate) struct StickyPromptOverlay {
    entries: Vec<StickyUserEntry>,
    samples: StickySamples,
    leading: Option<(usize, Rc<RefCell<Option<StickyChildSample>>>)>,
    self_scrolled: bool,
    theme: Theme,
    handler: ActionHandler,
    tab_slot: TabSlot,
}

impl StickyPromptOverlay {
    /// Mount this before the messages: the pinned prompt is the topmost thing in the chat.
    pub(crate) fn tab_stops(&self) -> impl IntoElement + use<> {
        self.tab_slot.element()
    }
}

/// Outer horizontal gutter inside the sticky overlay: `0px` when self-scrolled (the outer
/// `root` already applies the gutter around the scroll container) and `16px` when host-scrolled.
pub(crate) const fn sticky_horizontal_gutter(self_scrolled: bool) -> f32 {
    if self_scrolled {
        0.0
    } else {
        spacing::PORTAL_COLUMN_CONVERSATION_GUTTER
    }
}

/// Returns a [`StickyPromptOverlay`] when at least one user prompt is present in flow.
pub(crate) fn optional_sticky_prompt(
    mut entries: Vec<StickyUserEntry>,
    samples: Option<StickySamples>,
    self_scrolled: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<StickyPromptOverlay> {
    let (samples, leading) = match crate::windowing::take_leading_sticky() {
        Some(lh) => {
            let idx = entries.len();
            entries.push(lh.entry);
            (samples.or(lh.fallback_samples), Some((idx, lh.sample)))
        }
        None => (samples, None),
    };
    let samples = samples?;
    (!entries.is_empty()).then(|| StickyPromptOverlay {
        entries,
        samples,
        leading,
        self_scrolled,
        theme: *theme,
        handler: Rc::clone(handler),
        tab_slot: TabSlot::default(),
    })
}

/// Builds the opaque sticky prompt header band without `.overflow_hidden()` so the hovered
/// `30px` user `Copy` bar (extending `18px` past `py(12)`) stays unclipped; [`RevealBar`]
/// keeps it hidden at rest and `defer_draw` clips the overlay to `viewport`.
fn build_sticky_band(
    pinned_row: Div,
    viewport_width: Pixels,
    band_height_px: f32,
    top_offset_px: f32,
    gutter_px: f32,
    stage: Hsla,
) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .w(viewport_width)
        .h(px(band_height_px.max(0.0)))
        .bg(stage)
        .block_mouse_except_scroll()
        .child(
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .mt(px(top_offset_px))
                .px(px(gutter_px))
                .child(crate::selection::ext::margin::wrap_sticky_column(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(px(TRANSCRIPT_MAX_WIDTH))
                        .mx_auto()
                        .px(px(spacing::PORTAL_COMPOSER_INSET))
                        .child(pinned_row),
                )),
        )
}

impl Element for StickyPromptOverlay {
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
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = window.content_mask().bounds;
        if !is_valid_viewport(viewport) {
            return;
        }
        let vp_top = design(viewport.origin.y);
        let placement = {
            let samples = self.samples.borrow();
            let lead = self.leading.as_ref().and_then(|(idx, cell)| {
                (*cell.borrow()).map(|s| StickyChildSample {
                    entry_index: Some(*idx),
                    ..s
                })
            });
            crate::windowing::resolve_sticky_with_leading(
                lead,
                &samples,
                vp_top,
                design(viewport.bottom()),
            )
        };
        let pinned = placement.as_ref().map(|p| p.entry_index);
        for (idx, entry) in self.entries.iter().enumerate() {
            entry.covered.set(pinned == Some(idx));
        }
        let Some(p) = placement else { return };
        let Some(entry) = self.entries.get(p.entry_index) else {
            return;
        };
        let stage = self.theme.stage();
        let slot = self.tab_slot.clone();
        let (prefix, msg) = (&entry.sticky_prefix, &entry.msg);
        let order = move |bar: RevealBar| bar.tab_slot(slot.clone());
        let pinned_row = build_user_row(prefix, msg, &self.theme, &self.handler, order);
        let band = crate::selection::ext::margin::with_sticky_msg(&msg.id, || {
            build_sticky_band(
                pinned_row,
                viewport.size.width,
                p.pinned_bottom - vp_top,
                p.pinned_top - vp_top,
                sticky_horizontal_gutter(self.self_scrolled),
                self.theme.stage_fill(),
            )
        });
        let theme = self.theme;
        let band = backed(band, move |bounds, window, cx| {
            if theme.has_backdrop() {
                paint_stage_mask(bounds, &theme, window, cx);
            }
        });
        let mut overlay = div()
            .flex()
            .flex_col()
            .w(viewport.size.width)
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .text_color(self.theme.text_primary())
            .child(band)
            .when(p.show_edge_fade && !theme.window_is_glass(), |el| {
                el.child(build_sticky_edge_fade(stage))
            })
            .into_any_element();
        overlay.layout_as_root(
            size(
                AvailableSpace::Definite(viewport.size.width),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        window.defer_draw(
            overlay,
            viewport.origin,
            z_order::STAGE_OVERLAY,
            Some(ContentMask { bounds: viewport }),
        );
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

#[cfg(test)]
#[path = "sticky_prompt_hit_tests.rs"]
mod hit_tests;
#[cfg(test)]
#[path = "sticky_prompt_tests.rs"]
mod tests;
