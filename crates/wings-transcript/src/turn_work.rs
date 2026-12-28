//! The `Worked` line a run of finished work folds into, and the state of the scroll pill.

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{chat_px, px};

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, letter_spacing_em, line_height_px, spacing};
use wings_ui::icon::icon;
use wings_ui::{Theme, TrackedDisplayText};

use crate::cards::{SCAFFOLD_REST_OPACITY, build_tool_count_label, render_tool_card_with_slots};
use crate::delegate_card::{DelegateCardStatus, render_delegate_card_group};
use crate::model::{
    ActionHandler, MessageRole, ToolCallItem, TranscriptAction, TranscriptMessage, TranscriptState,
    on_click_action,
};
use crate::turn_layout::{BlockKind, BlockStack, tool_kind};
use crate::widgets::{
    SCROLL_TO_BOTTOM_FADE_TRIM_PX, SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX,
    resolve_scroll_pill_visible, sanitize_fold_extension, scroll_pill_bottom_inset,
    scroll_pill_fold_extension,
};
use crate::work_runs::WorkRun;

/// Gap between adjacent blocks inside a response group (`28e866ada7`
/// `response-group.tsx:385` `gap-(--scaffold-block-gap)`, `styles.css:546`: `4px`).
pub(crate) const TURN_WORK_BLOCK_GAP_PX: f32 = spacing::SCAFFOLD_BLOCK_GAP;
/// Worked is the only way back into a folded run. Its caret has the same
/// opacity closed, hovered, focused and open, before the scaffold fade.
pub(crate) const TURN_WORK_CARET_VISIBLE_OPACITY: f32 = 0.8;
/// Letter spacing (`px`) for the `Worked` summary label (`12px * 0.01em`, matching
/// `28e866ada7` `thread/redesign.css:14,1443-1447`, `tokens/type.css:101`).
pub(crate) const TURN_WORK_LABEL_TRACKING_PX: f32 =
    font_size::PORTAL_TYPE_META_SIZE * letter_spacing_em::PORTAL_TRACKING_UI;

/// One `Worked` line: what it says and what its click opens.
pub(crate) struct WorkLine {
    id: SharedString,
    label: SharedString,
    /// Length of the run's only call.
    call_length: Option<String>,
    /// The message or call that keeps the open state.
    owner: String,
    expanded: bool,
}

impl WorkLine {
    /// The line of `run`, which is one of the runs of `messages`.
    pub(crate) fn new(run: &WorkRun, messages: &[TranscriptMessage]) -> Self {
        let owner = run.owner(messages).to_owned();
        let duration = run.seconds(messages);
        let (label, call_length) = if run.mixed {
            (format_worked_label(duration), None)
        } else {
            summary_label(run.calls(messages), duration)
        };
        Self {
            id: format!("turn-work-summary-{}-{owner}", run.start).into(),
            label,
            call_length,
            owner,
            expanded: run.expanded,
        }
    }
}

/// The label of a run's `Worked` line and the length of its only call, if it made one.
///
/// A run that did exactly one thing names it (`turn-work-fold.tsx:640-668`).
pub(crate) fn summary_label<'a>(
    mut calls: impl Iterator<Item = &'a ToolCallItem>,
    duration_s: Option<u64>,
) -> (SharedString, Option<String>) {
    let (Some(only), None) = (calls.next(), calls.next()) else {
        return (format_worked_label(duration_s), None);
    };
    if !only.delegate_rows.is_empty()
        && only
            .delegate_rows
            .iter()
            .all(|r| r.status != DelegateCardStatus::Dispatched)
    {
        let total = only.delegate_rows.len();
        let done = only
            .delegate_rows
            .iter()
            .filter(|r| r.status == DelegateCardStatus::Done)
            .count();
        let label = if done == total {
            plural("assistant.thread.work.tasksComplete", total)
        } else {
            function_signature("assistant.thread.work.tasksFinished")
                .and_then(|sig| sig.split_once("=>"))
                .map(|(_, body)| {
                    body.trim()
                        .replace("{done}", &done.to_string())
                        .replace("{total}", &total.to_string())
                })
        };
        return (label.unwrap_or_default().into(), None);
    }
    let label = only.run_label.clone().filter(|s| !s.trim().is_empty());
    match label {
        Some(label) => (label.into(), only.duration_label.clone()),
        None => (format_worked_label(duration_s), None),
    }
}

pub(crate) fn plural(key: &str, count: usize) -> Option<String> {
    let (_, body) = function_signature(key)?.split_once("=>")?;
    let (one, many) = body.split_once('|')?;
    let form = if count == 1 { one } else { many };
    Some(form.trim().replace("{count}", &count.to_string()))
}

fn parse_relative_age_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed == "now" {
        return Some(0);
    }
    let mult: u64 = match *trimmed.as_bytes().last()? {
        b's' => 1,
        b'm' => 60,
        b'h' => 3_600,
        b'd' => 86_400,
        _ => return None,
    };
    let digits = &trimmed[..trimmed.len() - 1];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(mult)
}

/// Computes elapsed turn-work seconds from the preceding user prompt (when present)
/// through the last message of this stretch (`28e866ada7` `response-group.tsx:303`,
/// `turn-work-fold.tsx:98-120`), preferring exact numeric [`TranscriptMessage::created_at_ms`]
/// timestamps (rounded to nearest second) and falling back to the relative-age strings in
/// [`TranscriptMessage::timestamp`] when fewer than two positive numeric timestamps exist.
///
/// Returns `None` when fewer than two usable timestamps exist or the rounded span is `0`.
pub(crate) fn turn_work_duration_secs(
    messages: &[TranscriptMessage],
    start: usize,
    answer_idx: usize,
) -> Option<u64> {
    let starts_stretch = |m: &TranscriptMessage| {
        m.role == MessageRole::User || crate::turn_facts::is_background_delivery(m)
    };
    let first = if start > 0 && messages.get(start - 1).is_some_and(starts_stretch) {
        start - 1
    } else {
        start
    };
    // A following assistant row can already belong to a different hidden prompt.
    let end = answer_idx.saturating_add(1).min(messages.len());
    if start >= end {
        return None;
    }
    // Prefer the turn's live-measured duration when present (`turn-work-fold.tsx:157`).
    if let Some(measured) = messages[start..end]
        .iter()
        .rev()
        .find_map(|m| m.facts.seconds)
    {
        return Some(measured);
    }
    let mut earliest_ms = messages[first..start]
        .first()
        .and_then(|m| m.created_at_ms)
        .filter(|&ms| ms > 0);
    let mut latest_ms: Option<i64> = None;
    let mut ms_count = usize::from(earliest_ms.is_some());
    for msg in &messages[start..end] {
        for ms in [msg.created_at_ms, msg.completed_at_ms]
            .into_iter()
            .flatten()
            .filter(|&ms| ms > 0)
        {
            earliest_ms = Some(earliest_ms.map_or(ms, |prev| prev.min(ms)));
            latest_ms = Some(latest_ms.map_or(ms, |prev| prev.max(ms)));
            ms_count += 1;
        }
    }
    if ms_count >= 2 {
        let diff_ms = u64::try_from(latest_ms?.checked_sub(earliest_ms?)?).ok()?;
        let elapsed = diff_ms.saturating_add(500) / 1_000;
        return (elapsed > 0).then_some(elapsed);
    }
    let mut oldest_age: Option<u64> = None;
    let mut newest_age: Option<u64> = None;
    let mut count = 0usize;
    for msg in &messages[first..end] {
        if let Some(age) = msg.timestamp.as_deref().and_then(parse_relative_age_secs) {
            oldest_age = Some(oldest_age.map_or(age, |prev| prev.max(age)));
            newest_age = Some(newest_age.map_or(age, |prev| prev.min(age)));
            count += 1;
        }
    }
    if count < 2 {
        return None;
    }
    let elapsed = oldest_age?.checked_sub(newest_age?)?;
    (elapsed > 0).then_some(elapsed)
}

/// Formats elapsed turn-work seconds matching `28e866ada7` `turn-work-fold.tsx:222-238`
/// (`"45s"`, `"2m"`, `"9m 54s"`, `"1h"`, `"1h 2m"`).
pub(crate) fn format_work_duration(total: u64) -> String {
    if total < 60 {
        format!("{total}s")
    } else if total < 3_600 {
        let mins = total / 60;
        let secs = total % 60;
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    } else {
        let hours = total / 3_600;
        let mins = (total % 3_600) / 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

/// Formats the `Worked` / `Worked for {duration}` summary label using `wings-i18n`'s
/// generated `assistant.thread.workedFor` entry (`28e866ada7` `turn-work-fold.tsx:321`).
pub(crate) fn format_worked_label(duration_s: Option<u64>) -> SharedString {
    let Some(seconds) = duration_s else {
        return SharedString::from(strings::ASSISTANT_THREAD_WORKED);
    };
    let formatted = format_work_duration(seconds);
    let text = function_signature("assistant.thread.workedFor")
        .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
        .map_or_else(
            || format!("{} for {formatted}", strings::ASSISTANT_THREAD_WORKED),
            |template| template.replace("{duration}", &formatted),
        );
    SharedString::from(text)
}

/// The disclosure points at the work, even at rest (`styles.css:2692-2695`).
pub(crate) fn build_turn_work_caret(expanded: bool, theme: &Theme) -> Div {
    let chevron = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .opacity(TURN_WORK_CARET_VISIBLE_OPACITY)
        .child(icon(chevron, 12.0, theme.text_tertiary()))
}

/// Resolves the `Worked` summary label ink (`--conversation-scaffold-text`, `64%`
/// `--ui-base` in both modes, `28e866ada7` `scaffold-row.tsx:19-20`, `styles.css:391`).
pub(crate) fn turn_work_label_color(theme: &Theme) -> Hsla {
    theme.token_color(
        "conversation-scaffold-text",
        colors::CONVERSATION_SCAFFOLD_TEXT,
    )
}

const WORK_SUMMARY_GROUP: SharedString = SharedString::new_static("turn-work-summary");

/// Builds the stateful `Worked` disclosure header row carrying `.id(...)` so GPUI allocates
/// `hover_state` and repaints on hover enter/leave in both collapsed and expanded states.
fn build_turn_work_summary_row(
    line: &WorkLine,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let toggle = (!line.owner.is_empty()).then(|| TranscriptAction::ToggleWork(line.owner.clone()));
    let selector = line.id.to_string();
    let duration = line.call_length.as_ref().map(|s| format!("\u{b7} {s}"));
    div()
        .id(ElementId::Name(line.id.clone()))
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_h(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .whitespace_nowrap()
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(turn_work_label_color(theme))
        .opacity(SCAFFOLD_REST_OPACITY)
        .hover(|s| s.opacity(1.0))
        .group_hover(WORK_SUMMARY_GROUP, |s| s.opacity(1.0))
        .cursor_pointer()
        .debug_selector(move || selector)
        .when_some(toggle, |el, action| {
            let name = match &duration {
                Some(length) => format!("{} {length}", line.label).into(),
                None => line.label.clone(),
            };
            el.role(Role::Button)
                .aria_label(name)
                .aria_expanded(line.expanded)
                .focusable()
                .tab_stop(true)
                .focus_visible(|s| s.opacity(1.0))
                .on_click(on_click_action(handler, action))
        })
        .child(TrackedDisplayText::new(
            line.label.clone(),
            TURN_WORK_LABEL_TRACKING_PX,
        ))
        .when_some(duration.as_deref(), |el, length| {
            el.child(build_tool_count_label(length, theme))
        })
        .child(build_turn_work_caret(line.expanded, theme))
}

/// Renders the `Worked` disclosure toggle row of one run of work
/// (`28e866ada7` `turn-work-fold.tsx:318-322`, `scaffold-row.tsx:19-20`,
/// `disclosure-row.tsx:55`, `styles.css:2532-2548`, `thread/redesign.css:1443-1447`).
pub(crate) fn render_turn_work_summary(
    line: &WorkLine,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let row = build_turn_work_summary_row(line, theme, handler);
    // The whole scaffold brightens on hover, but only the label and caret
    // are a button (disclosure-row.tsx). Let the toggle size to its content.
    div()
        .group(WORK_SUMMARY_GROUP)
        .flex()
        .w_full()
        .min_w_0()
        .child(row)
}

/// An assistant message as it is drawn: what folding left of it, and the lines between its calls,
/// each with the place of the call it goes above.
#[derive(Clone, Copy)]
pub(crate) struct DrawnMessage<'a> {
    pub(crate) msg: &'a TranscriptMessage,
    pub(crate) lines: &'a [(usize, WorkLine)],
}

impl<'a> From<&'a TranscriptMessage> for DrawnMessage<'a> {
    fn from(msg: &'a TranscriptMessage) -> Self {
        Self { msg, lines: &[] }
    }
}

impl DrawnMessage<'_> {
    /// Stacks the calls the reader has not closed, and the `Worked` lines among them.
    pub(crate) fn push_calls(
        &self,
        msg_idx: usize,
        body: &mut BlockStack,
        state: &TranscriptState,
        theme: &Theme,
        handler: &ActionHandler,
    ) {
        let calls = &self.msg.tool_calls;
        crate::selection::with_message_scope(
            msg_idx,
            &self.msg.id,
            crate::model::ReplyToAuthor::Assistant,
            false,
            false,
            || {
                for n in 0..=calls.len() {
                    for (_, line) in self.lines.iter().filter(|(at, _)| *at == n) {
                        let row = render_turn_work_summary(line, theme, handler);
                        body.push(BlockKind::Line, row);
                    }
                    let Some(tool) = calls.get(n).filter(|t| !t.dismissed) else {
                        continue;
                    };
                    let row = if let Some(picture) = &tool.picture {
                        crate::picture::render(&tool.id, picture, state, theme, handler)
                    } else if tool.delegate_rows.is_empty() {
                        render_tool_card_with_slots(
                            tool,
                            &state.attachment_images,
                            Some(&state.tool_progress_slots),
                            theme,
                            handler,
                        )
                    } else {
                        render_delegate_card_group(tool, theme, handler)
                    };
                    let row = crate::clock::trailing(tool.clock.as_deref(), theme, row);
                    body.push(tool_kind(tool), row);
                }
            },
        );
    }
}

#[derive(Debug)]
struct ScrollPillInner {
    visible: bool,
    historical: bool,
    session_key: Option<String>,
    bottom_inset_px: f32,
    bottom_pad_px: f32,
    fold_extension_px: f32,
}

impl Default for ScrollPillInner {
    fn default() -> Self {
        Self {
            visible: false,
            historical: false,
            session_key: None,
            bottom_inset_px: SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX,
            bottom_pad_px: 0.0,
            fold_extension_px: 0.0,
        }
    }
}

/// Shared host-side hysteresis latch, session key, and bucketed bottom inset for the
/// floating scroll-to-bottom pill (`scroll-to-bottom-button.tsx:87-92`).
#[derive(Clone, Debug, Default)]
pub struct ScrollPillState(Rc<RefCell<ScrollPillInner>>);

impl ScrollPillState {
    /// A detached page always needs a way back, even when the entire page fits.
    pub fn set_historical(&self, historical: bool) {
        self.0.borrow_mut().historical = historical;
    }

    /// Returns the host override or the live scroll-distance latch.
    pub fn is_visible(&self) -> bool {
        let inner = self.0.borrow();
        inner.historical || inner.visible
    }

    /// Returns the active host-scrolled bottom offset in pixels.
    pub fn bottom_inset_px(&self) -> f32 {
        self.0.borrow().bottom_inset_px
    }

    /// Returns the active sanitized fold extension below the host scroller in pixels.
    pub fn fold_extension_px(&self) -> f32 {
        self.0.borrow().fold_extension_px
    }

    /// Computes Desktop's `8px`-bucketed fold extension (`portal-composer.css:36-39`).
    pub fn fold_extension_for_dock(dock_h: f32, surface_h: f32) -> f32 {
        scroll_pill_fold_extension(dock_h, surface_h)
    }

    /// Returns the signed `8px`-bucket delta `round(dock_h / 8) * 8 - dock_h`
    /// (`use-composer-metrics.ts:212`, `portal-composer.css:35-39, 53`).
    pub fn dock_bucket_delta_px(&self) -> f32 {
        self.0.borrow().bottom_inset_px + SCROLL_TO_BOTTOM_FADE_TRIM_PX
    }

    /// Stores and returns non-negative host scroller bottom padding so
    /// [`Self::update_visible`] measures distance to the padded scroll bottom.
    pub fn sync_bottom_pad(&self, enabled: bool) -> f32 {
        let mut inner = self.0.borrow_mut();
        let delta = inner.bottom_inset_px + SCROLL_TO_BOTTOM_FADE_TRIM_PX;
        let pad = if enabled { delta.max(0.0) } else { 0.0 };
        inner.bottom_pad_px = pad;
        pad
    }

    /// Clears the visibility latch without changing the tracked session or inset.
    pub fn hide(&self) {
        let mut inner = self.0.borrow_mut();
        inner.visible = false;
        inner.historical = false;
    }

    /// Resets visibility, session identity, inset, and fold extension back to defaults.
    pub fn reset(&self) {
        *self.0.borrow_mut() = ScrollPillInner::default();
    }

    /// Resets the visibility latch when `session_key` changes; returns `true` if changed.
    pub fn sync_session(&self, session_key: Option<&str>) -> bool {
        let mut inner = self.0.borrow_mut();
        if inner.session_key.as_deref() == session_key {
            return false;
        }
        inner.session_key = session_key.map(str::to_owned);
        inner.historical = false;
        inner.visible = false;
        true
    }

    /// Records measured dock height and returns `true` when the bucketed inset shifts `> 0.5px`.
    pub fn record_dock_height(&self, height_px: f32) -> bool {
        if !height_px.is_finite() || height_px <= 0.0 {
            return false;
        }
        let next = scroll_pill_bottom_inset(height_px);
        let mut inner = self.0.borrow_mut();
        if (inner.bottom_inset_px - next).abs() <= 0.5 {
            return false;
        }
        inner.bottom_inset_px = next;
        true
    }

    /// Records fold extension (sanitized finite `> 0`, else `0`); returns `true` on `> 0.5px` shift.
    pub fn record_fold_extension(&self, extension_px: f32) -> bool {
        let next = sanitize_fold_extension(extension_px);
        let mut inner = self.0.borrow_mut();
        if (inner.fold_extension_px - next).abs() <= 0.5 {
            return false;
        }
        inner.fold_extension_px = next;
        true
    }

    /// Sets the active visibility latch for `distance_from_bottom`.
    pub fn update_visible(&self, distance_from_bottom: f32) -> bool {
        let mut inner = self.0.borrow_mut();
        if inner.historical {
            return true;
        }
        let distance = distance_from_bottom + inner.bottom_pad_px;
        inner.visible = resolve_scroll_pill_visible(distance, inner.visible);
        inner.visible
    }
}

#[test]
fn history_does_not_feed_the_live_scroll_pill_latch() {
    let pill = ScrollPillState::default();
    pill.set_historical(true);
    assert!(pill.update_visible(0.0) && pill.is_visible());
    assert!(pill.update_visible(100.0));
    pill.set_historical(false);
    assert!(!pill.update_visible(30.0));
    assert!(pill.update_visible(100.0));
    pill.set_historical(true);
    assert!(pill.update_visible(0.0));
    pill.set_historical(false);
    assert!(pill.update_visible(30.0));
    pill.set_historical(true);
    assert!(pill.sync_session(Some("other")));
    assert!(!pill.update_visible(0.0));
}

#[cfg(test)]
#[path = "turn_work_tests.rs"]
mod tests;
