//! Staged wait-row status copy, model display label, prolonged orbit-spinner
//! selection, and elapsed activity timer formatting for the transcript wait row.
//!
//! Mirrors Hermes Desktop `turn-activity.ts:84-88, 130-172`, `status.tsx:62-73,
//! 247-256, 279-332`, `activity-timer.ts:29-35`, and Portal styling in
//! `thread/redesign.css:1605-1626`.

use std::sync::{Arc, LazyLock};
use wings_ui::scale::px;

use gpui::{
    Div, ElementId, FontFeatures, InteractiveElement, ParentElement, SharedString, Styled, Svg,
    div, relative,
};
use wings_i18n::generated::{function_signature, strings};
use wings_tokens::generated::{font_size, opacity, spacing};
use wings_ui::Theme;
use wings_ui::icon::orbit_spinner;

use crate::cards::{
    STATUS_SPINNER_PX, WAIT_ROW_MIN_HEIGHT_PX, build_status_glyph_cell, build_wait_label,
    build_wait_spinner,
};

/// Seconds before initial TTFT clarifies that we are waiting for the first token.
pub const TTFT_FIRST_TOKEN_S: u64 = 10;

/// Seconds before hidden thinking or post-tool pause shifts to a sustained-wait message.
pub const SUSTAINED_WAIT_S: u64 = 25;

/// Seconds before any unnamed wait acknowledges that the model is taking longer than usual.
pub const LONG_WAIT_S: u64 = 45;

/// Fixed label displayed while auto-compaction runs (Hermes Desktop `status.tsx:63`,
/// decoupled from backend status text and not defined in `wings-i18n`).
pub const COMPACTION_LABEL: &str = "Summarizing thread";

/// Unnamed wait phase shown while a turn is busy without a narrating tool call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WaitPhaseKind {
    /// Initial wait before the first token arrives.
    #[default]
    Ttft,
    /// Model is reasoning while reasoning disclosure is hidden.
    HiddenThinking,
    /// Pause immediately following a settled tool call.
    AfterTool,
    /// Other unnamed busy gap during a turn.
    Gap,
}

/// State driving the transcript streaming and tail wait row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitRowModel {
    /// Formatted display name of the active session model, if any.
    pub model_display: Option<String>,
    /// Whole seconds elapsed for the displayed activity timer (turn or gap).
    pub elapsed_s: u64,
    /// Whole seconds elapsed since hidden thinking began (used for [`WaitPhaseKind::HiddenThinking`]).
    pub thinking_elapsed_s: u64,
    /// Active unnamed wait phase when no named wait overrides the row.
    pub kind: WaitPhaseKind,
    /// Whether auto-compaction is running (highest named-wait priority).
    pub compacting: bool,
    /// Optional present-participle verb while drafting a tool call.
    pub drafting_verb: Option<String>,
    /// Optional provider wait message (outranked only by `compacting`).
    pub provider_wait: Option<String>,
    /// No row yet: the turn only just went quiet, or it waits on the reader.
    pub settling: bool,
    /// The turn went quiet with text or a thought on screen, so the row shows below it.
    pub stalled: bool,
    /// Subagents still running while the chat itself is idle.
    pub resume_count: usize,
}

impl WaitRowModel {
    /// True when no clock runs, though the row may still say the chat will resume.
    pub fn is_idle(&self) -> bool {
        let resume_count = self.resume_count;
        let idle = Self {
            resume_count,
            ..Self::default()
        };
        *self == idle
    }

    /// Returns the first non-blank trimmed provider wait text, preferring
    /// `self.provider_wait` over `fallback`.
    pub(crate) fn effective_provider_wait<'a>(
        &'a self,
        fallback: Option<&'a str>,
    ) -> Option<&'a str> {
        trimmed_non_empty(self.provider_wait.as_deref()).or_else(|| trimmed_non_empty(fallback))
    }
}

/// Resolved status line and prolonged-wait flag for an unnamed turn wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitStatus {
    /// Status copy rendered beside the wait spinner.
    pub label: String,
    /// `true` once the relevant phase duration reaches [`LONG_WAIT_S`].
    pub prolonged: bool,
}

/// Selected label payload after applying named-wait precedence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WaitRowContent<'a> {
    /// Auto-compaction label ([`COMPACTION_LABEL`]).
    Compacting(&'static str),
    /// Trimmed provider wait string (may hold a structured local model-load prefix).
    ProviderWait(&'a str),
    /// Trimmed tool-drafting present-participle verb.
    Drafting(&'a str),
    /// Staged unnamed wait status from [`resolve_wait_status`].
    Staged(WaitStatus),
}

/// Fully resolved wait-row presentation derived from [`WaitRowModel`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedWaitRow<'a> {
    /// Winning label content in priority order.
    pub(crate) content: WaitRowContent<'a>,
    /// `true` when `compacting`, `provider_wait`, or `drafting_verb` is active.
    pub(crate) has_named_wait: bool,
    /// `true` when the underlying unnamed wait phase is prolonged (`>= LONG_WAIT_S`).
    pub(crate) prolonged: bool,
    /// Formatted elapsed timer text appended after the label.
    pub(crate) timer_text: String,
}

impl ResolvedWaitRow<'_> {
    /// Returns `true` when the leading glyph switches from `spinner` to `orbit_spinner`.
    pub(crate) const fn use_orbit(&self) -> bool {
        !self.has_named_wait && self.prolonged
    }
}

fn trimmed_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn format_model_template(key: &str, model: &str, fallback: &str) -> String {
    function_signature(key)
        .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
        .map_or_else(
            || fallback.to_owned(),
            |template| template.replace("{model}", model),
        )
}

/// Resolves truthful staged status copy for an unnamed turn wait
/// (`turn-activity.ts:130-172`).
///
/// Blank `model_name` values fall back to model-less `wings-i18n` copy.
pub fn resolve_wait_status(kind: WaitPhaseKind, elapsed_s: u64, model_name: &str) -> WaitStatus {
    let model = model_name.trim();
    let prolonged = elapsed_s >= LONG_WAIT_S;

    if kind == WaitPhaseKind::HiddenThinking {
        let label = if elapsed_s >= SUSTAINED_WAIT_S {
            strings::ASSISTANT_THREAD_STILL_THINKING
        } else {
            strings::ASSISTANT_THREAD_THINKING
        };
        return WaitStatus {
            label: label.to_owned(),
            prolonged,
        };
    }

    if prolonged {
        let label = if model.is_empty() {
            strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE.to_owned()
        } else {
            format_model_template(
                "assistant.thread.waitingSlowModel",
                model,
                strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE,
            )
        };
        return WaitStatus {
            label,
            prolonged: true,
        };
    }

    if kind == WaitPhaseKind::Ttft {
        let label = if elapsed_s >= TTFT_FIRST_TOKEN_S && !model.is_empty() {
            format_model_template(
                "assistant.thread.waitingFirstToken",
                model,
                strings::ASSISTANT_THREAD_WAITING_FOR_RESPONSE,
            )
        } else if !model.is_empty() {
            format_model_template(
                "assistant.thread.waitingForModel",
                model,
                strings::ASSISTANT_THREAD_WAITING_FOR_RESPONSE,
            )
        } else {
            strings::ASSISTANT_THREAD_WAITING_FOR_RESPONSE.to_owned()
        };
        return WaitStatus {
            label,
            prolonged: false,
        };
    }

    if kind == WaitPhaseKind::AfterTool && elapsed_s < SUSTAINED_WAIT_S {
        return WaitStatus {
            label: strings::ASSISTANT_THREAD_REVIEWING_TOOL_OUTPUT.to_owned(),
            prolonged: false,
        };
    }

    let label = if model.is_empty() {
        strings::ASSISTANT_THREAD_RESPONSE_CONTINUING.to_owned()
    } else {
        format_model_template(
            "assistant.thread.continuingWithModel",
            model,
            strings::ASSISTANT_THREAD_RESPONSE_CONTINUING,
        )
    };
    WaitStatus {
        label,
        prolonged: false,
    }
}

/// Formats a raw model identifier into its friendly one-line display label
/// (for example `"anthropic/claude-opus-4-6"` becomes `"Opus 4.6"`), returning
/// `"No model"` for blank input.
///
/// Reuses [`wings_protocol::core::model_label::display_model_name`] so the wait
/// row matches the composer model pill and effort menu.
pub fn display_model_name(model: &str) -> String {
    wings_protocol::core::model_label::display_model_name(model)
}

/// Formats an elapsed duration in whole seconds matching Hermes Desktop
/// `activity-timer.ts:29-35` (`"0s"`, `"17s"`, `"59s"`, `"1:00"`, `"1:05"`).
pub fn format_elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Cached `tnum=1` OpenType feature set for tabular timer and percent digits.
pub(crate) fn tabular_nums() -> FontFeatures {
    static FEATURES: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&FEATURES))
}

/// Applies named-wait priority (`compacting` > `provider_wait` > `drafting_verb`
/// > [`resolve_wait_status`]) and derives prolonged orbit-spinner and timer text.
pub(crate) fn resolve_wait_row<'a>(
    wait: &'a WaitRowModel,
    fallback_provider_wait: Option<&'a str>,
) -> ResolvedWaitRow<'a> {
    let status_elapsed = match wait.kind {
        WaitPhaseKind::HiddenThinking => wait.thinking_elapsed_s,
        WaitPhaseKind::Ttft | WaitPhaseKind::AfterTool | WaitPhaseKind::Gap => wait.elapsed_s,
    };
    let model_name = wait.model_display.as_deref().unwrap_or("");
    let status = resolve_wait_status(wait.kind, status_elapsed, model_name);
    let prolonged = status.prolonged;
    let (content, has_named_wait) = if wait.compacting {
        (WaitRowContent::Compacting(COMPACTION_LABEL), true)
    } else if let Some(pw) = wait.effective_provider_wait(fallback_provider_wait) {
        (WaitRowContent::ProviderWait(pw), true)
    } else if let Some(verb) = trimmed_non_empty(wait.drafting_verb.as_deref()) {
        (WaitRowContent::Drafting(verb), true)
    } else {
        (WaitRowContent::Staged(status), false)
    };
    ResolvedWaitRow {
        content,
        has_named_wait,
        prolonged,
        timer_text: format_elapsed(wait.elapsed_s),
    }
}

/// Wait-row leading glyph (`status.tsx:69-73`, `thread/redesign.css:1605-1611`):
/// arc `spinner` by default, switching to `orbit_spinner` when `prolonged`.
pub(crate) fn build_wait_glyph(theme: &Theme, prolonged: bool) -> Svg {
    if prolonged {
        orbit_spinner(STATUS_SPINNER_PX, theme.text_brand())
    } else {
        build_wait_spinner(theme)
    }
}

fn build_activity_timer_el(text: String, theme: &Theme) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .font_family(wings_ui::faces::signal())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(1.0))
        .font_features(tabular_nums())
        .text_color(theme.text_brand())
        .debug_selector(|| "transcript-activity-timer".to_owned())
        .child(SharedString::from(text))
}

/// Builds the wait-row elapsed timer element matching Portal
/// `thread/redesign.css:1619-1626` (`--portal-font-signal`,
/// `--portal-type-meta-size`, `tabular-nums`, `--portal-text-brand`).
///
/// The enclosing wait row carries `portal-text-quiet-opacity`, so the accent ink
/// reads muted at rest and lifts to full opacity on hover without double-dimming.
pub fn build_activity_timer_text(seconds: u64, theme: &Theme) -> Div {
    build_activity_timer_el(format_elapsed(seconds), theme)
}

/// Builds the streaming wait row container (`thread/redesign.css:1560-1626`).
pub(crate) fn build_wait_row_element(
    theme: &Theme,
    wait: &WaitRowModel,
    fallback_provider_wait: Option<&str>,
    render_provider_wait: impl FnOnce(&str, &Theme) -> Div,
) -> Div {
    let quiet = opacity("portal-text-quiet-opacity")
        .map(|pair| theme.scalar(pair))
        .unwrap_or(0.6);
    let resolved = resolve_wait_row(wait, fallback_provider_wait);
    let use_orbit = resolved.use_orbit();
    let timer_text = resolved.timer_text;
    let label = match resolved.content {
        WaitRowContent::Compacting(text) | WaitRowContent::Drafting(text) => {
            build_wait_label(text, theme)
        }
        WaitRowContent::ProviderWait(text) => render_provider_wait(text, theme),
        WaitRowContent::Staged(status) => build_wait_label(status.label, theme),
    };
    let mut row = div()
        .flex()
        .items_center()
        .min_w_0()
        .max_w_full()
        .min_h(px(WAIT_ROW_MIN_HEIGHT_PX))
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .font_weight(Theme::weight_regular())
        .opacity(quiet)
        .hover(|s| s.opacity(1.0))
        .debug_selector(|| "transcript-streaming-cursor".to_owned())
        .child(build_status_glyph_cell(build_wait_glyph(theme, use_orbit)))
        .child(label)
        .child(build_activity_timer_el(timer_text, theme));
    // Preserve `-> Div` for `wait_anim::build_wait_row` while persisting GPUI hover state.
    row.interactivity().element_id = Some(ElementId::Name(SharedString::new_static(
        "transcript-wait-row",
    )));
    row
}

#[cfg(test)]
#[path = "wait_status_tests.rs"]
mod tests;

#[cfg(test)]
mod hover_id_tests {
    use super::*;

    #[test]
    fn wait_row_assigns_element_id_for_hover_state() {
        let mut row =
            build_wait_row_element(&Theme::dark(), &WaitRowModel::default(), None, |s, t| {
                build_wait_label(s, t)
            });
        assert_eq!(
            row.interactivity().element_id,
            Some(ElementId::Name(SharedString::new_static(
                "transcript-wait-row"
            )))
        );
    }
}
