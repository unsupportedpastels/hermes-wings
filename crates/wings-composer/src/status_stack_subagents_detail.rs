//! Inline `<LiveSubagentDetailRow />` and braille glyph spinners matching
//! Hermes Desktop `6ecdb1f` `app/agents/index.tsx:29-78,308-433`,
//! `status-stack/subagent-section.tsx:103-108,144-150,206-214`, and
//! `components/ui/glyph-spinner.tsx:84-133`.

use std::time::Duration;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::subagents::controls::{
    SubagentDetail, SubagentStreamEntry, SubagentStreamKind,
};
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::controls::status_dot;
use wings_ui::icon::{dot, icon};
use wings_ui::theme::FONT_MONO;

use super::{DISABLED_CONTROL_OPACITY, tabular_nums};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};
use crate::status_stack::{col, non_empty_or};
use crate::status_stack_subagents_model::{
    SubagentAction, build_detail_subtitle, detail_duration_secs, detail_file_lines, format_elapsed,
    format_more_files, visible_stream_entries,
};

/// `unicode-animations` `braille` spinner frames (80 ms/frame).
const BRAILLE_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BRAILLE_INTERVAL_MS: u64 = 80;

/// `unicode-animations` `breathe` first-cell frames (100 ms/frame).
const BREATHE_FRAMES: &[&str] = &[
    "⠀", "⠂", "⠌", "⡑", "⢕", "⢝", "⣫", "⣟", "⣿", "⣟", "⣫", "⢝", "⢕", "⡑", "⠌", "⠂", "⠀",
];
const BREATHE_INTERVAL_MS: u64 = 100;
const BREATHE_IDLE_FRAME: usize = 5;

const DETAIL_QUEUED_DOT_PX: f32 = 6.0;
const DETAIL_GLYPH_PX: f32 = 14.0;
const DETAIL_GLYPH_BOX_H_PX: f32 = 17.6;
const DETAIL_GOAL_LINE_H_PX: f32 = 17.6;
const DETAIL_TIMER_SIZE_PX: f32 = 10.0;
const DETAIL_STREAM_INDENT_PX: f32 = 24.0;
const DETAIL_STREAM_GLYPH_BOX_H_PX: f32 = 15.2;
const DETAIL_STREAM_TEXT_PX: f32 = 11.5;
const DETAIL_TOOL_DOT_PX: f32 = 6.0;
const DETAIL_PROGRESS_DOT_PX: f32 = 4.0;
const DETAIL_SUMMARY_ICON_PX: f32 = 12.0;
const DETAIL_INLINE_SPINNER_PX: f32 = 10.0;
const DETAIL_FILES_HEADING_PX: f32 = 9.5;
const THINKING_ELLIPSIS: &str = "…";

/// Unicode braille spinner sequence matching Desktop `GlyphSpinner`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrailleSpinnerKind {
    /// Classic 10-frame rotating braille dot (`spinner="braille"`).
    Braille,
    /// 17-frame pulsing braille fill (`spinner="breathe"`).
    Breathe,
}

/// Returns `(frames, interval_ms, idle_index)` for `kind`.
fn spinner_spec(kind: BrailleSpinnerKind) -> (&'static [&'static str], u64, usize) {
    match kind {
        BrailleSpinnerKind::Braille => (BRAILLE_FRAMES, BRAILLE_INTERVAL_MS, 0),
        BrailleSpinnerKind::Breathe => (BREATHE_FRAMES, BREATHE_INTERVAL_MS, BREATHE_IDLE_FRAME),
    }
}

/// Returns the deterministic braille glyph frame for `kind` at normalized animation `delta`.
pub(crate) fn braille_frame(kind: BrailleSpinnerKind, delta: f32) -> &'static str {
    let (frames, _, idle) = spinner_spec(kind);
    let step = (delta.clamp(0.0, 1.0) * frames.len() as f32).round() as usize;
    frames[(step + idle) % frames.len()]
}

/// Builds the un-animated single-cell braille glyph shell (`font-mono leading-none tabular-nums`).
/// Leaves overflow unclipped so taller fallback braille glyphs never lose their bottom dots.
pub(crate) fn braille_shell(size_px: f32, color: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size_px))
        .font_family(FONT_MONO)
        .font_features(tabular_nums())
        .text_size(px(size_px))
        .line_height(px(size_px))
        .text_color(color)
}

/// Renders a single-cell braille glyph spinner matching `GlyphSpinner` using the
/// shared 24 Hz-aligned clock so every visible spinner shares one timer and
/// stops when hidden, covered, scrolled away, or when `reduce_motion` is enabled.
pub(crate) fn braille_spinner(
    _id: &'static str,
    kind: BrailleSpinnerKind,
    size_px: f32,
    color: Hsla,
) -> AnyElement {
    let (frames, interval_ms, _) = spinner_spec(kind);
    let step = Duration::from_millis(interval_ms);
    let period = Duration::from_millis(interval_ms * frames.len() as u64);
    wings_ui::anim::stepped(period, step, Some(frames.len()), move |delta| {
        braille_shell(size_px, color)
            .child(SharedString::new_static(braille_frame(kind, delta)))
            .into_any_element()
    })
}

fn status_glyph(status: SubagentStatus, theme: &Theme) -> AnyElement {
    if status == SubagentStatus::Queued {
        dot(DETAIL_QUEUED_DOT_PX, theme.text_tertiary()).into_any_element()
    } else if status.is_live() {
        braille_spinner(
            "composer-subagent-detail-status-spinner",
            BrailleSpinnerKind::Breathe,
            DETAIL_GLYPH_PX,
            theme.text_muted().opacity(0.80),
        )
        .into_any_element()
    } else if matches!(status, SubagentStatus::Failed | SubagentStatus::Interrupted) {
        icon(Icon::Error, DETAIL_GLYPH_PX, theme.status_danger()).into_any_element()
    } else {
        icon(Icon::CheckboxOn, DETAIL_GLYPH_PX, theme.status_success()).into_any_element()
    }
}

fn stream_glyph(entry: &SubagentStreamEntry, theme: &Theme) -> Option<AnyElement> {
    if entry.is_error {
        return None;
    }
    let glyph = match entry.kind {
        SubagentStreamKind::Tool => {
            status_dot(DETAIL_TOOL_DOT_PX, theme.text_primary().opacity(0.55)).into_any_element()
        }
        SubagentStreamKind::Progress => {
            status_dot(DETAIL_PROGRESS_DOT_PX, theme.text_muted().opacity(0.55)).into_any_element()
        }
        SubagentStreamKind::Thinking => div()
            .flex_none()
            .font_family(FONT_MONO)
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .text_color(theme.text_muted().opacity(0.70))
            .child(SharedString::new_static(THINKING_ELLIPSIS))
            .into_any_element(),
        SubagentStreamKind::Summary => icon(
            Icon::CheckboxOn,
            DETAIL_SUMMARY_ICON_PX,
            theme.status_success(),
        )
        .into_any_element(),
    };
    Some(
        div()
            .flex()
            .flex_none()
            .h(px(DETAIL_STREAM_GLYPH_BOX_H_PX))
            .items_center()
            .child(glyph)
            .into_any_element(),
    )
}

pub(crate) fn stream_line_color(entry: &SubagentStreamEntry, theme: &Theme) -> Hsla {
    if entry.is_error {
        return theme.status_danger();
    }
    match entry.kind {
        SubagentStreamKind::Tool | SubagentStreamKind::Summary => {
            theme.text_primary().opacity(0.85)
        }
        SubagentStreamKind::Thinking => theme.text_muted().opacity(0.80),
        SubagentStreamKind::Progress => theme.text_muted().opacity(0.75),
    }
}

pub(crate) fn build_stream_line(entry: &SubagentStreamEntry, active: bool, theme: &Theme) -> Div {
    let is_tool = entry.kind == SubagentStreamKind::Tool;
    let tone = stream_line_color(entry, theme);
    let glyph = stream_glyph(entry, theme);
    let label = div()
        .min_w_0()
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(tone)
        .when(is_tool, |el| {
            el.font_family(FONT_MONO)
                .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        })
        .when(!is_tool, |el| el.text_size(px(DETAIL_STREAM_TEXT_PX)))
        .child(entry.text.clone());
    let body = if active {
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(4.0))
            .child(label.flex_shrink(1.0))
            .child(braille_spinner(
                "composer-subagent-stream-spinner",
                BrailleSpinnerKind::Breathe,
                DETAIL_INLINE_SPINNER_PX,
                theme.text_muted().opacity(0.70),
            ))
    } else {
        label.flex_1()
    };
    div()
        .flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(8.0))
        .children(glyph)
        .child(body)
}

fn build_files_block(lines: Vec<String>, more_count: usize, theme: &Theme) -> Div {
    let heading = div()
        .min_w_0()
        .text_size(px(DETAIL_FILES_HEADING_PX))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_muted().opacity(0.60))
        .child(s::AGENTS_FILES.to_uppercase());
    let rows = lines.into_iter().map(|line| {
        div()
            .min_w_0()
            .font_family(FONT_MONO)
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_muted().opacity(0.80))
            .child(line)
    });
    let more = (more_count > 0).then(|| {
        div()
            .min_w_0()
            .font_family(FONT_MONO)
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_muted().opacity(0.65))
            .child(format_more_files(more_count))
    });
    col()
        .gap(px(2.0))
        .pl(px(DETAIL_STREAM_INDENT_PX))
        .debug_selector(|| "subagent-detail-files".to_owned())
        .child(heading)
        .children(rows)
        .children(more)
}

/// Borderless soft-fill `Steer` button matching Desktop `variant="secondary" size="xs"`.
pub(crate) fn build_steer_button(
    subagent_id: &str,
    can_steer: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover = theme.control_hover();
    let active = theme.control_pressed();
    build_control_xs_button("composer-subagent-steer", s::AGENTS_STEER)
        .bg(theme.control())
        .text_color(theme.text_primary())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .when(can_steer, |el| {
            el.cursor_pointer()
                .hover(move |st| st.bg(hover))
                .active(move |st| st.bg(active))
                .on_click(on_click_action(
                    handler,
                    ComposerAction::Subagent(SubagentAction::Steer(subagent_id.to_owned())),
                ))
        })
        .when(!can_steer, |el| {
            el.opacity(DISABLED_CONTROL_OPACITY).cursor_default()
        })
}

/// Borderless muted-text `Stop` button matching Desktop `variant="text" size="xs"`.
pub(crate) fn build_stop_button(
    subagent_id: &str,
    pending: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_fg = theme.text_primary();
    build_control_xs_button("composer-subagent-stop", s::STATUS_STACK_STOP)
        .bg(theme.transparent())
        .text_color(theme.text_muted())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .when(!pending, |el| {
            el.cursor_pointer()
                .hover(move |st| st.text_color(hover_fg).underline())
                .on_click(on_click_action(
                    handler,
                    ComposerAction::Subagent(SubagentAction::Interrupt(subagent_id.to_owned())),
                ))
        })
        .when(pending, |el| {
            el.opacity(DISABLED_CONTROL_OPACITY).cursor_default()
        })
}

fn build_control_xs_button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .min_h(px(20.0))
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .child(SharedString::new_static(label))
}

/// Builds the non-interactive inline `<LiveSubagentDetailRow />` rendered between
/// `Steer`/`Stop` controls and `<SubagentTranscript />` inside `composer-subagent-detail`.
pub(crate) fn build_live_subagent_detail_row(
    item: &SubagentProgress,
    detail: Option<&SubagentDetail>,
    now_ms: i64,
    theme: &Theme,
) -> Div {
    let running = item.status == SubagentStatus::Running;
    let duration_secs = detail_duration_secs(item, now_ms);
    let subtitle = build_detail_subtitle(item, detail, now_ms, duration_secs);
    let goal = non_empty_or(&item.goal, s::STATUS_STACK_SUBAGENT);

    let lead = div()
        .mt(px(2.0))
        .h(px(DETAIL_GLYPH_BOX_H_PX))
        .flex()
        .flex_none()
        .items_center()
        .child(status_glyph(item.status, theme));
    let goal_el = div()
        .min_w_0()
        .w_full()
        .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(px(DETAIL_GOAL_LINE_H_PX))
        .text_color(theme.text_primary().opacity(0.90))
        .child(goal);
    let sub_el = (!subtitle.is_empty()).then(|| {
        div()
            .min_w_0()
            .w_full()
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_muted().opacity(0.65))
            .debug_selector(|| "subagent-detail-subtitle".to_owned())
            .child(subtitle)
    });
    let text_col = col().flex_1().gap(px(2.0)).child(goal_el).children(sub_el);
    let timer = running.then(|| {
        div()
            .mt(px(4.0))
            .flex_none()
            .whitespace_nowrap()
            .font_features(tabular_nums())
            .text_size(px(DETAIL_TIMER_SIZE_PX))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_muted().opacity(0.55))
            .child(format_elapsed(duration_secs))
    });
    let header = div()
        .flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(10.0))
        .child(lead)
        .child(text_col)
        .children(timer);

    let entries = visible_stream_entries(item, detail);
    let last_idx = entries.len().saturating_sub(1);
    let stream_block = (!entries.is_empty()).then(|| {
        let rows = entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| build_stream_line(entry, running && idx == last_idx, theme));
        col()
            .gap(px(4.0))
            .pl(px(DETAIL_STREAM_INDENT_PX))
            .debug_selector(|| "subagent-detail-stream".to_owned())
            .children(rows)
    });

    let (file_lines, more_files) = detail_file_lines(detail);
    let files_block =
        (!file_lines.is_empty()).then(|| build_files_block(file_lines, more_files, theme));

    col()
        .max_w_full()
        .gap(px(8.0))
        .debug_selector(|| "tool-block".to_owned())
        .child(header)
        .children(stream_block)
        .children(files_block)
}
