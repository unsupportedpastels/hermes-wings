//! Transcript wait-row visibility, streaming cursor blink, reasoning label
//! shimmer, and tool-header helpers.
//!
//! Repeating animations follow `wings_composer::voice_anim` and `wings_ui::icon`
//! conventions: phase-locked via `Animation::repeat_synced()` and capped at
//! `24.0` Hz (`with_max_fps(24.0)`). Every opacity curve rests at `1.0` when
//! `delta == 0.0` so GPUI's `reduce_motion` path renders crisp, steady ink.

use std::f32::consts::TAU;
use std::time::Duration;
use wings_ui::scale::{chat_px, px};

#[cfg(test)]
use gpui::{Animation, FontFeatures};
use gpui::{
    AnyElement, Div, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, Styled, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_protocol::core::chat::provider_wait::{ModelLoadWait, parse_model_load_wait};
use wings_protocol::tool_title::tool_icon_key;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::model::{MessageRole, ToolCallStatus, TranscriptMessage, TranscriptState};
use crate::wait_status::{WaitRowModel, build_wait_row_element, tabular_nums};

/// Target compositor present cadence for transcript repeating animations.
pub(crate) const TRANSCRIPT_ANIM_MAX_FPS: f32 = 24.0;
/// Full pulse cycle for the live `"Thinking"` reasoning label (`1600ms`,
/// matching `519585b` `overview-pane.css:8` `--overview-shimmer-duration`).
pub(crate) const REASONING_SHIMMER_PERIOD_MS: u64 = 1_600;
/// Minimum opacity reached mid-cycle by the live `"Thinking"` label.
pub(crate) const REASONING_SHIMMER_OPACITY_MIN: f32 = 0.45;

fn normalize_delta(delta: f32) -> f32 {
    if delta.is_finite() {
        delta.rem_euclid(1.0)
    } else {
        0.0
    }
}

/// Smooth periodic pulse in `0.0..=1.0`, resting at `0.0` for `delta == 0.0`
/// (so `reduce_motion` stays crisp) and peaking at `1.0` at `delta == 0.5`.
pub(crate) fn pulse_phase(delta: f32) -> f32 {
    let t = normalize_delta(delta);
    (0.5 - 0.5 * (t * TAU).cos()).clamp(0.0, 1.0)
}

/// Repeating, app-clock-synced, 24 Hz-capped animation for the live reasoning label.
#[cfg(test)]
pub(crate) fn reasoning_shimmer_animation() -> Animation {
    Animation::new(Duration::from_millis(REASONING_SHIMMER_PERIOD_MS))
        .repeat_synced()
        .with_max_fps(TRANSCRIPT_ANIM_MAX_FPS)
}

/// Opacity of the pulsing `"Thinking"` reasoning label (`1.0` at rest, `0.45` at mid-cycle).
pub(crate) fn reasoning_shimmer_opacity(delta: f32) -> f32 {
    (1.0 - (1.0 - REASONING_SHIMMER_OPACITY_MIN) * pulse_phase(delta))
        .clamp(REASONING_SHIMMER_OPACITY_MIN, 1.0)
}

/// Wraps a reasoning header label in a subtle pulsing shimmer while `streaming`
/// is `true`, leaving settled labels static and pausing when hidden or clipped.
pub(crate) fn animate_reasoning_label(
    _message_id: &str,
    label: Div,
    streaming: bool,
) -> AnyElement {
    if !streaming {
        return label.into_any_element();
    }
    let period = Duration::from_millis(REASONING_SHIMMER_PERIOD_MS);
    let step = Duration::from_secs_f64(1.0 / f64::from(TRANSCRIPT_ANIM_MAX_FPS));
    wings_ui::anim::stepped_opacity(period, step, label, reasoning_shimmer_opacity)
}

/// Returns `true` when `msg`'s reasoning section is actively streaming.
///
/// Requires non-empty reasoning text and an assistant message without prose,
/// tool calls, or pending approval/clarify cards, so an empty streaming message
/// falls through to its inline wait row and settled reasoning stops spinning
/// once a tool call or final prose starts.
pub(crate) fn is_reasoning_streaming(
    idx: usize,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    has_prose: bool,
) -> bool {
    let has_reasoning = msg
        .reasoning_summary
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if has_prose
        || !has_reasoning
        || msg.role != MessageRole::Assistant
        || msg.approval.is_some()
        || msg.clarify.is_some()
        || !msg.tool_calls.is_empty()
    {
        return false;
    }
    msg.streaming || (state.busy && idx.checked_add(1) == Some(state.messages.len()))
}

/// Returns `true` when a streaming assistant message with no prose should render
/// its own inline wait row rather than deferring to a live reasoning row,
/// running tool spinner, or pending user-input card (`519585b:thread/status.tsx`).
pub(crate) fn message_shows_inline_wait_row(msg: &TranscriptMessage, reasoning_live: bool) -> bool {
    !reasoning_live
        && msg.approval.is_none()
        && msg.clarify.is_none()
        && !msg
            .tool_calls
            .iter()
            .any(|t| t.status == ToolCallStatus::Running)
}

/// Returns `true` when `msg` already owns an active wait indicator, streaming
/// cursor, live reasoning spinner, running tool spinner, or pending approval /
/// clarify card.
pub(crate) fn message_has_active_indicator(
    idx: usize,
    msg: &TranscriptMessage,
    state: &TranscriptState,
) -> bool {
    if msg.role != MessageRole::Assistant {
        return false;
    }
    if msg.approval.is_some() || msg.clarify.is_some() {
        return true;
    }
    if msg
        .tool_calls
        .iter()
        .any(|t| t.status == ToolCallStatus::Running)
    {
        return true;
    }
    let has_prose = !msg.content.trim().is_empty();
    let has_thought = msg
        .reasoning_summary
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if state.wait.stalled && (has_prose || has_thought) {
        return false;
    }
    let reasoning_live = is_reasoning_streaming(idx, msg, state, has_prose);
    if reasoning_live {
        return true;
    }
    msg.streaming && (has_prose || message_shows_inline_wait_row(msg, reasoning_live))
}

/// Returns `true` when the transcript column should append a tail wait row:
/// `state.busy` is active on a non-empty transcript and no message already
/// renders an active wait row, streaming cursor, live reasoning spinner,
/// running tool spinner, or pending approval/clarify card.
pub(crate) fn should_show_tail_wait_row(state: &TranscriptState) -> bool {
    if !state.busy {
        return state.wait.resume_count > 0 && !state.messages.is_empty();
    }
    if state.messages.is_empty() || state.wait.settling {
        return false;
    }
    !state
        .messages
        .iter()
        .enumerate()
        .any(|(idx, msg)| message_has_active_indicator(idx, msg, state))
}

/// Returns `subtitle` only when it carries information not already embedded at
/// the end of `title` (`519585b` `tool/fallback.tsx:641` never draws `subtitle`
/// in the header because `tool_title` already formats `"<verb> <subject>"`).
pub(crate) fn tool_header_subtitle<'a>(title: &str, subtitle: Option<&'a str>) -> Option<&'a str> {
    let sub = subtitle?.trim();
    if sub.is_empty() {
        return None;
    }
    let title = title.trim();
    if title.eq_ignore_ascii_case(sub) || title.ends_with(sub) {
        return None;
    }
    Some(sub)
}

/// Maps a `tool_icon_key` slug or raw tool name (such as `"read_file"`) to a
/// generated Portal [`Icon`], returning `None` for unknown names.
pub(crate) fn resolve_tool_icon(key: &str) -> Option<Icon> {
    let by_slug = |slug: &str| {
        Some(match slug {
            "image" => Icon::Image,
            "circle-question" => Icon::CircleQuestion,
            "date-time" => Icon::DateTime,
            "pencil" => Icon::Pencil,
            "terminal" => Icon::Terminal,
            "file" => Icon::Files,
            "lightbulb" => Icon::Lightbulb,
            "search" => Icon::Search,
            "tools" => Icon::Tools,
            "eye" => Icon::Eye,
            "globe" => Icon::Globe,
            _ => return None,
        })
    };
    by_slug(key).or_else(|| tool_icon_key(key).and_then(by_slug))
}

/// Shared inline disclosure chevron (`28e866ada7` `disclosure-row.tsx:71-74`, `styles.css:552`).
pub(crate) fn scaffold_caret(group: SharedString, open: bool, rest: f32, theme: &Theme) -> Div {
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    div()
        .flex_none()
        .opacity(if open { 0.8 } else { rest })
        .group_hover(group, |s| s.opacity(0.8))
        .child(icon(chevron, 12.0, theme.text_tertiary()))
}

/// Truncating single-line `12/16` tertiary scaffold metadata label.
pub(crate) fn scaffold_meta_truncate(text: String, theme: &Theme) -> Div {
    scaffold_meta_line(theme).child(SharedString::from(text))
}

/// The empty line [`scaffold_meta_truncate`] fills, for styled text.
pub(crate) fn scaffold_meta_line(theme: &Theme) -> Div {
    div()
        .min_w_0()
        .flex_shrink(1.0)
        .truncate()
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_tertiary())
}

/// Shared toggle header wrapper for collapsible tool and reasoning rows.
pub(crate) fn scaffold_toggle_header(
    toggle_id: ElementId,
    group_name: SharedString,
    expanded: bool,
    min_h: f32,
    pad_x: f32,
    pad_y: f32,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.row_hover();
    div()
        .id(toggle_id)
        .group(group_name)
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w_0()
        .max_w_full()
        .when(expanded, |el| el.w_full())
        .when(!expanded, |el| {
            el.rounded(px(radius::PORTAL_RADIUS_SURFACE))
        })
        .min_h(px(min_h))
        .px(px(pad_x))
        .py(px(pad_y))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
}

/// Width/height (`w-24 h-1`) and minimum fill percent of `ProgressHint` (`status.tsx:170-185`).
pub(crate) const WAIT_PROGRESS_TRACK_WIDTH_PX: f32 = 96.0;
pub(crate) const WAIT_PROGRESS_TRACK_HEIGHT_PX: f32 = 4.0;
pub(crate) const WAIT_PROGRESS_MIN_FILL_PCT: u8 = 2;

fn wait_hint_text(theme: &Theme) -> Div {
    div()
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(crate::cards::WAIT_LABEL_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
}

/// Formats a trimmed `provider_wait` frame into `(label, percent, is_progress)`.
pub(crate) fn format_provider_wait_hint(text: &str) -> (SharedString, Option<u8>, bool) {
    match parse_model_load_wait(text) {
        Some(ModelLoadWait::Load { model, percent }) => {
            let label = function_signature("assistant.thread.loadingLocalModel")
                .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
                .map_or_else(|| model.clone(), |tpl| tpl.replace("{model}", &model));
            (SharedString::from(label), Some(percent.min(100)), true)
        }
        Some(ModelLoadWait::Prefill { percent }) => (
            SharedString::from(strings::ASSISTANT_THREAD_PROCESSING_PROMPT),
            percent.map(|p| p.min(100)),
            true,
        ),
        None => (wings_ui::one_line(text.trim().to_owned()), None, false),
    }
}

fn build_wait_progress_parts(percent: u8, theme: &Theme) -> (Div, Div) {
    let fill_frac = percent.clamp(WAIT_PROGRESS_MIN_FILL_PCT, 100) as f32 / 100.0;
    let track = div()
        .w(px(WAIT_PROGRESS_TRACK_WIDTH_PX))
        .h(px(WAIT_PROGRESS_TRACK_HEIGHT_PX))
        .flex_none()
        .overflow_hidden()
        .rounded_full()
        .bg(theme.token_color("ui-bg-tertiary", colors::UI_BG_TERTIARY));
    let fill = div()
        .h_full()
        .w(relative(fill_frac))
        .rounded_full()
        .bg(theme.primary());
    (track, fill)
}

fn build_wait_percent_label(pct: u8, theme: &Theme) -> Div {
    wait_hint_text(theme)
        .flex_none()
        .font_features(tabular_nums())
        .child(format!("{pct}%"))
}

fn build_wait_hint(text: &str, theme: &Theme) -> Div {
    let (label, percent, is_progress) = format_provider_wait_hint(text);
    if !is_progress {
        return wait_hint_text(theme).min_w_0().truncate().child(label);
    }
    let text_el = wait_hint_text(theme).min_w_0().flex_shrink(1.0).truncate();
    let row = div()
        .flex()
        .min_w_0()
        .flex_1()
        .items_center()
        .gap(px(8.0))
        .child(text_el.child(label));
    let Some(pct) = percent.map(|p| p.min(100)) else {
        return row;
    };
    let (track, fill) = build_wait_progress_parts(pct, theme);
    row.child(track.child(fill))
        .child(build_wait_percent_label(pct, theme))
}

/// Builds the streaming wait row container (`thread/redesign.css:1560-1626`).
pub(crate) fn build_wait_row(
    theme: &Theme,
    wait: &WaitRowModel,
    provider_wait: Option<&str>,
) -> Div {
    build_wait_row_element(theme, wait, provider_wait, build_wait_hint)
}

#[cfg(test)]
mod tests {
    use gpui::Position;
    use wings_icons::generated::Icon;

    use super::*;
    use crate::cards::{render_reasoning_card, render_tool_card, tool_icon};
    use crate::model::{ApprovalCardModel, ClarifyCardModel, ToolCallItem};
    use crate::view::render_transcript;
    use crate::wait_tail::tail_wait_row_top_margin;
    use crate::work_runs::work_runs;

    fn msg(id: &str, role: MessageRole) -> TranscriptMessage {
        let mut m = TranscriptMessage::default();
        (m.id, m.role) = (id.into(), role);
        m
    }
    fn st(busy: bool, messages: Vec<TranscriptMessage>) -> TranscriptState {
        TranscriptState {
            busy,
            messages: messages.into(),
            ..TranscriptState::default()
        }
    }

    #[test]
    fn reasoning_animation_uses_synced_24hz_and_crisp_rest() {
        let shimmer = reasoning_shimmer_animation();
        assert_eq!(shimmer.duration, Duration::from_millis(1_600));
        assert!(!shimmer.oneshot);
        assert!(shimmer.synced);
        assert_eq!(shimmer.max_fps, Some(24.0));

        assert!((reasoning_shimmer_opacity(0.0) - 1.0).abs() < 1e-6);
        assert!((reasoning_shimmer_opacity(0.5) - 0.45).abs() < 1e-6);
        assert!((reasoning_shimmer_opacity(1.0) - 1.0).abs() < 1e-6);

        for step in 0..=40 {
            let delta = step as f32 / 40.0;
            assert!((0.45..=1.0).contains(&reasoning_shimmer_opacity(delta)));
        }
    }

    #[test]
    fn tail_wait_row_and_reasoning_streaming_cover_busy_gaps_without_duplicating() {
        let mut user = msg("u1", MessageRole::User);
        user.content = "Check logs".into();
        let done_tool = ToolCallItem {
            id: "t1".into(),
            name: "terminal".into(),
            title: "Ran ls".into(),
            status: ToolCallStatus::Done,
            ..ToolCallItem::default()
        };
        let running_tool = ToolCallItem {
            id: "t2".into(),
            status: ToolCallStatus::Running,
            ..done_tool.clone()
        };
        assert!(!should_show_tail_wait_row(&TranscriptState::default()));
        assert!(!should_show_tail_wait_row(&st(true, vec![])));
        assert!(!should_show_tail_wait_row(&st(false, vec![user.clone()])));
        let after_submit = st(true, vec![user.clone()]);
        assert!(should_show_tail_wait_row(&after_submit));
        assert_eq!(tail_wait_row_top_margin(after_submit.messages.last()), 18.0);
        let mut streaming_user = user.clone();
        streaming_user.streaming = true;
        assert!(should_show_tail_wait_row(&st(true, vec![streaming_user])));
        let mut a_done = msg("a1", MessageRole::Assistant);
        a_done.tool_calls = vec![done_tool.clone()];
        let between_tools = st(true, vec![user.clone(), a_done]);
        assert!(should_show_tail_wait_row(&between_tools));
        assert_eq!(
            tail_wait_row_top_margin(between_tools.messages.last()),
            12.0
        );
        assert!(message_shows_inline_wait_row(
            &between_tools.messages[1],
            false
        ));
        let mut a_interim = msg("a1", MessageRole::Assistant);
        a_interim.content = "Checking the files now.".into();
        assert!(should_show_tail_wait_row(&st(
            true,
            vec![user.clone(), a_interim]
        )));
        let mut a_reason = msg("a1", MessageRole::Assistant);
        a_reason.reasoning_summary = Some("Reading crates/wings-ui/src/icon.rs".into());
        let live_reasoning = st(true, vec![user.clone(), a_reason]);
        assert!(is_reasoning_streaming(
            1,
            &live_reasoning.messages[1],
            &live_reasoning,
            false
        ));
        assert!(!is_reasoning_streaming(
            1,
            &live_reasoning.messages[1],
            &live_reasoning,
            true
        ));
        assert!(!message_shows_inline_wait_row(
            &live_reasoning.messages[1],
            true
        ));
        assert!(!should_show_tail_wait_row(&live_reasoning));
        // Two quiet seconds in, the row shows under a thought, but not under a running tool.
        let mut stalled = live_reasoning.clone();
        stalled.wait.stalled = true;
        assert!(should_show_tail_wait_row(&stalled));
        stalled.messages[1].tool_calls = vec![done_tool.clone(), running_tool.clone()];
        assert!(!should_show_tail_wait_row(&stalled));
        let mut settling = between_tools.clone();
        settling.wait.settling = true;
        assert!(!should_show_tail_wait_row(&settling));
        let mut active = [
            msg("a-empty", MessageRole::Assistant),
            msg("a-prose", MessageRole::Assistant),
            msg("a-tool", MessageRole::Assistant),
            msg("a-approve", MessageRole::Assistant),
            msg("a-clarify", MessageRole::Assistant),
        ];
        active[0].streaming = true;
        (active[1].content, active[1].streaming) = ("Streaming".into(), true);
        active[2].tool_calls = vec![running_tool.clone()];
        active[3].approval = Some(ApprovalCardModel::default());
        active[4].clarify = Some(ClarifyCardModel::default());
        for active_msg in active {
            let id = active_msg.id.clone();
            assert!(
                !should_show_tail_wait_row(&st(true, vec![user.clone(), active_msg])),
                "unexpected tail wait row for {id}"
            );
        }
        let mut a_run = msg("a-run", MessageRole::Assistant);
        a_run.tool_calls = vec![running_tool];
        let mut a_ans = msg("a-ans", MessageRole::Assistant);
        a_ans.content = "Partial".into();
        assert!(work_runs(&[user, a_run, a_ans]).is_empty());
        for theme in [Theme::dark(), Theme::light()] {
            let _ = animate_reasoning_label("m1", div().child("Thinking"), true);
            let _ = animate_reasoning_label("m1", div().child("Thought"), false);
            let _ = render_transcript(&after_submit, &theme, |_, _, _| {}).into_any_element();
            let _ = render_transcript(&between_tools, &theme, |_, _, _| {}).into_any_element();
            let _ = render_transcript(&live_reasoning, &theme, |_, _, _| {}).into_any_element();
        }
    }

    #[test]
    fn tool_header_subtitle_and_raw_icon_names_match_portal_rules() {
        assert_eq!(tool_header_subtitle("Ran wc -l a.rs", None), None);
        assert_eq!(tool_header_subtitle("Ran wc -l a.rs", Some("   ")), None);
        assert_eq!(
            tool_header_subtitle("Ran wc -l a.rs", Some("wc -l a.rs")),
            None
        );
        assert_eq!(tool_header_subtitle("view.rs", Some("view.rs")), None);
        assert_eq!(
            tool_header_subtitle("Ran cargo test", Some("wings-transcript")),
            Some("wings-transcript")
        );

        assert_eq!(tool_icon(Some("read_file")), Icon::Files);
        assert_eq!(tool_icon(Some("search_files")), Icon::Search);
        assert_eq!(tool_icon(Some("edit_file")), Icon::Pencil);
        assert_eq!(tool_icon(Some("browser_navigate")), Icon::Globe);
        assert_eq!(tool_icon(Some("web_search")), Icon::Search);

        let theme = Theme::dark();
        let c = |o, r| scaffold_caret("g".into(), o, r, &theme).style().opacity;
        let got = [c(false, 0.0), c(false, 0.4), c(true, 0.0)];
        assert_eq!(got, [Some(0.0), Some(0.4), Some(0.8)]);
        for status in [
            ToolCallStatus::Running,
            ToolCallStatus::Done,
            ToolCallStatus::Error,
        ] {
            for expanded in [false, true] {
                let item = ToolCallItem {
                    id: format!("t-{status:?}-{expanded}"),
                    name: "read_file".into(),
                    icon_key: Some("read_file".into()),
                    title: "Read view.rs".into(),
                    subtitle: Some("view.rs".into()),
                    duration_label: Some("120ms".into()),
                    status,
                    expanded,
                    ..ToolCallItem::default()
                };
                let _ = render_tool_card(&item, &theme, |_, _, _| {}).into_any_element();
            }
        }
        let _ = render_reasoning_card(
            "m1",
            None,
            "**Checking** first line\nNewest streaming thought",
            false,
            true,
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
    }

    #[test]
    fn empty_streaming_message_shows_inline_wait_row_and_tool_ends_reasoning() {
        let mut user = msg("u1", MessageRole::User);
        user.content = "hi".into();
        for summary in [None, Some("   ".to_owned())] {
            let mut empty_stream = msg("a1", MessageRole::Assistant);
            (empty_stream.streaming, empty_stream.reasoning_summary) = (true, summary);
            let s = st(true, vec![user.clone(), empty_stream]);
            let live = is_reasoning_streaming(1, &s.messages[1], &s, false);
            assert!(!live && message_shows_inline_wait_row(&s.messages[1], live));
            assert!(!should_show_tail_wait_row(&s));
        }
        let mut live_with_text = msg("a2", MessageRole::Assistant);
        live_with_text.streaming = true;
        live_with_text.reasoning_summary = Some("Planning".into());
        let st_text = st(true, vec![user.clone(), live_with_text]);
        assert!(is_reasoning_streaming(
            1,
            &st_text.messages[1],
            &st_text,
            false
        ));
        assert!(!message_shows_inline_wait_row(&st_text.messages[1], true));
        for (status, expect_wait) in [
            (ToolCallStatus::Running, false),
            (ToolCallStatus::Done, true),
        ] {
            let mut m = msg("a3", MessageRole::Assistant);
            (m.streaming, m.reasoning_summary) = (true, Some("Planning".into()));
            m.tool_calls = vec![ToolCallItem {
                id: "t1".into(),
                status,
                ..ToolCallItem::default()
            }];
            let s = st(true, vec![user.clone(), m]);
            let live = is_reasoning_streaming(1, &s.messages[1], &s, false);
            assert!(!live && message_shows_inline_wait_row(&s.messages[1], live) == expect_wait);
            assert!(!should_show_tail_wait_row(&s));
        }
        (user.streaming, user.reasoning_summary) = (true, Some("ignored".into()));
        assert!(!is_reasoning_streaming(
            0,
            &user,
            &TranscriptState::default(),
            false
        ));

        for (input, expected) in [
            ("image", Icon::Image),
            ("circle-question", Icon::CircleQuestion),
            ("date-time", Icon::DateTime),
            ("tools", Icon::Tools),
            ("pencil", Icon::Pencil),
            ("terminal", Icon::Terminal),
            ("file", Icon::Files),
            ("lightbulb", Icon::Lightbulb),
            ("search", Icon::Search),
            ("eye", Icon::Eye),
            ("globe", Icon::Globe),
            ("session_search_recall", Icon::Search),
        ] {
            assert_eq!(resolve_tool_icon(input), Some(expected), "key: {input}");
        }
        // Desktop has no glyph for these, and leaves no empty cell for one.
        for name in [
            "",
            "delegate_task",
            "skill_view",
            "mcp__demo__ping",
            "unknown_tool",
        ] {
            assert_eq!(resolve_tool_icon(name), None, "key: {name}");
        }
    }

    #[test]
    fn non_assistant_messages_do_not_suppress_tail_wait_row_and_max_idx_is_safe() {
        let mut running = ToolCallItem::default();
        (running.id, running.status) = ("t-run".into(), ToolCallStatus::Running);
        for role in [MessageRole::User, MessageRole::System] {
            let mut m = msg(&format!("non-asst-{role:?}"), role);
            m.approval = Some(ApprovalCardModel::default());
            m.clarify = Some(ClarifyCardModel::default());
            m.tool_calls = vec![running.clone()];
            let s = st(true, vec![m]);
            assert!(!message_has_active_indicator(0, &s.messages[0], &s));
            assert!(should_show_tail_wait_row(&s));
        }
        let mut asst = msg("a1", MessageRole::Assistant);
        asst.reasoning_summary = Some("Thinking".into());
        let s = st(true, vec![asst]);
        assert!(!is_reasoning_streaming(
            usize::MAX,
            &s.messages[0],
            &s,
            false
        ));
    }
    #[test]
    fn provider_wait_hint_formats_progress_plain_and_default_rows() {
        let pp = strings::ASSISTANT_THREAD_PROCESSING_PROMPT;
        let load = format_provider_wait_hint("⏳ loading qwen2.5 into memory — 43% …");
        assert_eq!(load, ("Loading qwen2.5 into memory".into(), Some(43), true));
        assert_eq!(
            format_provider_wait_hint("⚙ processing prompt — 31%"),
            (pp.into(), Some(31), true)
        );
        assert_eq!(
            format_provider_wait_hint("⚙ processing prompt"),
            (pp.into(), None, true)
        );
        assert_eq!(
            format_provider_wait_hint("  ⚠ rate limited — retrying  "),
            ("⚠ rate limited — retrying".into(), None, false)
        );
        for theme in [Theme::dark(), Theme::light()] {
            let bg = theme.token_color("ui-bg-tertiary", colors::UI_BG_TERTIARY);
            for (pct, want) in [(0, 0.02), (1, 0.02), (2, 0.02), (43, 0.43), (150, 1.0)] {
                let (mut track, mut fill) = build_wait_progress_parts(pct, &theme);
                let (ts, fs) = (track.style(), fill.style());
                assert!(ts.size.width == Some(px(96.0).into()) && ts.background == Some(bg.into()));
                assert!(ts.size.height == Some(px(4.0).into()));
                assert!(fs.size.width == Some(relative(want).into()));
                assert!(fs.background == Some(theme.primary().into()));
                assert!(ts.position != Some(Position::Absolute));
                assert!(fs.position != Some(Position::Absolute));
            }
            let mut pl = build_wait_percent_label(43, &theme);
            let ff = pl
                .style()
                .text
                .font_features
                .as_ref()
                .map(FontFeatures::tag_value_list);
            assert_eq!(ff, Some(&[("tnum".to_owned(), 1)][..]));
            for wait in [
                None,
                Some("   "),
                Some("⏳ loading qwen into memory — 0%"),
                Some("⚙ processing prompt — 75%"),
                Some("⚙ processing prompt"),
                Some("⚠ provider overloaded"),
            ] {
                let _ = build_wait_row(&theme, &WaitRowModel::default(), wait).into_any_element();
            }
            let mut s = st(true, vec![msg("u1", MessageRole::User)]);
            s.provider_wait = Some("⏳ loading qwen into memory — 12%".into());
            let _ = render_transcript(&s, &theme, |_, _, _| {}).into_any_element();
            let mut inline = msg("a1", MessageRole::Assistant);
            inline.streaming = true;
            s.messages.push(inline);
            let _ = render_transcript(&s, &theme, |_, _, _| {}).into_any_element();
        }
    }
}
