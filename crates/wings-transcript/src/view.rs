//! Top-level Portal chat transcript view composing welcome state, windowed
//! messages, user bubbles, assistant markdown/cards, error banner, and the
//! single shared deferred link hover card.
#[path = "resize_column.rs"]
pub(crate) mod resize_column;
#[path = "session_load.rs"]
mod session_load;
use crate::cards::{
    ReasoningCardSpec, append_active_tool_card, append_approval_stack, append_inline_cards,
    assistant_column_gap, render_attachments_strip, render_error_banner, render_plugin_greeting,
    render_reasoning_card_with_handler, render_system_message, render_welcome_with_handler,
};
use crate::hover::{ChipBoundsMap, begin_render, conversation_fill, finish_render};
use crate::link_cards::{ChipRenderCtx, render_linear_card_ctx, render_pr_card_ctx};
use crate::markdown::render_blocks_for_message;
use crate::markdown_render::{BODY_LINE_HEIGHT_PX, render_user_text};
use crate::message_actions::{
    build_assistant_action_button, wrap_assistant_footer, wrap_user_reactions,
};
use crate::model::{
    ActionHandler, HoverAnchor, LinkHoverState, MessageRole, ReplyToAuthor, TranscriptAction,
    TranscriptMessage, TranscriptState,
};
use crate::scheduled_report_view::{delivered, render_delivery};
use crate::selection::{with_message_scope, with_reply_content, with_transcript_selection};
pub use crate::timeline::with_message_tops;
use crate::timeline::{mount_transcript_body, optional_top_sync};
pub use crate::timeline_data::MessageTops;
use crate::turn_layout::{
    BlockKind, BlockStack, assistant_pair_gap, ends_reply, folded_message, rows_behind,
};
use crate::turn_work::{DrawnMessage, WorkLine, render_turn_work_summary};
use crate::wait_tail::build_tail_wait_row;
use crate::widgets::{MessageBottoms, build_scroll_to_bottom_pill, optional_scroll_pill};
pub use crate::widgets::{
    SCROLL_TO_BOTTOM_HIDE_THRESHOLD_PX, SCROLL_TO_BOTTOM_SHOW_THRESHOLD_PX, ScrollPillState,
    resolve_scroll_pill_visible, scroll_pill_bottom_inset,
};
use crate::windowing::{Metrics, Viewport};
use crate::work_runs::runs_in;
#[cfg(test)]
use gpui::relative;
use gpui::{
    App, Div, ElementId, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
#[cfg(test)]
use std::collections::HashMap;
use std::rc::Rc;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::scale::{chat_px, px};
#[path = "turn_gap.rs"]
mod turn_gap;
pub(crate) use turn_gap::message_top_margin;
#[path = "attachment_thumb.rs"]
pub(crate) mod attachment_thumb;
pub use attachment_thumb::trim_thumbnails;
#[path = "display_text.rs"]
pub(crate) mod display_text;
#[path = "sticky_prompt.rs"]
pub(crate) mod sticky_prompt;
#[path = "wait_anim.rs"]
pub(crate) mod wait_anim;
use attachment_thumb::render_attachments_strip_with_images;
pub(crate) use sticky_prompt::is_chip_only_turn;
use sticky_prompt::{
    ClampedBodyFade, ColumnChildMeta, StickySamples, StickyUserEntry, UserRowHeightCell,
    attach_transcript_trackers, optional_sticky_prompt, render_user_tracked,
    user_bubble_surface_fill,
};
use wait_anim::{
    build_wait_row, is_reasoning_streaming, message_shows_inline_wait_row,
    should_show_tail_wait_row,
};

/// Maximum readable width of the centered transcript column (`60rem` / `960px`, `stage.css`).
pub const TRANSCRIPT_MAX_WIDTH: f32 = spacing::PORTAL_COLUMN_CONVERSATION;
/// Maximum pixel width of a right-aligned user bubble at full column width (`60%` of `960px`).
pub const USER_BUBBLE_MAX_WIDTH: f32 = 576.0;
/// Minimum narrow-pane max-width floor for a user bubble (`23.75rem` / `380px`,
/// `thread/redesign.css:657`: `min(100%, max(23.75rem, 60%))`).
pub const USER_BUBBLE_MIN_MAX_WIDTH: f32 = 380.0;
/// Horizontal padding inside the user bubble's 1px border (`calc(0.625rem - 1px)` / `9px`,
/// `thread/redesign.css:706`).
pub const USER_BUBBLE_PADDING_X: f32 = 9.0;
/// Vertical padding inside the user bubble's 1px border (`calc(0.375rem - 1px)` / `5px`,
/// `thread/redesign.css:706`).
pub const USER_BUBBLE_PADDING_Y: f32 = 5.0;
/// Vertical gap between direct children inside the user bubble (`gap-1.5` / `6px`,
/// `thread/user-message.tsx:85`).
pub const USER_BUBBLE_GAP: f32 = 6.0;
/// Line height inside the user bubble (`14px * 1.6 = 22.4px`, `thread/redesign.css:7, 587, 713`).
pub const USER_BUBBLE_LINE_HEIGHT: f32 = BODY_LINE_HEIGHT_PX;
/// Minimum body height inside the user bubble (`min-h-[1.25rem]` / `20px`,
/// `thread/user-message.tsx:685`).
pub const USER_BUBBLE_BODY_MIN_HEIGHT: f32 = 20.0;
/// Pinned user bubble 4-line clamp height (`calc(4 * 1.6 * 14px + 0.15rem)` / `92px`,
/// `styles.css:2048` + `thread/redesign.css:587`; plus 12px border+padding = `104px`).
pub const USER_BUBBLE_CLAMP_MAX_HEIGHT: f32 = 4.0 * USER_BUBBLE_LINE_HEIGHT + 2.4;

/// Renders the Portal transcript view without external block-windowing metrics.
pub fn render_transcript(
    state: &TranscriptState,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_transcript_with_scroll(state, None, theme, on_action)
}
/// Renders the Portal transcript; wraps in a tracked scroll view when `scroll` is `Some`.
pub fn render_transcript_with_scroll(
    state: &TranscriptState,
    scroll: Option<&ScrollHandle>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_transcript_inner(state, None, None, scroll, None, theme, on_action)
}
/// Renders the Portal transcript while recording link-chip bounds into `bounds_sink`.
pub fn render_transcript_with_bounds(
    state: &TranscriptState,
    bounds_sink: Option<&ChipBoundsMap>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_transcript_inner(state, None, bounds_sink, None, None, theme, on_action)
}
/// Renders the host-scrolled Portal transcript with shared chip bounds and scroll-pill state.
pub fn render_transcript_with_pill(
    state: &TranscriptState,
    bounds_sink: Option<&ChipBoundsMap>,
    pill_state: Option<&ScrollPillState>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_transcript_inner(state, None, bounds_sink, None, pill_state, theme, on_action)
}
/// Renders the host-scrolled Portal transcript with windowing, chip bounds, and scroll-pill state.
pub fn render_transcript_with_pill_windowed(
    state: &TranscriptState,
    viewport: Option<Viewport>,
    metrics: Option<&mut Metrics>,
    bounds: Option<&ChipBoundsMap>,
    pill: Option<&ScrollPillState>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let win = viewport.zip(metrics);
    render_transcript_inner(state, win, bounds, None, pill, theme, on_action)
}
/// Renders the Portal transcript with [`crate::windowing::Metrics`] windowing when supplied.
pub fn render_transcript_windowed(
    state: &TranscriptState,
    viewport: Option<Viewport>,
    metrics: Option<&mut Metrics>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let windowed = viewport.zip(metrics);
    render_transcript_inner(state, windowed, None, None, None, theme, on_action)
}
fn flex_col() -> Div {
    div().flex().flex_col().w_full().min_w_0()
}
pub(crate) fn wrap_transcript_scroll(
    column: impl IntoElement,
    handle: &ScrollHandle,
) -> Stateful<Div> {
    div()
        .id("portal-transcript-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(handle)
        .child(column)
}
/// Returns `true` when `msg` mounts `aui_msg-actions` (`render_assistant_hover_actions`).
pub(crate) fn assistant_shows_hover_actions(msg: &TranscriptMessage) -> bool {
    msg.role == MessageRole::Assistant
        && !msg.streaming
        && !msg.id.is_empty()
        && msg.error_card.is_none()
        && !msg.content.trim().is_empty()
}

/// Per-message scroll-pill weights matching Desktop's hydrated message folding
/// (`28e866ada7` `lib/chat-messages/hydration.ts:713-754,898-944`, `use-messages-below.ts:8,51`).
pub(crate) fn message_below_weights(msgs: &[TranscriptMessage]) -> Vec<usize> {
    let mut weights = vec![0; msgs.len()];
    let (mut active, mut pending): (Option<(usize, bool)>, Option<usize>) = (None, None);
    let flush = |a: &mut Option<(usize, bool)>, p: &mut Option<usize>, w: &mut [usize]| {
        if let Some(pi) = p.take() {
            if let Some((ai, has_t)) = a {
                (*ai, *has_t) = (pi, true);
            } else {
                w[pi] = 1;
            }
        }
        if let Some((ai, _)) = a.take() {
            w[ai] = 1;
        }
    };
    for (i, m) in msgs.iter().enumerate() {
        if m.role != MessageRole::Assistant {
            flush(&mut active, &mut pending, &mut weights);
            weights[i] = 1;
            continue;
        }
        let has_t = !m.tool_calls.is_empty();
        let has_r = m
            .reasoning_summary
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_o = !m.content.trim().is_empty()
            || has_r
            || !m.attachments.is_empty()
            || m.approval.is_some()
            || m.clarify.is_some()
            || m.error_card.is_some()
            || !m.connections.is_empty();
        if has_t && !has_o {
            pending = Some(i);
            continue;
        }
        let had_p = pending.take().is_some();
        if let Some((ai, at)) = active.as_mut()
            && (*at || has_t || had_p)
        {
            (*ai, *at) = (i, true);
        } else {
            if let Some((ai, _)) = active.take() {
                weights[ai] = 1;
            }
            active = Some((i, has_t || had_p));
        }
    }
    flush(&mut active, &mut pending, &mut weights);
    weights
}

/// Bottom padding pairing with the composer dock's `16px` top pad (`redesign.css:494-506`).
pub(crate) fn transcript_bottom_padding(msgs: &[TranscriptMessage]) -> f32 {
    let Some(last) = msgs.last() else { return 0.0 };
    let gap = spacing::PORTAL_CONVERSATION_TURN_GAP;
    let tail = if assistant_shows_hover_actions(last) {
        gap
    } else {
        gap - spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE
    };
    spacing::PORTAL_SPACE_TIGHT + tail
}

fn render_transcript_inner(
    state: &TranscriptState,
    windowed: Option<(Viewport, &mut Metrics)>,
    bounds_sink: Option<&ChipBoundsMap>,
    scroll: Option<&ScrollHandle>,
    pill_state: Option<&ScrollPillState>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    let local_sink = begin_render(bounds_sink);
    let hover_sink = bounds_sink.or(local_sink.as_ref());

    let layout = resize_column::ReadingColumn::new(state, *theme);
    let mut column = flex_col()
        .when_some(layout.maximum, |e, w| e.max_w(w))
        .mx_auto()
        .px(layout.inset)
        // thread/redesign.css:39: `padding-top: 0px`; 1px pin offset sits in `StickyPromptOverlay`.
        .pt(px(0.0))
        .pb(px(transcript_bottom_padding(&state.messages)))
        .when(state.messages.is_empty(), |e| {
            e.flex_1().min_h_full().justify_center()
        });

    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    let (plans, msg_weights) = (&facts.plans, &facts.below);
    let mut child_metas: Vec<ColumnChildMeta> = Vec::new();
    let mut sticky_entries: Vec<StickyUserEntry> = Vec::new();
    let mut push_entry = |mut col: Div, metas: &mut Vec<ColumnChildMeta>, idx: usize| -> Div {
        let plan = plans[idx];
        let behind: usize = rows_behind(plans, idx).map(|i| msg_weights[i]).sum();
        if let Some((s, mt)) = plan.summary {
            metas.push(ColumnChildMeta::plain(if plan.inside { 0 } else { behind }));
            let line = WorkLine::new(&s, &state.messages);
            let row =
                render_turn_work_summary(&line, theme, &handler).when(mt > 0.0, |el| el.mt(px(mt)));
            col = col.child(crate::windowing::probe_row(idx, row));
        }
        if !plan.shown {
            return col;
        }
        let mt = plan.top;
        let msg = &state.messages[idx];
        let kept = plan.partial.then(|| {
            let (kept, runs) = folded_message(msg, idx, runs_in(&facts.runs, idx));
            let line = |(at, run): (usize, &_)| (at, WorkLine::new(run, &state.messages));
            (kept, runs.into_iter().map(line).collect::<Vec<_>>())
        });
        let drawn = kept
            .as_ref()
            .map_or(DrawnMessage::from(msg), |(msg, lines)| DrawnMessage {
                msg,
                lines,
            });
        let (el, sticky_entry) = crate::find::marks::with_find_message(idx, &msg.id, || {
            render_message_tracked(
                idx,
                drawn,
                state,
                theme,
                &handler,
                hover_sink,
                &mut sticky_entries,
            )
        });
        let el = crate::find::highlight_row(el, idx, &state.find, theme);
        let el = crate::fork_mark::around(msg, el, theme, &handler);
        metas.push(ColumnChildMeta {
            weight: msg_weights[idx] + if plan.inside { behind } else { 0 },
            sticky_entry,
        });
        let el = el.when(mt > 0.0, |el| el.mt(px(mt)));
        col.child(crate::windowing::probe_row(idx, el))
    };
    let mut scroll_pill_count: Option<usize> = None;
    let mut measured_bottoms: Option<MessageBottoms> = None;
    let sel_bg = theme.token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
    let (msgs, sel) = (&state.messages, &state.selection);
    let win = (!msgs.is_empty())
        .then_some(windowed)
        .flatten()
        .map(|(vp, m)| {
            let base = m.window(0, msgs.len(), vp);
            crate::windowing::planned_window(msgs.len()).unwrap_or(base)
        });
    let (vis, unm) = win.as_ref().map_or((0..msgs.len(), 0..0), |w| {
        (w.visible.clone(), w.unmeasured.clone())
    });
    sel.sync_window(msgs, vis, unm);
    let _media = crate::markdown_render::media::enter_attachment_index(state);
    let (mut column, is_empty_welcome) =
        crate::find::marks::with_find_open(sel, state.find.open, || {
            with_transcript_selection(sel, sel_bg, || {
                let spacer = |h: gpui::Pixels| div().flex_none().h(h);
                let empty_meta = || ColumnChildMeta::plain(0);
                let is_empty_welcome = msgs.is_empty()
                    && !state.session_loading
                    && !state.has_session
                    && state.active_tool_card.is_none();
                if is_empty_welcome && !state.hide_welcome {
                    column = column.child(render_welcome_with_handler(
                        &state.agent_name,
                        &state.starter_prompts,
                        theme,
                        &handler,
                    ));
                } else if let Some(mark) = (state.plugin_empty.as_ref())
                    .filter(|_| msgs.is_empty() && state.has_session && !state.session_loading)
                {
                    column = column.child(render_plugin_greeting(mark, theme));
                } else if msgs.is_empty() {
                    if let Some(el) =
                        session_load::render_empty_session_state(state, theme, &handler)
                    {
                        column = column.child(el);
                    }
                } else if let Some(win) = win {
                    let count = msgs.len();
                    let below = if win.unmeasured.is_empty() {
                        count.saturating_sub(win.visible.end)
                    } else {
                        measured_bottoms = Some(MessageBottoms::default());
                        count
                    };
                    scroll_pill_count = (below > 0).then_some(below);
                    if win.leading > px(0.0) {
                        child_metas.push(empty_meta());
                        column = column.child(spacer(win.leading));
                    }
                    for idx in win.visible {
                        column = push_entry(column, &mut child_metas, idx);
                    }
                    if win.trailing > px(0.0) {
                        child_metas.push(empty_meta());
                        column = column.child(spacer(win.trailing));
                    }
                    for idx in win.unmeasured {
                        column = push_entry(column, &mut child_metas, idx);
                    }
                } else {
                    for idx in 0..msgs.len() {
                        column = push_entry(column, &mut child_metas, idx);
                    }
                    // 28e866ada7 `use-thread-bottom-follow.ts:55-76`: no message-count gate;
                    // `FloatingScrollPill` enforces the 48px show / 16px hide overflow hysteresis.
                    scroll_pill_count = Some(msg_weights.iter().sum());
                    measured_bottoms = Some(MessageBottoms::default());
                }
                (column, is_empty_welcome)
            })
        });
    if should_show_tail_wait_row(state) {
        child_metas.push(ColumnChildMeta::plain(0));
        column = column.child(build_tail_wait_row(state, theme));
    }
    let sticky_samples = (!sticky_entries.is_empty()).then(StickySamples::default);
    column = attach_transcript_trackers(
        column,
        child_metas,
        measured_bottoms.as_ref(),
        sticky_samples.as_ref(),
        layout,
    );
    // The host viewport includes the outer gutter; the inset lies inside the column cap.
    let mut root = flex_col()
        .when(scroll.is_none(), |el| el.min_h_full())
        .when(scroll.is_some(), |el| el.flex_1().min_h_0())
        .px(layout.gutter)
        .bg(if is_empty_welcome {
            theme.transparent()
        } else {
            theme.stage_fill()
        })
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .debug_selector(|| "portal-transcript".to_owned());

    if let Some(error_text) = state.error_banner.as_ref().filter(|s| !s.trim().is_empty()) {
        root = root.child(render_error_banner(error_text, TRANSCRIPT_MAX_WIDTH, theme));
    }

    let tops = optional_top_sync(&sticky_entries, sticky_samples.as_ref());
    let (sc, h, cnt, bot) = (
        scroll.is_some(),
        &handler,
        scroll_pill_count,
        measured_bottoms,
    );
    let sticky = optional_sticky_prompt(sticky_entries, sticky_samples, sc, theme, h);
    let pill = optional_scroll_pill(cnt, bot, sc, pill_state, theme, h);
    root = mount_transcript_body(root, column, scroll, (sticky, pill, tops), state, theme, h);
    root = append_active_tool_card(root, state, TRANSCRIPT_MAX_WIDTH, theme, h);

    let ctx = ChipRenderCtx::new(theme, &handler, hover_sink);
    let anchor_of = |b: Option<gpui::Bounds<gpui::Pixels>>| match state.hover_anchor {
        HoverAnchor::InPlace => b.map_or(HoverAnchor::InPlace, HoverAnchor::Bounds),
        explicit => explicit,
    };
    match &state.active_hover {
        LinkHoverState::None => {}
        LinkHoverState::GitHubPr(r, pv) => {
            if let Some(res) = pv.as_ref().or_else(|| state.lookup_pr_preview(r)) {
                let a = anchor_of(hover_sink.and_then(|s| s.get_pr(r)));
                root = root.child(render_pr_card_ctx(r, Some(res), false, a, ctx));
            }
        }
        LinkHoverState::LinearIssue(r, pv) => {
            if let Some(res) = pv.as_ref().or_else(|| state.lookup_linear_preview(r)) {
                let a = anchor_of(hover_sink.and_then(|s| s.get_linear(r)));
                root = root.child(render_linear_card_ctx(r, Some(res), false, a, ctx));
            }
        }
    }
    finish_render(bounds_sink, state.active_hover != LinkHoverState::None);

    root
}

/// Renders a standalone `Scroll to bottom` button emitting [`TranscriptAction::ScrollToBottom`].
pub fn render_scroll_to_bottom(
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    div().child(build_scroll_to_bottom_pill(None, theme, &handler))
}

fn render_message_tracked<'a>(
    idx: usize,
    drawn: impl Into<DrawnMessage<'a>>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
    sticky_entries: &mut Vec<StickyUserEntry>,
) -> (Div, Option<(usize, Option<UserRowHeightCell>)>) {
    wings_ui::work::count(|w| w.rows_built += 1);
    let drawn = drawn.into();
    let msg = drawn.msg;
    let prefix = format!("msg-{idx}-{}", msg.id);
    if let Some(report) = delivered(msg) {
        let row = render_delivery(&prefix, &report, msg, state, theme, handler);
        return (row, None);
    }
    match msg.role {
        MessageRole::User => {
            let can_reply = !msg.streaming && !msg.id.is_empty() && msg.error_card.is_none();
            let (el, tracked) =
                with_message_scope(idx, &msg.id, ReplyToAuthor::User, can_reply, false, || {
                    render_user_tracked(
                        &prefix,
                        msg,
                        &state.attachment_images,
                        theme,
                        handler,
                        sticky_entries,
                    )
                });
            let el = wrap_user_reactions(&prefix, msg, el, &state.selection, theme, handler);
            let clock = msg.clock.as_deref();
            (crate::clock::below(clock, true, theme, el), tracked)
        }
        MessageRole::System => {
            let el = render_system_message(&prefix, msg, state, theme, handler);
            let clock = msg.clock.as_deref();
            (crate::clock::below(clock, false, theme, el), None)
        }
        MessageRole::Assistant => (
            render_assistant_message(idx, &prefix, drawn, state, theme, handler, bounds_sink),
            None,
        ),
    }
}

pub(crate) fn build_user_body_clamp(
    text: &str,
    whole: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let body = || with_reply_content(true, || render_user_text(text, theme, handler));
    if whole {
        return div().w_full().min_w_0().child(body());
    }
    // styles.css:2057-2066: four lines (`92px`) with a 55%..100% bottom fade over the bubble's fill.
    let fade_surface = theme.fade_over(user_bubble_surface_fill(theme));
    div()
        .w_full()
        .min_w_0()
        .min_h(px(USER_BUBBLE_BODY_MIN_HEIGHT))
        .max_h(chat_px(USER_BUBBLE_CLAMP_MAX_HEIGHT))
        .overflow_hidden()
        .child(ClampedBodyFade::new(body(), fade_surface))
}

/// The bubble's box, without its content.
pub(crate) fn editor_bubble(theme: &Theme) -> Div {
    // thread/redesign.css:655-718, thread/user-message.tsx:85, 674-698.
    div()
        .flex()
        .flex_col()
        .gap(px(USER_BUBBLE_GAP))
        .max_w_full()
        .min_w_0()
        .px(px(USER_BUBBLE_PADDING_X))
        .py(px(USER_BUBBLE_PADDING_Y))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.bubble_fill(conversation_fill(theme)))
        .border_1()
        .border_color(theme.transparent())
        .text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(chat_px(USER_BUBBLE_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
}

pub(crate) fn build_user_bubble(
    prefix: &str,
    msg: &TranscriptMessage,
    has_body: bool,
    chip_only_turn: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let hover_border = theme.border_strong();
    let mut bubble = editor_bubble(theme)
        .hover(move |s| s.border_color(hover_border))
        .debug_selector(|| "transcript-user-message".to_owned())
        .when(has_body, |el| {
            el.child(crate::selection::with_sticky_user_scope(
                prefix,
                msg,
                || build_user_body_clamp(msg.content.trim(), msg.facts.whole, theme, handler),
            ))
        })
        .when(chip_only_turn, |el| {
            el.child(
                render_attachments_strip(prefix, &msg.attachments, theme, handler)
                    .min_h(px(USER_BUBBLE_BODY_MIN_HEIGHT))
                    .gap(px(4.0)),
            )
        });
    // Preserve `-> Div` for `sticky_prompt` while persisting GPUI hover state.
    bubble.interactivity().element_id = Some(ElementId::Name(SharedString::from(format!(
        "user-bubble-{prefix}"
    ))));
    // A click opens the prompt whole, in the editor (`user-message.tsx:839`).
    if has_body && !msg.id.is_empty() && !msg.streaming {
        let open = TranscriptAction::OpenPrompt(msg.id.clone());
        let click = crate::model::on_click_action(handler, open);
        bubble.interactivity().on_click(click);
        bubble = bubble.cursor_pointer();
    }
    bubble
}

#[cfg(test)]
fn render_user_message(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (imgs, mut sticky) = (HashMap::new(), Vec::new());
    render_user_tracked(prefix, msg, &imgs, theme, handler, &mut sticky).0
}

/// Render order for sections inside a single assistant message.
///
/// Prose blocks precede `tool_calls` because an assistant message's own text is emitted
/// before its tool invocations (`519585b` `transcript-tool-row-expanded` and
/// `live_project_rows.rs:63-68`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssistantBodySection {
    Reasoning,
    Prose,
    Attachments,
    ToolCalls,
}

pub(crate) fn assistant_body_sections(
    msg: &TranscriptMessage,
    has_blocks: bool,
) -> Vec<AssistantBodySection> {
    let mut sections = Vec::with_capacity(4);
    if msg
        .reasoning_summary
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        sections.push(AssistantBodySection::Reasoning);
    }
    if has_blocks {
        sections.push(AssistantBodySection::Prose);
    }
    if !msg.attachments.is_empty() {
        sections.push(AssistantBodySection::Attachments);
    }
    if !msg.tool_calls.is_empty() {
        sections.push(AssistantBodySection::ToolCalls);
    }
    sections
}

fn render_assistant_message(
    idx: usize,
    prefix: &str,
    drawn: DrawnMessage<'_>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let msg = drawn.msg;
    let blocks = if msg.error_card.is_some() {
        Default::default()
    } else {
        crate::growing::parse(&msg.content, msg.streaming)
    };
    let reasoning_live = is_reasoning_streaming(idx, msg, state, !blocks.is_empty());
    // store/display-timestamps.ts:15 & 519585b 1:1 thread: timestamps default off and
    // 1:1 assistant replies render no model-label header above the turn body.
    let has_header = msg
        .branch_label
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let reserve_footer = assistant_shows_hover_actions(msg);
    let show_hover_actions = reserve_footer && ends_reply(&state.messages, idx);
    let scope = if msg.id.is_empty() {
        prefix
    } else {
        msg.id.as_str()
    };
    let mut col = flex_col()
        .gap(px(assistant_column_gap(msg, !blocks.is_empty())))
        .when(!show_hover_actions, |el| {
            el.debug_selector(|| "transcript-assistant-message".to_owned())
        });

    if has_header {
        let br = msg.branch_label.as_ref().filter(|s| !s.trim().is_empty());
        let row = div().flex().items_center().min_w_0().gap(px(8.0));
        let row = row
            .text_size(chat_px(font_size::PORTAL_TYPE_KEYCAP_SIZE))
            .text_color(theme.text_tertiary())
            .when_some(br, |r, b| {
                r.child(badge(
                    b.clone(),
                    BadgeTone::Neutral,
                    BadgeStyle::Outline,
                    theme,
                ))
            });
        col = col.child(row);
    }

    let (t, h) = (theme, handler);
    let mut body = BlockStack::new();
    for section in assistant_body_sections(msg, !blocks.is_empty()) {
        match section {
            AssistantBodySection::Reasoning => {
                if let Some(s) = msg
                    .reasoning_summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    let exp = state.is_reasoning_expanded(msg, reasoning_live);
                    let mut spec = ReasoningCardSpec::new(scope, s, exp, reasoning_live);
                    spec.duration_ms = msg.reasoning_ms;
                    let row = render_reasoning_card_with_handler(&spec, state, t, h);
                    let clock = msg.clock.as_deref().filter(|_| blocks.is_empty());
                    body.push(BlockKind::Activity, crate::clock::trailing(clock, t, row));
                }
            }
            AssistantBodySection::Prose => {
                let can_reply = !msg.streaming && !msg.id.is_empty() && msg.error_card.is_none();
                let draw =
                    || render_blocks_for_message(&blocks, prefix, scope, state, t, h, bounds_sink);
                let (id, role, bs) = (&msg.id, ReplyToAuthor::Assistant, msg.streaming);
                let inner =
                    || crate::link_visibility::with_message_prose(idx, &msg.content, bs, draw);
                let prose = with_message_scope(idx, id, role, can_reply, true, inner);
                let prose = div().w_full().min_w_0().child(prose);
                body.push(
                    BlockKind::Content,
                    crate::clock::above(msg.clock.as_deref(), t, prose),
                );
            }
            AssistantBodySection::Attachments => {
                let (atts, imgs) = (&msg.attachments, &state.attachment_images);
                let strip = render_attachments_strip_with_images(prefix, atts, imgs, t, h);
                body.push(BlockKind::Content, strip);
            }
            AssistantBodySection::ToolCalls => {}
        }
    }
    drawn.push_calls(idx, &mut body, state, t, h);

    col = col.children(body.finish());

    let pw = state.effective_provider_wait();
    let has_wait = pw.is_some();
    // The row below the last message says it, or it is too soon for any row to.
    let tail_wait = state.wait.settling || should_show_tail_wait_row(state);
    if msg.streaming || (reasoning_live && has_wait) {
        let ok = message_shows_inline_wait_row(msg, reasoning_live && !has_wait);
        if ok && !tail_wait && (blocks.is_empty() || has_wait) {
            col = col.child(build_wait_row(theme, &state.wait, pw));
        }
    }

    col = append_inline_cards(col, idx, scope, msg, state, t, h);

    if !msg.streaming && !msg.id.is_empty() && msg.branch_label.is_some() {
        let branch_id = ElementId::Name(SharedString::from(format!("{prefix}-branch")));
        col = col.child(div().flex().items_center().pt(px(2.0)).child(
            build_assistant_action_button(
                branch_id,
                Icon::GitBranch,
                strings::ASSISTANT_THREAD_BRANCH_NEW_CHAT,
                TranscriptAction::BranchFrom(msg.id.clone()),
                theme,
                handler,
            ),
        ));
    }

    let row = wrap_assistant_footer(prefix, msg, col, show_hover_actions, theme, handler);
    let row = append_approval_stack(row, idx, msg, reserve_footer, state, t, h);
    crate::chat_cards::append_files(row, scope, msg, show_hover_actions, state, theme, handler)
}
/// Streaming wait row shown before prose arrives (`thread/redesign.css:1560-1626`).
#[cfg(test)]
pub(crate) fn render_wait_row(theme: &Theme) -> Div {
    build_wait_row(theme, &crate::wait_status::WaitRowModel::default(), None)
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
