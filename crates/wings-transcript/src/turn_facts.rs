//! What the host knows about a message beyond its text, and the marks drawn from it.

use std::collections::{HashMap, HashSet};
use wings_ui::scale::px;

use gpui::{
    Div, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::saved_job::JobState;
use crate::wait_status::tabular_nums;

/// The button a prompt offers besides Reply, Edit and Copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PromptControl {
    #[default]
    None,
    /// Its turn is running.
    Stop,
    /// The conversation can be cut back to it.
    Restore,
}

/// How a reply ended when it did not simply finish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReplyEnd {
    #[default]
    Finished,
    Stopped,
    /// Stopped only to go on by itself.
    Continuing,
}

/// The Read aloud button of a reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadAloud {
    /// Not offered.
    #[default]
    Off,
    Ready,
    /// Something else is being said.
    Blocked,
    Preparing,
    Speaking,
}

/// Facts the host sets on each message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TurnFacts {
    pub control: PromptControl,
    pub end: ReplyEnd,
    pub read_aloud: ReadAloud,
    /// How long the turn took, on its last reply.
    pub seconds: Option<u64>,
    /// The reply is one of several in its response.
    pub in_group: bool,
    /// The stored row says the turn was stopped here.
    pub interrupted: bool,
    /// The gateway can cut the conversation at this prompt.
    pub rewindable: bool,
    /// The prompt is open in the editor.
    pub editing: bool,
    /// The prompt shows all its lines.
    pub whole: bool,
    /// Prompts scroll away with their reply instead of staying at the top.
    pub unpinned: bool,
    /// The prompt offers the pin button.
    pub offer_pin: bool,
    /// True when this reply belongs to a turn started by a delivered background result
    /// rather than a user prompt (so Refresh and Retry stay off).
    pub answers_delivered: bool,
}

/// `chat/activity-timer.ts:31` `formatElapsed`.
pub(crate) fn format_elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

fn duration_tooltip(elapsed: &str) -> String {
    let body = function_signature("assistant.thread.turnDuration")
        .and_then(|sig| sig.split_once("=>"))
        .map_or("{duration}", |(_, body)| body.trim());
    body.replace("{duration}", elapsed)
}

/// The turn's length at the start of the reply footer, always on screen
/// (`assistant-message.tsx:1590-1598`).
pub(crate) fn turn_duration(prefix: &str, seconds: u64, theme: &Theme) -> impl IntoElement {
    let (elapsed, tip_theme) = (format_elapsed(seconds), *theme);
    let tip = SharedString::from(duration_tooltip(&elapsed));
    div()
        .id(ElementId::Name(format!("{prefix}-turn-duration").into()))
        .flex_none()
        .px(px(2.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(20.0))
        .font_weight(Theme::weight_regular())
        .font_features(tabular_nums())
        .text_color(theme.text_tertiary())
        .aria_label(tip.clone())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            tooltip_view(tip.clone(), tip_theme, cx)
        })
        .debug_selector(|| "aui_turn-duration".to_owned())
        .child(SharedString::from(format!("⏱ {elapsed}")))
}

/// "Response stopped" or "Continuing…" below the reply (`assistant-message.tsx:411-452`).
pub(crate) fn reply_end_mark(end: ReplyEnd, theme: &Theme) -> Option<Div> {
    let color = theme.text_tertiary();
    let (glyph, label) = match end {
        ReplyEnd::Finished => return None,
        ReplyEnd::Stopped => (
            icon(Icon::Stop, 12.0, color),
            strings::ASSISTANT_THREAD_RESPONSE_STOPPED,
        ),
        ReplyEnd::Continuing => (
            spinner(12.0, color),
            strings::ASSISTANT_THREAD_RESPONSE_CONTINUING,
        ),
    };
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .pt(px(4.0))
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(16.0))
            .text_color(color)
            .debug_selector(|| "aui_assistant-message-stopped".to_owned())
            .child(glyph)
            .child(label),
    )
}

fn has_words(m: &TranscriptMessage) -> bool {
    m.error_card.is_none() && !m.content.trim().is_empty()
}

/// The messages of the response `idx` belongs to: everything between two prompts.
fn response(messages: &[TranscriptMessage], idx: usize) -> std::ops::Range<usize> {
    let part = |m: &TranscriptMessage| m.role == MessageRole::Assistant;
    let start = messages[..idx].iter().rposition(|m| !part(m));
    let end = messages[idx..].iter().position(|m| !part(m));
    start.map_or(0, |i| i + 1)..end.map_or(messages.len(), |i| idx + i)
}

/// The whole response around message `id`, its replies joined by a blank line.
pub fn full_response(messages: &[TranscriptMessage], id: &str) -> Option<String> {
    let idx = messages
        .iter()
        .position(|m| m.id == id && m.role == MessageRole::Assistant)?;
    let parts = &messages[response(messages, idx)];
    let texts: Vec<&str> = parts
        .iter()
        .filter(|m| has_words(m))
        .map(|m| m.content.trim())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// What the host knows about the open chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptUi {
    /// A turn is running.
    pub busy: bool,
    /// Prompts may be cut back to: the chat is online and this window may write to it.
    pub writable: bool,
    /// The newest reply was stopped only to go on by itself.
    pub continuing: bool,
    /// Length of the turn a prompt started, by message id.
    pub seconds: HashMap<String, u64>,
    /// Replies can be read aloud here.
    pub can_read: bool,
    /// Something else is being said.
    pub blocked: bool,
    /// The reply being read aloud.
    pub reading: Option<(String, ReadAloud)>,
    /// What is known about the jobs this chat saved without asking, by job id.
    pub jobs: HashMap<String, JobState>,
    /// The prompt open in the editor.
    pub editing: Option<String>,
    /// Prompts shown in full because they cannot be edited.
    pub opened: HashSet<String>,
    pub unpinned: bool,
    /// The window is narrow, where a pinned prompt takes the most room.
    pub narrow: bool,
}

impl PromptUi {
    fn read_aloud(&self, id: &str) -> ReadAloud {
        match &self.reading {
            _ if !self.can_read => ReadAloud::Off,
            Some((reading, state)) if reading == id => *state,
            Some(_) => ReadAloud::Blocked,
            None if self.blocked => ReadAloud::Blocked,
            None => ReadAloud::Ready,
        }
    }
}

impl TranscriptState {
    /// Works the facts out again from [`Self::prompt_ui`]. Returns true when one changed.
    pub fn refresh_facts(&mut self) -> bool {
        let chat = &self.prompt_ui;
        self.messages
            .update_rows(|messages, changed| sync_facts(messages, chat, changed))
    }
}

/// True for a system notice representing an async background delivery that starts a new response
/// stretch (`response-group.tsx:37-42, 320-322`).
pub(crate) fn is_background_delivery(msg: &TranscriptMessage) -> bool {
    msg.role == MessageRole::System
        && matches!(
            msg.notice_kind.as_deref(),
            Some("async_delegation_complete" | "process_complete" | "internal_notification")
        )
}

/// True for a row that opens a turn: a user prompt or a delivered background result notice.
pub fn is_turn_start(msg: &TranscriptMessage) -> bool {
    msg.role == MessageRole::User || is_background_delivery(msg)
}

/// True when the message at `index` answers a delivered background result rather than a user prompt.
pub fn answers_delivered_result_at(messages: &[TranscriptMessage], index: usize) -> bool {
    let Some(before) = messages.get(..index) else {
        return false;
    };
    for msg in before.iter().rev() {
        if msg.role == MessageRole::User {
            return false;
        }
        if is_background_delivery(msg) {
            return true;
        }
    }
    false
}

/// Works out chat-dependent facts, reporting each row that changed.
fn sync_facts(messages: &mut [TranscriptMessage], chat: &PromptUi, mark: &mut dyn FnMut(usize)) {
    let last_prompt = messages.iter().rposition(|m| m.role == MessageRole::User);
    let last = messages.len().saturating_sub(1);
    let (mut seconds, mut words, mut in_delivered) = (None, 0, false);
    for i in 0..messages.len() {
        let mut changed = false;
        for job in &mut messages[i].saved_jobs {
            let state = chat.jobs.get(&job.id).copied().unwrap_or_default();
            changed |= std::mem::replace(&mut job.state, state) != state;
        }
        let next_is_reply = messages
            .get(i + 1)
            .is_some_and(|m| m.role == MessageRole::Assistant);
        let msg = &messages[i];
        let mut facts = TurnFacts {
            interrupted: msg.facts.interrupted,
            rewindable: msg.facts.rewindable,
            ..TurnFacts::default()
        };
        match msg.role {
            MessageRole::User => {
                in_delivered = false;
                seconds = chat.seconds.get(&msg.id).copied();
                words = 0;
                facts.editing = chat.editing.as_deref() == Some(msg.id.as_str());
                facts.whole = chat.unpinned || chat.opened.contains(&msg.id);
                facts.unpinned = chat.unpinned;
                facts.offer_pin = chat.unpinned || chat.narrow;
                facts.control = if chat.busy && last_prompt == Some(i) {
                    PromptControl::Stop
                } else if chat.writable
                    && facts.rewindable
                    && (has_words(msg) || !msg.attachments.is_empty())
                {
                    PromptControl::Restore
                } else {
                    PromptControl::None
                };
            }
            MessageRole::System => {
                words = 0;
                if is_background_delivery(msg) {
                    in_delivered = true;
                }
                seconds = is_background_delivery(msg)
                    .then(|| chat.seconds.get(&msg.id).copied())
                    .flatten();
            }
            MessageRole::Assistant => {
                facts.answers_delivered = in_delivered;
                words += usize::from(has_words(msg));
                let running = msg.turn_live || (chat.busy && i == last);
                if !next_is_reply && !running {
                    facts.seconds = seconds.map(|s| s.max(1));
                    facts.end = if chat.continuing && i == last {
                        ReplyEnd::Continuing
                    } else if msg.facts.interrupted {
                        ReplyEnd::Stopped
                    } else {
                        ReplyEnd::Finished
                    };
                }
                facts.in_group = words > 1;
                if has_words(msg) && !msg.streaming {
                    facts.read_aloud = chat.read_aloud(&msg.id);
                }
            }
        }
        changed |= messages[i].facts != facts;
        messages[i].facts = facts;
        if changed {
            mark(i);
        }
    }
}

#[cfg(test)]
#[path = "turn_facts_tests.rs"]
mod tests;
