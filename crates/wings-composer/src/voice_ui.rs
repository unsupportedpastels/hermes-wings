//! Voice state the composer draws: the conversation strip, live words, and dictation controls.
//!
//! Matches Desktop `portal-voice-strip.tsx`, `portal-dictation-transcript.tsx` and
//! `portal-composer.css` (`.portal-voice-strip`, `.portal-dictation-transcript`).

use std::sync::OnceLock;

use gpui::{
    AnyElement, BoxShadow, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::{function_signature, strings as s};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::scale::{chat_px, px};

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};
use crate::names::Named;
use crate::toolbar::{render_level_bars, render_level_bars_wide};
use crate::view::{COMPOSER_EDITOR_MAX_HEIGHT_PX, CONTROL_SIZE_PX};

/// Loudness readings kept for the waveform, newest last.
pub const LEVEL_BARS: usize = 22;
const AVATAR_PX: f32 = 32.0;
const HALO_PX: f32 = 3.0;
/// Matches `portal-composer.css:1655-1658` (`.portal-voice-strip[data-muted] ... > .portal-agent-orb`).
const MUTED_OPACITY: f32 = 0.55;

type AgentOrbFn = fn(&str, f32, &Theme) -> Div;
static AGENT_ORB_FN: OnceLock<AgentOrbFn> = OnceLock::new();

/// Registers the circular `AgentOrb` renderer used by the voice conversation strip
/// (`portal-voice-strip.tsx:193`), avoiding a lateral dependency on `wings-overview`.
pub fn set_agent_orb_renderer(f: AgentOrbFn) {
    let _ = AGENT_ORB_FN.set(f);
}

/// Where a conversation is in its loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TalkStatus {
    /// Between turns, or waiting for the microphone.
    #[default]
    Idle,
    Listening,
    Transcribing,
    Thinking,
    Speaking,
}

/// Voice controls that are not the dictation switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceAction {
    ToggleTalk,
    ToggleMute,
    EndTalk,
    CancelDictation,
    SendDictation,
}

/// A running conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TalkUi {
    pub agent: String,
    pub status: TalkStatus,
    pub muted: bool,
    /// The microphone is open right now.
    pub mic_open: bool,
}

/// Why the active voice conversation cannot speak replies (`store/voice-speech-failure.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechFailureKind {
    /// No TTS voice is configured for this agent (shows the `Voice settings` link).
    Unavailable,
    /// Provider rejected the API key (HTTP 401/403 or invalid-key error).
    Key,
    /// Any other TTS / playback failure.
    Other,
}

/// Inline alert shown inside the voice conversation strip (`voice-speech-failure-notice.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFailureUi {
    pub kind: SpeechFailureKind,
    /// Display name of the TTS provider when known (e.g. `"ElevenLabs"`).
    pub provider: Option<String>,
    /// Redacted error detail shown in the tooltip for `Key` / `Other`.
    pub detail: String,
}

impl SpeechFailureUi {
    /// Creates the `unavailable` failure shown when no usable TTS voice is configured.
    pub fn unavailable() -> Self {
        Self {
            kind: SpeechFailureKind::Unavailable,
            provider: None,
            detail: String::new(),
        }
    }
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let left_ok = pos == 0 || !is_word(bytes[pos - 1]);
        let right = pos + needle.len();
        let right_ok = right == bytes.len() || !is_word(bytes[right]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + needle.len();
    }
    false
}

/// Classifies a sanitized TTS failure string into Desktop's provider + reason shape
/// (`lib/voice-speech-failure.ts:7-42`).
pub fn classify_speech_failure(detail: &str) -> SpeechFailureUi {
    let lower = detail.to_ascii_lowercase();
    let provider = if lower.contains("elevenlabs") {
        Some("ElevenLabs")
    } else if lower.contains("openai") {
        Some("OpenAI")
    } else if lower.contains("deepinfra") {
        Some("DeepInfra")
    } else if contains_word(&lower, "xai") || lower.contains("grok") {
        Some("xAI")
    } else if lower.contains("gemini") || lower.contains("google") {
        Some("Gemini")
    } else if lower.contains("minimax") {
        Some("MiniMax")
    } else if lower.contains("mistral") {
        Some("Mistral")
    } else if contains_word(&lower, "edge") {
        Some("Edge")
    } else {
        None
    };
    let key_rejected = contains_word(&lower, "401")
        || contains_word(&lower, "403")
        || lower.contains("invalid_api_key")
        || lower.contains("invalid api key")
        || lower.contains("incorrect api key")
        || lower.contains("unauthorized")
        || lower.contains("unauthorised")
        || lower.contains("invalid_key")
        || lower.contains("invalidkey")
        || lower.contains("api key is invalid")
        || lower.contains("api key invalid")
        || lower.contains("api key is missing")
        || lower.contains("api key missing");
    SpeechFailureUi {
        kind: if key_rejected {
            SpeechFailureKind::Key
        } else {
            SpeechFailureKind::Other
        },
        provider: provider.map(str::to_owned),
        detail: detail.to_owned(),
    }
}

/// Formats the localized user-facing message for a [`SpeechFailureUi`].
pub fn speech_failure_message(failure: &SpeechFailureUi) -> String {
    if failure.kind == SpeechFailureKind::Unavailable {
        return s::NOTIFICATIONS_VOICE_SPEECH_UNAVAILABLE.to_owned();
    }
    let provider = failure
        .provider
        .as_deref()
        .unwrap_or(s::NOTIFICATIONS_VOICE_SPEECH_PROVIDER_UNKNOWN);
    match failure.kind {
        SpeechFailureKind::Key => wings_i18n::templates::speech_key_rejected(provider),
        SpeechFailureKind::Other | SpeechFailureKind::Unavailable => {
            wings_i18n::templates::speech_failed(provider)
        }
    }
}

/// Voice state projected by the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceUi {
    pub talk: Option<TalkUi>,
    /// Words recognized so far in the current recording.
    pub words: String,
    /// Recent loudness, `0..=255`, newest last.
    pub levels: Vec<u8>,
    /// This computer cannot record, so voice controls are off.
    pub unavailable: bool,
    /// Inline speech-failure alert while a voice conversation cannot speak replies.
    pub speech_failure: Option<SpeechFailureUi>,
}

impl VoiceUi {
    /// Adds one loudness reading (`0.0..=1.0`).
    pub fn push_level(&mut self, level: f32) {
        self.levels.push((level.clamp(0.0, 1.0) * 255.0) as u8);
        let extra = self.levels.len().saturating_sub(LEVEL_BARS);
        self.levels.drain(..extra);
    }
}

fn named(key: &str, agent: &str) -> String {
    function_signature(key)
        .and_then(|sig| sig.split_once("=>"))
        .map_or_else(String::new, |(_, body)| {
            body.trim().replace("{agent}", agent)
        })
}

/// The spoken state shown in the strip.
pub(crate) fn talk_label(talk: &TalkUi) -> String {
    if talk.muted {
        return named("composer.hermesMuted", &talk.agent);
    }
    match talk.status {
        TalkStatus::Speaking => named("composer.hermesTalking", &talk.agent),
        TalkStatus::Thinking => s::COMPOSER_THINKING.to_owned(),
        TalkStatus::Transcribing => s::COMPOSER_TRANSCRIBING.to_owned(),
        // "Listening" is only true once the microphone is open.
        _ if talk.mic_open => named("composer.hermesListening", &talk.agent),
        _ => s::COMMON_CONNECTING.to_owned(),
    }
}

/// The muted caption that grows as words are recognized.
pub(crate) fn render_live_words(words: &str, theme: &Theme) -> Option<AnyElement> {
    let words = words.trim();
    (!words.is_empty()).then(|| {
        div()
            .id("composer-live-words")
            .debug_selector(|| "portal-dictation-transcript".to_owned())
            .w_full()
            .min_w_0()
            .max_h(px(COMPOSER_EDITOR_MAX_HEIGHT_PX))
            .overflow_y_scroll()
            .pt(px(4.0))
            .px(px(8.0))
            .pb(px(2.0))
            .italic()
            .text_color(theme.text_secondary())
            .text_size(chat_px(font_size::PORTAL_TYPE_COMPOSER_SIZE))
            .line_height(chat_px(line_height_px::PORTAL_TYPE_COMPOSER_LINE))
            .child(words.to_owned())
            .into_any_element()
    })
}

fn avatar(talk: &TalkUi, theme: &Theme) -> Div {
    let halo = theme.token_color("portal-raw-voice-halo", colors::PORTAL_RAW_VOICE_HALO);
    let rim = BoxShadow {
        color: theme.border_hairline(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(1.0),
        inset: false,
    };
    let face = if let Some(render_orb) = AGENT_ORB_FN.get() {
        render_orb(&talk.agent, AVATAR_PX, theme)
            .debug_selector(|| "portal-agent-orb".to_owned())
            .shadow(vec![rim])
    } else {
        div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(AVATAR_PX))
            .rounded(px(radius::PORTAL_RADIUS_ROUND))
            .bg(theme.brand())
            .shadow(vec![rim])
            .child(icon(Icon::AudioWaveform, 16.0, theme.text_on_brand()))
    };
    div()
        .flex_none()
        .ml(px(4.0))
        .p(px(HALO_PX))
        .rounded(px(radius::PORTAL_RADIUS_ROUND))
        .when(!talk.muted, |el| el.bg(halo.opacity(0.35)))
        .child(face.when(talk.muted, |el| el.opacity(MUTED_OPACITY)))
}

/// Formats the hover tooltip for a [`SpeechFailureUi`], always exposing the full message
/// (including for `Unavailable`, plus redacted provider detail for `Key` / `Other`).
pub fn speech_failure_tooltip(failure: &SpeechFailureUi) -> String {
    let message = speech_failure_message(failure);
    let tip = failure.detail.trim();
    if failure.kind == SpeechFailureKind::Unavailable || tip.is_empty() {
        message
    } else {
        format!("{message}\n{tip}")
    }
}

fn render_speech_failure(failure: &SpeechFailureUi, theme: &Theme, handler: &ActionHandler) -> Div {
    let message = speech_failure_message(failure);
    let tooltip = speech_failure_tooltip(failure);
    let label = div()
        .id("composer-voice-speech-failure")
        .debug_selector(|| "voice-speech-failure-text".to_owned())
        .min_w_0()
        .max_w_full()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(16.0))
        .text_color(theme.status_danger())
        .named_hoverable(tooltip, false, theme)
        .child(SharedString::from(message));
    let mut row = div()
        .debug_selector(|| "voice-speech-failure".to_owned())
        .w_full()
        .min_w_0()
        .px(px(4.0))
        .pb(px(2.0))
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap_x(px(8.0))
        .gap_y(px(2.0))
        .child(label);
    if failure.kind == SpeechFailureKind::Unavailable {
        let link = div()
            .id("composer-voice-speech-failure-settings")
            .debug_selector(|| "voice-speech-failure-settings".to_owned())
            .flex_none()
            .cursor_pointer()
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(16.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.text_primary())
            .hover(|s| s.underline())
            .named_hoverable(s::COMPOSER_VOICE_SETTINGS, true, theme)
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(handler, ComposerAction::OpenVoiceSettings))
            .child(s::COMPOSER_VOICE_SETTINGS);
        row = row.child(link);
    }
    row
}

/// A conversation in place of the draft editor: who, what it is doing, the meter, Mute and End.
pub(crate) fn render_talk_strip(
    talk: &TalkUi,
    voice: &VoiceUi,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (mute_label, mute_icon) = if talk.muted {
        (s::COMPOSER_UNMUTE_MIC, Icon::MicOff)
    } else {
        (s::COMPOSER_MUTE_MIC, Icon::Mic)
    };
    let mute = icon_button(
        "composer-talk-mute",
        mute_icon,
        16.0,
        CONTROL_SIZE_PX,
        theme,
    )
    .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
    .debug_selector(|| "composer-talk-mute".to_owned())
    .when(talk.muted, |el| el.bg(theme.control_toggled()))
    .named_hoverable(mute_label, true, theme)
    .on_mouse_down(MouseButton::Left, stop_mouse_down)
    .on_click(on_click_action(
        handler,
        ComposerAction::Voice(VoiceAction::ToggleMute),
    ));
    let end = div()
        .id("composer-talk-end")
        .debug_selector(|| "composer-talk-end".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(CONTROL_SIZE_PX))
        .px(px(14.0))
        .rounded(px(radius::PORTAL_RADIUS_ROUND))
        .bg(theme.composer_cta_fill())
        .text_color(theme.composer_cta_ink())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .cursor_pointer()
        .named_hoverable(s::COMPOSER_END_CONVERSATION, true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::Voice(VoiceAction::EndTalk),
        ))
        .child(icon(Icon::Close, 14.0, theme.composer_cta_ink()))
        .child(s::COMPOSER_END_SHORT);
    let controls = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .min_h(px(CONTROL_SIZE_PX))
        .child(avatar(talk, theme))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(4.0))
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_secondary())
                .child(SharedString::from(talk_label(talk))),
        )
        .child(
            render_level_bars(&voice.levels, theme.text_secondary())
                .when(talk.muted || !talk.mic_open, |el| el.opacity(0.45)),
        )
        .child(mute)
        .child(end);
    match voice.speech_failure.as_ref() {
        Some(failure) => div()
            .debug_selector(|| "portal-voice-strip".to_owned())
            .flex()
            .flex_col()
            .gap(px(6.0))
            .w_full()
            .min_w_0()
            .child(controls)
            .child(render_speech_failure(failure, theme, handler)),
        None => controls.debug_selector(|| "portal-voice-strip".to_owned()),
    }
}

/// Standalone dictation strip rendered above a non-main composer such as a group chat room:
/// `×` cancel, live waveform (or `"Transcribing"`), elapsed timer, `■` stop, and `↑` stop-and-send
/// (`portal-dictation-strip.tsx:107-189`). All three buttons are disabled while `transcribing`.
pub fn render_dictation_strip(
    voice: &VoiceUi,
    transcribing: bool,
    elapsed_secs: u64,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let strip_btn = |id: &'static str,
                     sel: &'static str,
                     glyph: Icon,
                     glyph_px: f32,
                     label: &'static str,
                     primary: bool,
                     action: ComposerAction| {
        let mut el = if primary {
            let (bg_h, bg_p) = (theme.brand_hover(), theme.brand_pressed());
            div()
                .id(id)
                .flex_none()
                .size(px(CONTROL_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
                .bg(theme.brand())
                .when(!transcribing, move |b| {
                    b.hover(move |s| s.bg(bg_h)).active(move |s| s.bg(bg_p))
                })
                .child(icon(glyph, glyph_px, theme.text_on_brand()))
        } else {
            icon_button(id, glyph, glyph_px, CONTROL_SIZE_PX, theme)
                .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
        };
        el = el
            .debug_selector(move || sel.to_owned())
            .role(Role::Button)
            .aria_label(label)
            .on_mouse_down(MouseButton::Left, stop_mouse_down);
        if transcribing {
            el.opacity(0.45).cursor_default()
        } else {
            el.cursor_pointer()
                .named_hoverable(label, true, theme)
                .on_click(on_click_action(handler, action))
        }
    };
    let lane = if transcribing {
        div()
            .debug_selector(|| "portal-dictation-processing".to_owned())
            .flex_1()
            .min_w_0()
            .h(px(CONTROL_SIZE_PX))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_secondary())
            .child(icon(Icon::Loader, 14.0, theme.text_secondary()))
            .child(SharedString::new_static(s::COMPOSER_TRANSCRIBING))
    } else {
        div()
            .flex_1()
            .min_w_0()
            .h(px(CONTROL_SIZE_PX))
            .flex()
            .items_center()
            .overflow_hidden()
            .child(render_level_bars_wide(
                &voice.levels,
                112,
                theme.text_secondary(),
            ))
    };
    let timer = format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
    let strip = div()
        .debug_selector(|| "group-room-dictation-strip".to_owned())
        .w_full()
        .min_w_0()
        .min_h(px(CONTROL_SIZE_PX))
        .pb(px(4.0))
        .border_b_1()
        .border_color(theme.border_hairline())
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(strip_btn(
            "room-dictation-cancel",
            "room-dictation-cancel",
            Icon::Close,
            14.0,
            s::COMPOSER_CANCEL_DICTATION,
            false,
            ComposerAction::Voice(VoiceAction::CancelDictation),
        ))
        .child(lane)
        .child(
            div()
                .debug_selector(|| "room-dictation-timer".to_owned())
                .flex_none()
                .px(px(4.0))
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .child(SharedString::from(timer)),
        )
        .child(strip_btn(
            "room-dictation-stop",
            "room-dictation-stop",
            Icon::Square,
            12.0,
            s::COMPOSER_STOP_DICTATION,
            false,
            ComposerAction::ToggleVoice,
        ))
        .child(strip_btn(
            "room-dictation-send",
            "room-dictation-send",
            Icon::Send,
            16.0,
            s::COMPOSER_STOP_AND_SEND,
            true,
            ComposerAction::Voice(VoiceAction::SendDictation),
        ));
    div()
        .debug_selector(|| "group-room-dictation".to_owned())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(render_live_words(&voice.words, theme))
        .child(strip)
}

/// The × beside the mic while dictating.
pub(crate) fn render_cancel_dictation(theme: &Theme, handler: &ActionHandler) -> AnyElement {
    icon_button(
        "composer-dictation-cancel",
        Icon::Close,
        14.0,
        CONTROL_SIZE_PX,
        theme,
    )
    .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
    .debug_selector(|| "composer-dictation-cancel".to_owned())
    .named_hoverable(s::COMPOSER_CANCEL_DICTATION, true, theme)
    .on_mouse_down(MouseButton::Left, stop_mouse_down)
    .on_click(on_click_action(
        handler,
        ComposerAction::Voice(VoiceAction::CancelDictation),
    ))
    .into_any_element()
}

#[cfg(test)]
#[path = "voice_ui_tests.rs"]
mod tests;
