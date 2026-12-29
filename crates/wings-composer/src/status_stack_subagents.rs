//! Collapsible subagents section and inline detail panel (`status-subagent-detail`)
//! rendered inside the above-composer status stack tray, matching Hermes Desktop
//! `6ecdb1f5` `status-stack/{subagent-section,subagent-controls,subagent-transcript}.tsx`.

use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use wings_ui::scale::px;

use gpui::{
    Div, FontFeatures, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_tokens::generated::{colors, font_size as fs, line_height_px as lh};
use wings_ui::icon::dot;
use wings_ui::theme::FONT_MONO;
use wings_ui::{Theme, cut_line};

use self::detail::{build_live_subagent_detail_row, build_steer_button, build_stop_button};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};
#[cfg(test)]
use crate::status_stack::SCROLL_MAX_H;
use crate::status_stack::{
    CODING_ROW_ICON_SLOT_PX, ROW_ICON_PX, ROW_MIN_H, SECTION_BODY_PB_PX, SectionSpec, block_scroll,
    col, render_section, row_flex,
};
use crate::status_stack_subagents_model::{
    RowLines, SUBAGENT_ROW_GROUP, SeedRow, SubagentAction, SubagentStackState, feedback_copy,
    format_elapsed_ms, live_elapsed, seed_rows, subagents_count_label,
};
#[cfg(test)]
pub(crate) use crate::steer_input::build_steer_input_box;

/// The row list's share of the tray while no detail panel is open: `max-h-[25vh]` inside
/// `max-h-[40vh]`.
const SUBAGENT_LIST_TRAY_SHARE: f32 = 25.0 / 40.0;
/// The same height at an `800px` viewport.
#[cfg(test)]
pub(crate) const SUBAGENT_SCROLL_MAX_H_PX: f32 = 200.0;
/// Desired scroll budget for `LiveSubagentDetailRow` + `SubagentTranscript` when a
/// viewport-sized (`max-h-[40vh]`) tray grants extra vertical room.
pub(crate) const SUBAGENT_DETAIL_SCROLL_WANT_PX: f32 = 360.0;
/// Maximum height of the scrollable subagent row list while inline detail is open
/// so 3+ rows remain reachable without pushing controls or headers off-screen.
pub(crate) const SUBAGENT_LIST_WITH_DETAIL_MAX_H_PX: f32 = 112.0;
/// Minimum vertical budget reserved for the scrolling detail viewport when open.
pub(crate) const SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX: f32 = 48.0;
/// Single subagent row height (`py(4) * 2 + 2 * PORTAL_BREADCRUMB_LINE`).
pub(crate) const SUBAGENT_ROW_HEIGHT_PX: f32 = 8.0 + lh::PORTAL_BREADCRUMB_LINE * 2.0;
const SUBAGENT_ROW_SLOP_PX: f32 = 2.0;
/// Leading action-column width matching `--status-action-width: 0.75rem` (`status-stack.css:5`).
pub(crate) const SUBAGENT_ACTION_COL_PX: f32 = 12.0;
/// Column gap matching `--status-gap: 0.375rem` (`status-stack.css:7`).
pub(crate) const SUBAGENT_ROW_GAP_PX: f32 = 6.0;
/// Left padding inside the `4px`-padded section body matching `--status-inset: 12px`.
pub(crate) const SUBAGENT_ROW_PL_PX: f32 = 8.0;
const SUBAGENT_ROW_PR_PX: f32 = 6.0;
const SUBAGENT_DETAIL_PAD_Y_PX: f32 = 8.0;
/// Bottom padding below `SubagentControls` (`pb-3`, `subagent-controls.tsx:57`).
pub(crate) const SUBAGENT_CONTROLS_PB_PX: f32 = 12.0;
/// Minimum height of the inline steer input matching Desktop's default `Input` (`~29px`).
pub(crate) const SUBAGENT_STEER_INPUT_MIN_H_PX: f32 = 29.0;
/// Height of the pinned controls header (top padding + control row + bottom padding).
pub(crate) const SUBAGENT_CONTROLS_BASE_H_PX: f32 =
    SUBAGENT_DETAIL_PAD_Y_PX + SUBAGENT_CONTROLS_PB_PX + SUBAGENT_STEER_INPUT_MIN_H_PX;
/// Extra height added to the pinned controls header when inline feedback is shown.
pub(crate) const SUBAGENT_FEEDBACK_H_PX: f32 = 4.0 + lh::PORTAL_BREADCRUMB_LINE;
/// Default subagent section body budget when rendered as the sole tray section.
#[cfg(test)]
pub(crate) const SUBAGENT_DEFAULT_BODY_MAX_H_PX: f32 = SCROLL_MAX_H - ROW_MIN_H;
/// Left indent of `status-subagent-detail` aligning beneath the row label column.
pub(crate) const SUBAGENT_DETAIL_PL_PX: f32 = 50.0;
/// Size of the inline purple header spinner rendered beside the section label.
pub(crate) const SUBAGENT_HEADER_SPINNER_PX: f32 = 12.0;
const QUEUED_DOT_PX: f32 = 8.0;
/// Widest a branch gets beside the time (`max-w-32`).
const SUBAGENT_BRANCH_MAX_W_PX: f32 = 128.0;
/// `text-[0.65rem]`.
const BRANCH_SIZE_PX: f32 = 10.4;
/// Gap between the branch and the time (`gap-0.5`).
const BRANCH_GAP_PX: f32 = 2.0;
/// Disabled control opacity matching Portal `--portal-opacity-disabled: 0.4`.
pub(crate) const DISABLED_CONTROL_OPACITY: f32 = 0.40;
pub(crate) const STEER_INPUT_ELEMENT_ID: &str = "composer-subagent-steer-input";
pub(crate) const STEER_INPUT_BOX_ID: &str = "composer-subagent-steer-input-box";

/// Vertical budget partition for an expanded subagents section body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubagentBodyLayout {
    pub(crate) list_max_h: f32,
    pub(crate) transcript_max_h: f32,
    pub(crate) detail_max_h: f32,
}

fn active_detail(sub: &SubagentStackState) -> Option<&SubagentProgress> {
    sub.has_runtime.then(|| sub.selected_live()).flatten()
}

pub(crate) fn subagent_controls_height(sub: &SubagentStackState, detail_id: &str) -> f32 {
    let has_feedback = sub
        .feedback
        .get(detail_id)
        .and_then(feedback_copy)
        .is_some();
    SUBAGENT_CONTROLS_BASE_H_PX
        + if has_feedback {
            SUBAGENT_FEEDBACK_H_PX
        } else {
            0.0
        }
}

/// Desired total height (including bottom padding) of the expanded subagents body.
pub(crate) fn subagent_body_want(sub: &SubagentStackState, tray_max_h: f32) -> f32 {
    let count = sub.count();
    if count == 0 {
        return 0.0;
    }
    let natural_list = count as f32 * SUBAGENT_ROW_HEIGHT_PX + SUBAGENT_ROW_SLOP_PX;
    if let Some(detail) = active_detail(sub) {
        let list = natural_list.min(SUBAGENT_LIST_WITH_DETAIL_MAX_H_PX);
        let detail_h = subagent_controls_height(sub, &detail.id) + SUBAGENT_DETAIL_SCROLL_WANT_PX;
        SECTION_BODY_PB_PX + list + detail_h
    } else {
        SECTION_BODY_PB_PX + natural_list.min(tray_max_h * SUBAGENT_LIST_TRAY_SHARE)
    }
}

/// Minimum usable height (including bottom padding) of the expanded subagents body
/// so one row (plus pinned controls, feedback, and minimum transcript when inline
/// detail is open) stays unclipped even when the tray overflows.
pub(crate) fn subagent_body_min(sub: &SubagentStackState) -> f32 {
    if sub.count() == 0 {
        return 0.0;
    }
    if let Some(detail) = active_detail(sub) {
        SECTION_BODY_PB_PX
            + SUBAGENT_ROW_HEIGHT_PX
            + subagent_controls_height(sub, &detail.id)
            + SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX
    } else {
        SECTION_BODY_PB_PX + SUBAGENT_ROW_HEIGHT_PX
    }
}

/// Computes bounded heights for the subagent row list, pinned controls, and
/// scrolling transcript viewport so `list_max_h + detail_max_h` never exceeds
/// the inner height of `composer-status-stack-subagents-body`.
pub(crate) fn subagent_body_layout(
    sub: &SubagentStackState,
    body_max_h: f32,
) -> SubagentBodyLayout {
    let content_max_h = (body_max_h - SECTION_BODY_PB_PX).max(0.0);
    let Some(detail) = active_detail(sub) else {
        return SubagentBodyLayout {
            list_max_h: content_max_h,
            transcript_max_h: 0.0,
            detail_max_h: 0.0,
        };
    };
    let controls_h = subagent_controls_height(sub, &detail.id);
    let remaining = (content_max_h - controls_h).max(0.0);
    let natural_list = sub.count() as f32 * SUBAGENT_ROW_HEIGHT_PX + SUBAGENT_ROW_SLOP_PX;
    let list_floor = SUBAGENT_ROW_HEIGHT_PX.min(remaining);
    let list_cap = (remaining - SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX)
        .max(list_floor)
        .min(SUBAGENT_LIST_WITH_DETAIL_MAX_H_PX);
    let list_max_h = natural_list.min(list_cap);
    let transcript_max_h = (remaining - list_max_h).max(0.0);
    let detail_max_h = (content_max_h - list_max_h)
        .max(0.0)
        .min(controls_h + transcript_max_h);
    SubagentBodyLayout {
        list_max_h,
        transcript_max_h,
        detail_max_h,
    }
}

/// Cached `tnum=1` OpenType feature list matching `font-variant-numeric: tabular-nums`.
pub(crate) fn tabular_nums() -> FontFeatures {
    static FEATURES: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&FEATURES))
}

struct RowModel {
    id: SharedString,
    lines: RowLines,
    branch: Option<SharedString>,
    elapsed: Option<String>,
    /// Waits to start, so nothing turns or counts up.
    queued: bool,
    on_select: Option<ComposerAction>,
}

pub(crate) fn row_group_name() -> SharedString {
    // Static group name so GPUI's `GroupHitboxes` map never retains per-row keys.
    SharedString::new_static(SUBAGENT_ROW_GROUP)
}

fn build_subagent_row(
    model: RowModel,
    purple: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover = theme.row_hover();
    let action_spacer = div()
        .flex_none()
        .w(px(SUBAGENT_ACTION_COL_PX))
        .h(px(lh::PORTAL_BREADCRUMB_LINE));
    let lead = row_flex()
        .flex_none()
        .justify_center()
        .w(px(CODING_ROW_ICON_SLOT_PX))
        .h(px(lh::PORTAL_BREADCRUMB_LINE))
        .map(|lead| {
            if model.queued {
                return lead.child(dot(QUEUED_DOT_PX, theme.text_tertiary()));
            }
            lead.child(braille_spinner(
                "composer-subagent-row-spinner",
                BrailleSpinnerKind::Braille,
                ROW_ICON_PX,
                purple,
            ))
        });

    let RowLines {
        task,
        whole_task,
        activity,
    } = model.lines;
    let title = cut_line((model.id.clone(), 0_usize), task, whole_task, theme)
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary())
        .debug_selector(|| "composer-subagent-task".to_owned());
    let subtitle = div()
        .min_w_0()
        .truncate()
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_tertiary())
        .child(activity);
    let text = col().flex_1().child(title).child(subtitle);

    let branch = model.branch.map(|branch| {
        div()
            .min_w_0()
            .max_w(px(SUBAGENT_BRANCH_MAX_W_PX))
            .truncate()
            .text_size(px(BRANCH_SIZE_PX))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_tertiary())
            .debug_selector(|| "composer-subagent-branch".to_owned())
            .child(branch)
    });
    let elapsed = model.elapsed.map(|elapsed| {
        div()
            .flex_none()
            .whitespace_nowrap()
            .font_features(tabular_nums())
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_tertiary())
            .debug_selector(|| "composer-subagent-elapsed".to_owned())
            .child(elapsed)
    });
    let trailing = (branch.is_some() || elapsed.is_some()).then(|| {
        div()
            .flex()
            .flex_none()
            .gap(px(BRANCH_GAP_PX))
            .children(branch)
            .children(elapsed)
    });

    let interactive = model.on_select.is_some();
    div()
        .id(model.id)
        .group(row_group_name())
        .flex()
        .items_start()
        .flex_none()
        .w_full()
        .min_w_0()
        .min_h(px(ROW_MIN_H))
        .gap(px(SUBAGENT_ROW_GAP_PX))
        .pl(px(SUBAGENT_ROW_PL_PX))
        .pr(px(SUBAGENT_ROW_PR_PX))
        .py(px(4.0))
        .rounded(px(0.0))
        .when(interactive, |el| el.cursor_pointer())
        .hover(move |st| st.bg(hover))
        .when_some(model.on_select, |el, action| {
            el.on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_click(on_click_action(handler, action))
        })
        .debug_selector(|| "status-row".to_owned())
        .child(action_spacer)
        .child(lead)
        .child(text)
        .children(trailing)
}

fn build_live_row(
    idx: usize,
    item: &SubagentProgress,
    sub: &SubagentStackState,
    purple: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let selected = sub.selected_id.as_deref() == Some(item.id.as_str());
    let next = if selected {
        None
    } else {
        Some(item.id.clone())
    };
    let queued = item.status == SubagentStatus::Queued;
    let model = RowModel {
        id: SharedString::from(format!("composer-subagent-live-{idx}-{}", item.id)),
        lines: (sub.lines.get(idx).cloned()).unwrap_or_else(|| RowLines::of_live(item)),
        branch: sub.branches.get(&item.id).cloned(),
        elapsed: live_elapsed(item, sub.now_ms),
        queued,
        on_select: Some(ComposerAction::Subagent(SubagentAction::Select(next))),
    };
    build_subagent_row(model, purple, theme, handler)
}

fn build_seed_row(
    idx: usize,
    seed: &SeedRow,
    lines: RowLines,
    now_ms: i64,
    purple: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let started = !seed.queued && seed.started_at_ms > 0;
    let elapsed = started.then(|| format_elapsed_ms(now_ms, seed.started_at_ms));
    let model = RowModel {
        id: SharedString::from(format!("composer-subagent-seed-{idx}")),
        lines,
        branch: None,
        elapsed,
        queued: seed.queued,
        on_select: None,
    };
    build_subagent_row(model, purple, theme, handler)
}

/// Builds the block-layout `overflow_y_scroll()` list of subagent rows capped
/// at `max_h` pixels (pinned at the top of the expanded section body).
pub(crate) fn build_subagent_list(
    sub: &SubagentStackState,
    max_h: f32,
    purple: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let live: Vec<&SubagentProgress> = sub.live_rows().collect();
    let rows: Vec<Stateful<Div>> = if !live.is_empty() {
        live.iter()
            .enumerate()
            .map(|(idx, item)| build_live_row(idx, item, sub, purple, theme, handler))
            .collect()
    } else {
        seed_rows(sub.seed_count, &sub.seed_tasks)
            .iter()
            .enumerate()
            .map(|(idx, seed)| {
                let lines = sub.lines.get(idx).cloned();
                let lines = lines.unwrap_or_else(|| RowLines::of_seed(seed));
                build_seed_row(idx, seed, lines, sub.now_ms, purple, theme, handler)
            })
            .collect()
    };

    block_scroll("composer-subagents-list", max_h)
        .flex_none()
        .debug_selector(|| "composer-subagents-list".to_owned())
        .child(col().children(rows))
}

fn build_controls(
    subagent_id: &str,
    sub: &SubagentStackState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let draft = sub.drafts.get(subagent_id).map_or("", String::as_str);
    let feedback = sub.feedback.get(subagent_id);
    let pending = feedback.is_some_and(|fb| fb.pending);
    let can_steer = !pending && !draft.trim().is_empty();

    let input = div()
        .flex_1()
        .min_w_0()
        .child(crate::steer_input::build_steer_input(
            subagent_id.to_owned(),
            draft.to_owned(),
            pending,
            *theme,
            Rc::clone(handler),
        ));

    let steer_btn = build_steer_button(subagent_id, can_steer, theme, handler);
    let stop_btn = build_stop_button(subagent_id, pending, theme, handler);

    let row = row_flex()
        .w_full()
        .min_w_0()
        .gap(px(4.0))
        .child(input)
        .child(steer_btn)
        .child(stop_btn);

    let feedback_el = feedback.and_then(|fb| {
        let copy = feedback_copy(fb)?;
        let color = if fb.failed {
            theme.text_danger()
        } else {
            theme.text_secondary()
        };
        Some(
            div()
                .min_w_0()
                .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                .text_color(color)
                .debug_selector(|| "composer-subagent-feedback".to_owned())
                .child(SharedString::new_static(copy)),
        )
    });

    col().gap(px(4.0)).child(row).children(feedback_el)
}

fn build_transcript(subagent_id: &str, sub: &SubagentStackState, theme: &Theme) -> Div {
    let tail = sub.tails.get(subagent_id);
    let heading = div()
        .min_w_0()
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_secondary())
        .child(SharedString::new_static(s::AGENTS_EXTENDED_TRANSCRIPT));
    let truncated = tail.is_some_and(|t| t.truncated).then(|| {
        div()
            .min_w_0()
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_tertiary())
            .child(SharedString::new_static(s::AGENTS_TRANSCRIPT_TRUNCATED))
    });
    let available = tail.is_some_and(|t| t.available);
    let body = match tail {
        Some(t) if t.available => div()
            .min_w_0()
            .font_family(FONT_MONO)
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_primary())
            .debug_selector(|| "composer-subagent-transcript-text".to_owned())
            .child(t.text.clone()),
        Some(_) => div()
            .min_w_0()
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_tertiary())
            .child(SharedString::new_static(s::AGENTS_TRANSCRIPT_UNAVAILABLE)),
        None => div()
            .min_w_0()
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_tertiary())
            .child(SharedString::new_static(s::AGENTS_WAITING_ACTIVITY)),
    };
    let error_detail = (!available)
        .then(|| sub.tail_errors.get(subagent_id))
        .flatten()
        .map(String::as_str)
        .map(str::trim)
        .filter(|msg| !msg.is_empty())
        .map(|msg| {
            div()
                .min_w_0()
                .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
                .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                .text_color(theme.text_tertiary())
                .debug_selector(|| "composer-subagent-transcript-error".to_owned())
                .child(msg.to_owned())
        });
    col()
        .mt(px(8.0))
        .gap(px(2.0))
        .debug_selector(|| "subagent-transcript".to_owned())
        .child(heading)
        .children(truncated)
        .child(body)
        .children(error_detail)
}

/// Builds the inner padded detail wrapper (`pl(50px)`) inside `composer-subagent-detail`,
/// placing `LiveSubagentDetailRow` directly above `SubagentTranscript`.
pub(crate) fn build_subagent_detail_inner(
    detail: &SubagentProgress,
    sub: &SubagentStackState,
    theme: &Theme,
) -> Div {
    let live_row =
        build_live_subagent_detail_row(detail, sub.details.get(&detail.id), sub.now_ms, theme);
    col()
        .pl(px(SUBAGENT_DETAIL_PL_PX))
        .pr(px(12.0))
        .pb(px(SUBAGENT_DETAIL_PAD_Y_PX))
        .child(live_row)
        .child(build_transcript(&detail.id, sub, theme))
}

/// Builds the block-layout `overflow_y_scroll()` `composer-subagent-detail` viewport
/// wrapping the live detail row and transcript body (controls stay pinned outside).
pub(crate) fn build_subagent_transcript_scroll(
    detail: &SubagentProgress,
    sub: &SubagentStackState,
    transcript_max_h: f32,
    theme: &Theme,
) -> Stateful<Div> {
    block_scroll("composer-subagent-detail", transcript_max_h)
        .debug_selector(|| "composer-subagent-detail".to_owned())
        .child(build_subagent_detail_inner(detail, sub, theme))
}

/// Builds the inline detail panel with pinned `Steer`/`Stop` controls above the
/// bounded scrolling `composer-subagent-detail` viewport.
pub(crate) fn build_subagent_detail_with_layout(
    sub: &SubagentStackState,
    layout: SubagentBodyLayout,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Stateful<Div>> {
    let detail = active_detail(sub)?;
    let controls = col()
        .flex_none()
        .pl(px(SUBAGENT_DETAIL_PL_PX))
        .pr(px(12.0))
        .pt(px(SUBAGENT_DETAIL_PAD_Y_PX))
        .pb(px(SUBAGENT_CONTROLS_PB_PX))
        .debug_selector(|| "composer-subagent-controls".to_owned())
        .child(build_controls(&detail.id, sub, theme, handler));
    let transcript = build_subagent_transcript_scroll(detail, sub, layout.transcript_max_h, theme);
    Some(
        col()
            .id("composer-subagent-detail-panel")
            .min_h_0()
            .max_h(px(layout.detail_max_h))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .debug_selector(|| "composer-subagent-detail-panel".to_owned())
            .child(controls)
            .child(transcript),
    )
}

/// Builds the inline detail panel using the default single-section tray budget.
#[cfg(test)]
pub(crate) fn build_subagent_detail(
    sub: &SubagentStackState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Stateful<Div>> {
    let layout = subagent_body_layout(sub, SUBAGENT_DEFAULT_BODY_MAX_H_PX);
    build_subagent_detail_with_layout(sub, layout, theme, handler)
}

/// Renders the collapsible subagents [`SectionSpec`] when `sub.has_items()` is `true`.
pub(crate) fn render_subagent_section(
    sub: &SubagentStackState,
    body_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let count = sub.count();
    if count == 0 {
        return None;
    }
    let purple = theme.color(colors::UI_PURPLE);
    let rows = sub.expanded.then(|| {
        let layout = subagent_body_layout(sub, body_max_h);
        let mut items = vec![
            build_subagent_list(sub, layout.list_max_h, purple, theme, handler).into_any_element(),
        ];
        if let Some(detail) = build_subagent_detail_with_layout(sub, layout, theme, handler) {
            items.push(detail.into_any_element());
        }
        items
    });
    let spec = SectionSpec {
        id: "composer-status-stack-subagents",
        body_id: "composer-status-stack-subagents-body",
        glyph: Icon::Robot,
        glyph_color: Some(purple),
        label: subagents_count_label(count),
        collapsed_indicator: Some(
            braille_spinner(
                "composer-subagent-header-spinner",
                BrailleSpinnerKind::Braille,
                SUBAGENT_HEADER_SPINNER_PX,
                purple,
            )
            .into_any_element(),
        ),
        accessory: None,
        toggle_action: ComposerAction::Subagent(SubagentAction::ToggleSection),
        body_max_h,
        scroll_body: false,
        rows,
    };
    Some(render_section(spec, theme, handler))
}

#[path = "status_stack_subagents_detail.rs"]
mod detail;
pub(crate) use detail::{BrailleSpinnerKind, braille_spinner};
#[cfg(test)]
#[path = "status_stack_subagents_detail_tests.rs"]
mod detail_tests;
#[cfg(test)]
#[path = "status_stack_subagents_rows_tests.rs"]
mod rows_tests;
#[cfg(test)]
#[path = "status_stack_subagents_tests.rs"]
mod tests;
