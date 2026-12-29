//! Portal composer card view: single-row resting bar / expanded draft editor,
//! attachments, 2px three-stop gradient bottom edge, and deferred popover menus.
//!
//! Geometry and tokens match `519585b` `portal-composer.css` (`[data-portal-composer]`).

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{chat, chat_px, design, px};

use gpui::{
    AnyElement, App, Bounds, BoxShadow, Div, Element, ElementId, ExternalPaths, GlobalElementId,
    Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton,
    ParentElement, Pixels, ScrollHandle, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::spinner;
use wings_ui::theme::css_shadow_blur;

use crate::attach_menu::{plugin_rows, render_attach_slot};
use crate::attachments::wrap_attachments_slot;
use crate::connection_notice::wrap_with_connection_notice;
use crate::context_menu::open_context_menu;
use crate::live_key::{LiveKeyState, enter_frame_live_key};
use crate::menus::{ComposerAnchors, ComposerWidthTier, TriggerBounds, model_menu_key_handler};
use crate::model::{
    ActionHandler, COMPOSER_DOCK_GROUP, ComposerAction, ComposerMenu, ComposerState,
    on_click_action,
};
use crate::refs::{ChipTone, TextSegment, split_chip_lines};
use crate::status_stack::{
    apply_scrolled_up_fade, has_context_header, has_status_stack_content, render_context_header,
    wrap_composer_with_status_stack,
};
use crate::suggestion_hint::{wrap_editor_with_suggestion, wrap_static_placeholder};
use crate::toolbar::render_tools_with_models;
use crate::voice_ui::{render_live_words, render_talk_strip};

#[path = "completion_popover.rs"]
pub mod completion_popover;
#[path = "composer_edge.rs"]
mod edge;
#[path = "edit_banner.rs"]
pub mod edit_banner;
#[cfg(test)]
use crate::toolbar::{render_tools, render_voice_button, render_voice_toggle};
#[cfg(test)]
pub(crate) use edge::sample_composer_edge_srgb;
#[cfg(test)]
use gpui::Rgba;
#[cfg(test)]
use wings_icons::generated::Icon;

/// Maximum logical width of the conversation composer card (`960px`, no outer 5px grab padding).
pub const COMPOSER_MAX_WIDTH_PX: f32 = spacing::PORTAL_COLUMN_CONVERSATION;
/// Resting minimum height of the Portal composer card (`36 + 7 + 7 + 2 + 2 = 54px`).
pub const COMPOSER_MIN_HEIGHT_PX: f32 = 54.0;
/// Minimum height of the resting single-row draft editor (`2.25rem` / `36px`).
pub const COMPOSER_EDITOR_MIN_HEIGHT_PX: f32 = 36.0;
/// Minimum height of the expanded draft editor (`1.375rem` / `22px`).
const COMPOSER_EDITOR_EXPANDED_MIN_HEIGHT_PX: f32 = 22.0;
/// Maximum height of the draft editor text area (`15rem` / `240px`).
pub const COMPOSER_EDITOR_MAX_HEIGHT_PX: f32 = 240.0;
/// Thickness of the bottom gradient edge bar (`2px`).
pub const COMPOSER_EDGE_HEIGHT_PX: f32 = 2.0;
/// Fractional position of the middle spectrum-red stop (`84.135%`).
pub const COMPOSER_EDGE_MID_STOP: f32 = 0.84135;
/// Shared square control size (`--composer-control-size: 2.25rem` / `36px`).
pub(crate) const CONTROL_SIZE_PX: f32 = 36.0;
/// Inner padding of `[data-slot='composer-surface']` around both `CodingStatusRow` and
/// `.portal-composer-body` (`padding: 7px 7px 9px` minus the `2px` bottom spectrum edge,
/// `519585b` `portal-composer.css:825`).
pub(crate) const COMPOSER_SURFACE_PAD_PX: f32 = 7.0;

/// Maps a semantic inline reference [`ChipTone`] to `(foreground, background)` colors matching
/// Hermes Desktop's `.ref` / `[data-ref]` rules (colored text with a transparent background).
pub fn chip_tone_colors(tone: ChipTone, theme: &Theme) -> (Hsla, Hsla) {
    crate::refs::tone_colors(tone, theme)
}

/// Renders the Portal composer card using in-place anchoring for active popovers.
pub fn render_composer(
    state: &ComposerState,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    let anchors = ComposerAnchors::default();
    render_composer_inner(state, None, anchors, None, theme, on_action)
}

/// Renders the Portal composer card with explicit [`ComposerAnchors`] for its
/// Effort, Model, and More popovers.
pub fn render_composer_with_anchors(
    state: &ComposerState,
    anchors: ComposerAnchors,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_composer_inner(state, None, anchors, None, theme, on_action)
}

/// Renders the Portal composer card mounting an optional live editor element
/// (such as `Entity<ComposerInput>::into_any_element()`) in the input slot.
pub fn render_composer_with_input(
    state: &ComposerState,
    input: Option<AnyElement>,
    anchors: ComposerAnchors,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_composer_inner(state, input, anchors, None, theme, on_action)
}

/// Renders the Portal composer card mounting an optional live editor element and
/// automatically capturing/reading Model, Effort, and More trigger bounds via `bounds`.
pub fn render_composer_with_bounds(
    state: &ComposerState,
    input: Option<AnyElement>,
    bounds: &TriggerBounds,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    let anchors = bounds.anchors();
    render_composer_inner(state, input, anchors, Some(bounds), theme, on_action)
}

/// Vertical `(top, bottom)` padding for `.portal-composer-field` inside `[data-expanded]`,
/// centering the empty placeholder (`(3, 3)`) and matching `(4, 2)` when editing or dragging.
pub(crate) const fn expanded_field_vertical_padding(showing_placeholder: bool) -> (f32, f32) {
    if showing_placeholder {
        (3.0, 3.0)
    } else {
        (4.0, 2.0)
    }
}

/// Whether something besides the draft's width puts it on its own row.
pub(crate) fn is_expanded(state: &ComposerState) -> bool {
    state.dragging
        || state.transcribing
        || state.voice_active
        || !state.attachments.is_empty()
        || state.text.contains('\n')
}

thread_local! {
    static ACTIVE_EDITOR_SCROLL: RefCell<Vec<(ScrollHandle, f32)>> = const { RefCell::new(Vec::new()) };
}

struct EditorScrollPop;
impl Drop for EditorScrollPop {
    fn drop(&mut self) {
        ACTIVE_EDITOR_SCROLL.with(|s| {
            let _ = s.borrow_mut().pop();
        });
    }
}

struct EditorScrollScope {
    scroll: ScrollHandle,
    pad_y: f32,
    child: AnyElement,
}

impl Element for EditorScrollScope {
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
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(w, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(w, cx);
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        ACTIVE_EDITOR_SCROLL.with(|s| s.borrow_mut().push((self.scroll.clone(), self.pad_y)));
        let _guard = EditorScrollPop;
        self.child.paint(w, cx);
    }
}

pub(crate) fn scroll_span_delta(
    vp_top: f32,
    vp_bottom: f32,
    item_top: f32,
    item_bottom: f32,
) -> f32 {
    if ![vp_top, vp_bottom, item_top, item_bottom]
        .into_iter()
        .all(f32::is_finite)
        || vp_bottom <= vp_top
    {
        return 0.0;
    }
    if item_top < vp_top {
        vp_top - item_top
    } else if item_bottom > vp_bottom {
        (vp_bottom - item_bottom).max(vp_top - item_top)
    } else {
        0.0
    }
}

pub(crate) fn scroll_rect_into_view(
    scroll: &ScrollHandle,
    top: Pixels,
    bottom: Pixels,
    pad: f32,
) -> Option<bool> {
    let vp = scroll.bounds();
    let (vt, vb) = (design(vp.top()) + pad, design(vp.bottom()) - pad);
    if !vt.is_finite() || !vb.is_finite() || vb <= vt {
        return None;
    }
    let delta = scroll_span_delta(vt, vb, design(top), design(bottom));
    let cur = scroll.offset();
    let cur_y = design(cur.y);
    if !cur_y.is_finite() || delta.abs() <= 0.5 {
        return Some(false);
    }
    let next_y = clamp_scroll_target_y(cur_y, delta, design(scroll.max_offset().y));
    if (next_y - cur_y).abs() <= 0.5 {
        return Some(false);
    }
    scroll.set_offset(point(cur.x, px(next_y)));
    Some(true)
}

pub(crate) fn clamp_scroll_target_y(cur_y: f32, delta: f32, max_y: f32) -> f32 {
    let min_y = if max_y.is_finite() {
        -max_y.max(0.0)
    } else {
        f32::NEG_INFINITY
    };
    (cur_y + delta).clamp(min_y, 0.0)
}

pub(crate) fn sync_active_editor_scroll(top: Pixels, bottom: Pixels) -> Option<bool> {
    let (scroll, pad) = ACTIVE_EDITOR_SCROLL.with(|s| s.borrow().last().cloned())?;
    scroll_rect_into_view(&scroll, top, bottom, pad)
}

pub(crate) fn scroll_child_into_view(
    child: impl IntoElement,
    scroll: ScrollHandle,
    pad: f32,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .child(child)
        .on_children_prepainted(move |children, window, cx| {
            if let Some(&rb) = children.first()
                && scroll_rect_into_view(&scroll, rb.top(), rb.bottom(), pad) == Some(true)
            {
                window.defer(cx, |w, _| w.refresh());
            }
        })
}

pub(crate) fn apply_action_model_open(
    sink: &TriggerBounds,
    act: &ComposerAction,
    model_open: bool,
) {
    sink.sync_model_live_key(act);
    if crate::menus::model_picker::model_picker_p2::live::is_closing_model_action(
        act, model_open, sink,
    ) {
        sink.set_model_open(false);
    }
}

fn render_composer_inner(
    state: &ComposerState,
    input: Option<AnyElement>,
    anchors: ComposerAnchors,
    bounds_sink: Option<&TriggerBounds>,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    let model_open = state.open_menu == ComposerMenu::Model;
    let ordered_models = model_open.then(|| state.ordered_filtered_models());
    let ordered_slice = ordered_models.as_deref();
    let live_key =
        ordered_slice.map(|ord| Rc::new(RefCell::new(LiveKeyState::from_ordered(state, ord))));
    let _live_guard = enter_frame_live_key(live_key.as_ref());
    let handler: ActionHandler = match bounds_sink.cloned() {
        Some(sink) => {
            if let Some(live) = live_key.as_ref() {
                live.borrow().sync_sink(&sink);
            } else {
                sink.set_model_has_active(false);
            }
            sink.set_model_live_key(live_key);
            Rc::new(move |act, window, cx| {
                apply_action_model_open(&sink, &act, model_open);
                on_action(act, window, cx);
            })
        }
        None => match live_key {
            Some(live) => Rc::new(move |act, window, cx| {
                live.borrow_mut().sync_filter_action(&act, None);
                on_action(act, window, cx);
            }),
            None => Rc::new(on_action),
        },
    };
    let grown = bounds_sink.is_some_and(|b| b.grows(&state.text));
    let expanded = is_expanded(state) || grown;
    // portal-composer.css:826-839
    let border_color = if state.dragging {
        theme.focus_ring()
    } else if state.focused {
        theme.border_field()
    } else if theme.is_dark() {
        theme.border_hairline()
    } else {
        theme.border_control()
    };

    let has_header = has_context_header(state);
    let width_tier = bounds_sink.map_or(ComposerWidthTier::Wide, TriggerBounds::width_tier);
    let stacks_body = width_tier.stacks_body();
    let editor_scroll = bounds_sink.map(TriggerBounds::editor_scroll);
    let input = input.map(|element| (element, bounds_sink));
    let editor = render_editor(state, input, editor_scroll, expanded, theme, &handler);
    let editor = measure_editor(editor, state, bounds_sink, expanded);
    let attach = render_attach_slot(state, anchors.attach, bounds_sink, theme, &handler);
    let tools = render_tools_with_models(
        state,
        anchors,
        bounds_sink,
        width_tier,
        theme,
        &handler,
        ordered_slice,
    );

    let mut body = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        // portal-composer.css:311-315: <= 20rem (320px) sets --composer-surface-pad-x: 0.5rem.
        .when(width_tier.has_tight_pad(), |el| el.px(px(8.0)))
        .children(render_queued_line(state, theme))
        .when(!state.attachments.is_empty(), |el| {
            el.child(wrap_attachments_slot(&state.attachments, theme, &handler))
        });

    if let Some(talk) = &state.voice.talk {
        // `portal-composer.tsx:205`: the strip takes the place of the editor and its controls.
        body = body
            .children(render_live_words(&state.voice.words, theme))
            .child(render_talk_strip(talk, &state.voice, theme, &handler));
    } else if expanded {
        // portal-composer.css:906-952: DictationFeedback sits in `words` below `field`;
        // an empty field folds away while dictating/transcribing so the status leads.
        let transcribing = state.transcribing && !state.dragging;
        let dictating = (transcribing || state.voice_active) && !state.dragging;
        let words = dictating.then(|| render_live_words(&state.voice.words, theme));
        let words = words.flatten();
        let leads = transcribing || words.is_some();
        let hide_empty_field = leads && state.text.trim().is_empty();
        let controls_row = div()
            .flex_none()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(px(if stacks_body { 2.0 } else { 4.0 }))
            .child(attach)
            .when(!stacks_body, |el| el.child(div().flex_1().min_w(px(2.0))))
            .child(tools);
        let (field_pt, field_pb) =
            expanded_field_vertical_padding(state.text.is_empty() && !state.dragging);
        body = body
            .gap(px(2.0))
            .when(!hide_empty_field, |el| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pt(px(field_pt))
                        .px(px(6.0))
                        .pb(px(field_pb))
                        .child(editor),
                )
            })
            .children(words)
            .when(transcribing, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(6.0))
                        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                        .text_color(theme.text_secondary())
                        .child(spinner(14.0, theme.text_secondary()))
                        .child(strings::COMPOSER_TRANSCRIBING),
                )
            })
            .child(controls_row);
    } else if stacks_body {
        // portal-composer.css:1783-1795: <= 380px stacks `'q' / 'chips' / 'field' / 'add . tools'`
        // with `row-gap: 2px` and `column-gap: 2px` without enabling `[data-expanded]`, so the two
        // empty explicit `q` and `chips` tracks contribute 4px above the 36px `field`.
        body = body
            .gap(px(2.0))
            .child(div().w_full().min_w_0().pt(px(4.0)).child(editor))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(attach)
                    .child(tools),
            );
    } else {
        body = body.child(
            div()
                .flex_none()
                .flex()
                .items_end()
                .w_full()
                .min_w_0()
                .gap(px(4.0))
                .child(attach)
                .child(div().flex_1().min_w(px(96.0)).child(editor))
                .child(tools),
        );
    }

    if state.status_ui.restored {
        body = crate::restored_draft::wrap(body, theme, &handler);
    }
    let show_tray = has_status_stack_content(state);
    let show_grip = state.show_status_grip || show_tray;
    let inner = build_composer_surface_inner(state, body, has_header, theme, &handler)
        .id("composer-surface-inner")
        .capture_any_mouse_down(|ev, window, cx| {
            if ev.button == MouseButton::Right {
                wings_ui::field_menu::claim_right_click(ev.position, window, cx);
            }
        })
        .on_mouse_down(MouseButton::Right, open_context_menu(&handler))
        .on_click(on_click_action(&handler, ComposerAction::Focus));
    let drag_border = theme.focus_ring();
    let drop_handler = Rc::clone(&handler);
    let no_banner = state.pending_reply.is_none()
        && state.editing_message.is_none()
        && state.queue_ui.editing_id.is_none();
    let square_top = show_tray && no_banner;
    let surface = build_surface_frame(state, inner, border_color, square_top, theme)
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(drag_border))
        .on_drop::<ExternalPaths>(move |paths, window, cx| {
            let files = paths.paths().to_vec();
            if !files.is_empty() {
                drop_handler(ComposerAction::DropFiles(files), window, cx);
            }
        })
        .when_some(ordered_slice, |el, ordered| {
            let sink = bounds_sink.cloned();
            el.capture_key_down(model_menu_key_handler(state, ordered, &handler, sink))
        })
        .when(ordered_slice.is_none() && state.completion_open, |el| {
            el.capture_key_down(completion_popover::completion_key_handler(state, &handler))
        })
        .when_some(bounds_sink.cloned(), |el, sink| {
            el.on_children_prepainted(move |children, window, cx| {
                if let Some(first) = children.first() {
                    let content_w = design(first.size.width) - 2.0 * COMPOSER_SURFACE_PAD_PX;
                    if sink.record_container_width(content_w) {
                        // Defer past `DrawPhase::Prepaint` because GPUI 0.3.0 drops
                        // `Window::refresh()` while `invalidator.not_drawing()` is false.
                        window.defer(cx, |window, _| window.refresh());
                    }
                }
            })
        })
        .child(wings_ui::tour_marks::mark("composer"));
    let surface = edit_banner::wrap_composer_banner(surface, state, theme, &handler);
    let root = if show_grip {
        crate::steer_input::with_bounds(bounds_sink.cloned(), || {
            wrap_composer_with_status_stack(
                surface,
                COMPOSER_MAX_WIDTH_PX,
                state,
                border_color,
                theme,
                &handler,
            )
        })
    } else {
        surface
    };
    let root =
        completion_popover::wrap_with_completion_popover(root, state, theme, &handler, bounds_sink);
    let root = plugin_rows::wrap_with_top(root, &state.plugin_top, theme, &handler);
    let root = crate::approvals_chip::wrap(root, state, theme, &handler);
    let root = crate::approvals_chip::wrap_send_target(root, state, theme);
    wrap_with_connection_notice(root, state.connection_notice.as_ref(), theme, &handler)
        .group(COMPOSER_DOCK_GROUP)
}

#[cfg(test)]
pub(crate) fn build_composer_surface(
    state: &ComposerState,
    body: Div,
    border_color: Hsla,
    has_header: bool,
    square_top: bool,
    theme: &Theme,
) -> Div {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let inner = build_composer_surface_inner(state, body, has_header, theme, &handler);
    build_surface_frame(state, inner, border_color, square_top, theme)
}

fn build_surface_frame(
    state: &ComposerState,
    inner: impl IntoElement,
    border_color: Hsla,
    square_top: bool,
    theme: &Theme,
) -> Div {
    let card = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .min_h(px(COMPOSER_MIN_HEIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_COMPOSER))
        .when(square_top, |el| el.rounded_t(px(0.0)))
        .bg(theme.composer_fill())
        .border_1()
        .border_color(border_color)
        .when(!theme.is_dark(), |el| {
            el.shadow(vec![BoxShadow {
                color: theme.color(colors::PORTAL_RAW_SHADOW_4),
                offset: point(px(0.0), px(1.0)),
                blur_radius: css_shadow_blur(2.0),
                spread_radius: px(0.0),
                inset: false,
            }])
        })
        .overflow_hidden()
        .debug_selector(|| "portal-composer".to_owned())
        .child(inner)
        .child(render_composer_edge(state, theme));
    crate::voice_glow::wrap(card, &state.voice, theme)
}

/// Wraps the optional `CodingStatusRow` and `.portal-composer-body` inside the `7px`
/// `[data-slot='composer-surface']` inset above the `2px` bottom spectrum edge.
pub(crate) fn build_composer_surface_inner(
    state: &ComposerState,
    body: Div,
    has_header: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_w_0()
        .p(px(COMPOSER_SURFACE_PAD_PX))
        .when(has_header && has_context_header(state), |el| {
            el.child(render_context_header(state, theme, handler))
        })
        .child(apply_scrolled_up_fade(
            body.debug_selector(|| "composer-fade".to_owned()),
            state,
        ))
}

/// Remembers the width of the editor's single row, which decides when the draft outgrows it.
fn measure_editor(
    editor: impl IntoElement,
    state: &ComposerState,
    sink: Option<&TriggerBounds>,
    expanded: bool,
) -> Div {
    div().w_full().min_w_0().child(editor).when_some(
        sink.cloned().filter(|_| !expanded),
        |el, sink| {
            let text = state.text.clone();
            el.on_children_prepainted(move |children, window, cx| {
                let row = children.first();
                if row.is_some_and(|row| sink.record_row(&text, *row, window)) {
                    window.defer(cx, |window, _| window.refresh());
                }
            })
        },
    )
}

/// The next queued message, above the draft while the drawer that lists it is closed
/// (`portal-composer.tsx:229`, `portal-composer.css:976`).
fn render_queued_line(state: &ComposerState, theme: &Theme) -> Option<Div> {
    let next = state.queued_messages.first()?;
    (!state.status_drawer_open).then(|| {
        div()
            .debug_selector(|| "portal-composer-queued".to_owned())
            .flex()
            .items_center()
            .gap(px(8.0))
            .mx(px(2.0))
            .mb(px(6.0))
            .pt(px(6.0))
            .pr(px(8.0))
            .pb(px(6.0))
            .pl(px(10.0))
            .rounded(px(radius::PORTAL_RADIUS_COMPOSER))
            .bg(theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5))
            .text_color(theme.text_secondary())
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .child(
                div()
                    .flex_none()
                    .text_color(theme.text_tertiary())
                    .child(strings::COMPOSER_QUEUED_FOR_RUN),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(wings_ui::one_line(next.preview.clone())),
            )
    })
}

fn render_editor(
    state: &ComposerState,
    input: Option<(AnyElement, Option<&TriggerBounds>)>,
    editor_scroll: Option<ScrollHandle>,
    expanded: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> gpui::Stateful<Div> {
    let (min_h, pad_y, pad_x) = if expanded {
        (COMPOSER_EDITOR_EXPANDED_MIN_HEIGHT_PX, 4.0, 2.0)
    } else {
        // portal-composer.css:1048: the padding takes what the line leaves of the control row, so
        // one line fills it at every chat text size.
        let spare = COMPOSER_EDITOR_MIN_HEIGHT_PX - chat(line_height_px::PORTAL_TYPE_COMPOSER_LINE);
        (COMPOSER_EDITOR_MIN_HEIGHT_PX, spare / 2.0, 4.0)
    };
    let base = div().id("composer-editor").w_full().min_w_0().cursor_text();
    let base = base.min_h(px(min_h));
    let base = base.max_h(px(COMPOSER_EDITOR_MAX_HEIGHT_PX));
    let base = base.px(px(pad_x)).py(px(pad_y)).overflow_y_scroll();
    let base = base.text_size(chat_px(font_size::PORTAL_TYPE_COMPOSER_SIZE));
    let base = base.line_height(chat_px(line_height_px::PORTAL_TYPE_COMPOSER_LINE));
    let base = base.font_weight(Theme::weight_regular());
    let base = base.when_some(editor_scroll.as_ref(), |el, s| el.track_scroll(s));
    let base = base.debug_selector(|| "composer-rich-input".to_owned());
    let base = base.on_click(on_click_action(handler, ComposerAction::Focus));
    if state.dragging {
        return base
            .text_color(theme.text_brand())
            .child(strings::COMPOSER_DROP_FILES);
    }
    if let Some((live_input, bounds)) = input {
        let child = match editor_scroll {
            Some(scroll) => EditorScrollScope {
                scroll,
                pad_y,
                child: live_input,
            }
            .into_any_element(),
            None => live_input,
        };
        let child = wrap_editor_with_suggestion(child, state, theme, handler, bounds);
        return base.text_color(theme.text_primary()).child(child);
    }
    if state.text.is_empty() {
        let placeholder = state.effective_placeholder().to_owned();
        let child = wrap_static_placeholder(placeholder, state, theme, handler);
        return base
            .text_color(theme.composer_prompt_ink())
            .whitespace_nowrap()
            .overflow_x_hidden()
            .text_ellipsis()
            .child(child);
    }

    let lines = split_chip_lines(&state.text);
    let last_idx = lines.len().saturating_sub(1);
    let mut stack = div().flex().flex_col().w_full().min_w_0();
    for (idx, segments) in lines.into_iter().enumerate() {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .min_h(chat_px(line_height_px::PORTAL_TYPE_COMPOSER_LINE));
        for segment in segments {
            match segment {
                TextSegment::Plain(part) => {
                    row = row.child(
                        div()
                            .min_w_0()
                            .text_color(theme.text_primary())
                            .child(part.to_owned()),
                    );
                }
                TextSegment::Chip(token, tone) => {
                    let (fg, _) = chip_tone_colors(tone, theme);
                    row = row.child(crate::ref_display::render_static_chip(tone, token, fg));
                }
            }
        }
        stack = stack.child(crate::history_ghost::append_static_ghost(
            row,
            idx == last_idx,
            state,
            theme,
        ));
    }
    base.child(stack)
}

fn render_composer_edge(state: &ComposerState, theme: &Theme) -> Div {
    edge::render_composer_edge(state, theme)
}

/// Renders the 2px bottom spectrum edge for square-bottom room composers (`portal-composer.css:642`).
pub fn render_flat_composer_edge(focused: bool, theme: &Theme) -> Div {
    let state = ComposerState {
        focused,
        ..ComposerState::default()
    };
    edge::render_flat_composer_edge(state.edge_opacity(), theme)
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "edit_banner_tests.rs"]
mod edit_banner_tests;

#[cfg(test)]
#[path = "view_field_tests.rs"]
mod expanded_field_tests;
