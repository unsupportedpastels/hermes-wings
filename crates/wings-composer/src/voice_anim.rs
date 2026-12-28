//! Animated recording waveform, transcribing spinner, and tooltip helpers for the
//! composer toolbar voice dictation control (`#composer-voice`).
//!
//! Geometry and cadence follow `519585b`:
//! - `apps/desktop/src/app/chat/composer/portal/portal-mic-button.tsx`
//! - `apps/desktop/src/app/chat/composer/portal/portal-mic-waveform.tsx`
//! - `apps/desktop/src/app/redesign/portal-composer.css` (lines 1524–1556)
//! - `apps/desktop/src/app/chat/composer/voice-activity.tsx` (`VoiceLevelBars`)
//!
//! All repeating animations share the 24 Hz present cap established by
//! `wings_ui::icon::spinner` via `Animation::repeat_synced().with_max_fps(24.0)`,
//! and GPUI's `AnimationExt` automatically pauses them at `delta = 0.0` when
//! `reduce_motion` is enabled.

use std::f32::consts::TAU;
use std::time::Duration;
use wings_ui::scale::px;

use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, AppContext, Context, Div, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{duration_ms, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::shortcuts::with_hint;

/// Target compositor present cadence for composer voice animations (matches
/// `wings_ui::icon`'s 24 Hz cap).
pub(crate) const VOICE_ANIM_MAX_FPS: f32 = 24.0;
/// Number of vertical bars inside `PortalMicWaveform` (`portal-mic-waveform.tsx:10`).
pub(crate) const MIC_WAVEFORM_BARS: usize = crate::voice_ui::LEVEL_BARS;
/// Full height of `PortalMicWaveform` (`16px`, `portal-composer.css:1537`).
pub(crate) const MIC_WAVEFORM_HEIGHT_PX: f32 = 16.0;
/// Width and resting dot height of each waveform bar (`2px`, `portal-composer.css:1543-1544`).
pub(crate) const WAVE_BAR_WIDTH_PX: f32 = 2.0;
/// Gap between adjacent waveform bars (`2px`, `4px` pitch, `portal-composer.css:1536`).
pub(crate) const WAVE_BAR_GAP_PX: f32 = 2.0;
/// Leading horizontal margin on `.portal-mic-waveform` (`2px`, `portal-composer.css:1538`).
const WAVE_MARGIN_LEFT_PX: f32 = 2.0;
/// Trailing horizontal margin on `.portal-mic-waveform` (`4px`, `portal-composer.css:1538`).
const WAVE_MARGIN_RIGHT_PX: f32 = 4.0;
/// Normalized level above which a waveform bar switches to full highlight opacity
/// (`HOT_LEVEL = 0.3`, `portal-mic-waveform.tsx:14`).
const WAVE_HOT_LEVEL: f32 = 0.3;
/// Relative opacity for resting/quiet bars below `WAVE_HOT_LEVEL`.
const WAVE_QUIET_OPACITY: f32 = 0.55;
/// Mic glyph size inside the active recording pill (`iconSize.sm` / `14px`,
/// `portal-mic-button.tsx:55`).
pub(crate) const RECORDING_MIC_ICON_SIZE_PX: f32 = 14.0;
/// Leading padding of `.portal-composer-mic[data-dictation='on']` (`10px`,
/// `portal-composer.css:1528`).
pub(crate) const RECORDING_PILL_PAD_LEFT_PX: f32 = 10.0;
/// Trailing padding of `.portal-composer-mic[data-dictation='on']` (`6px`,
/// `portal-composer.css:1528`).
pub(crate) const RECORDING_PILL_PAD_RIGHT_PX: f32 = 6.0;
/// Gap between the mic icon and waveform inside the active recording pill (`4px`,
/// `portal-composer.css:1527`).
const RECORDING_PILL_GAP_PX: f32 = 4.0;
/// Minimum opacity reached by the pulsing mic glyph while recording.
const RECORDING_MIC_OPACITY_MIN: f32 = 0.68;
/// Peak extra brand wash alpha composited inside the active recording pill.
const RECORDING_PULSE_BG_MAX: f32 = 0.10;
/// Size of the inline transcribing spinner glyph (`iconSize.sm` / `14px`).
pub(crate) const TRANSCRIBING_SPINNER_SIZE_PX: f32 = 14.0;
/// Minimum opacity reached by the pulsing transcribing spinner wrapper.
const TRANSCRIBING_OPACITY_MIN: f32 = 0.72;

fn normalize_delta(delta: f32) -> f32 {
    if delta.is_finite() {
        delta.rem_euclid(1.0)
    } else {
        0.0
    }
}

/// Shared repeating, app-clock-synced, 24 Hz-capped animation matching
/// `PORTAL_MOTION_SPIN` (`1200ms`).
pub(crate) fn voice_cycle_animation() -> Animation {
    Animation::new(Duration::from_millis(u64::from(
        duration_ms::PORTAL_MOTION_SPIN,
    )))
    .repeat_synced()
    .with_max_fps(VOICE_ANIM_MAX_FPS)
}

/// Smooth periodic pulse in `0.0..=1.0`, resting at `0.0` for `delta = 0.0` (so
/// `reduce_motion` stays crisp at the neutral end of the cycle) and peaking at `0.5`.
pub(crate) fn pulse_phase(delta: f32) -> f32 {
    let t = normalize_delta(delta);
    (0.5 - 0.5 * (t * TAU).cos()).clamp(0.0, 1.0)
}

/// Extra brand-tinted background alpha pulsing inside the active recording pill.
pub(crate) fn recording_pulse_bg_alpha(delta: f32) -> f32 {
    RECORDING_PULSE_BG_MAX * pulse_phase(delta)
}

/// Opacity of the mic icon inside the active recording pill (`1.0` at rest, dipping to
/// `RECORDING_MIC_OPACITY_MIN` mid-cycle).
pub(crate) fn recording_mic_opacity(delta: f32) -> f32 {
    1.0 - (1.0 - RECORDING_MIC_OPACITY_MIN) * pulse_phase(delta)
}

/// Opacity of the transcribing spinner wrapper (`1.0` at rest, dipping to
/// `TRANSCRIBING_OPACITY_MIN` mid-cycle).
pub(crate) fn transcribing_opacity(delta: f32) -> f32 {
    1.0 - (1.0 - TRANSCRIBING_OPACITY_MIN) * pulse_phase(delta)
}

/// Converts a normalized `level` (`0.0..=1.0`) into a pixel height matching
/// `portal-composer.css:1544` (`calc(2px + var(--wave-level, 0) * 14px)` at `16px`).
pub(crate) fn bar_height_px(level: f32, height_px: f32) -> f32 {
    let clamped_height = if height_px.is_finite() {
        height_px.max(0.0)
    } else {
        0.0
    };
    let min_height = WAVE_BAR_WIDTH_PX.min(clamped_height);
    let clamped_level = if level.is_finite() {
        level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    min_height + clamped_level * (clamped_height - min_height)
}

/// Draws measured loudness, newest on the right: a silent microphone shows resting dots.
pub(crate) fn render_level_bars(levels: &[u8], color: Hsla) -> Div {
    let mut lane = waveform_lane_shell(MIC_WAVEFORM_HEIGHT_PX);
    let pad = MIC_WAVEFORM_BARS.saturating_sub(levels.len());
    let newest = levels
        .iter()
        .skip(levels.len().saturating_sub(MIC_WAVEFORM_BARS));
    for &raw in std::iter::repeat_n(&0, pad).chain(newest) {
        let level = f32::from(raw) / 255.0;
        lane = lane.child(wave_bar(level, color));
    }
    lane
}

/// Draws measured loudness padded on the left with resting dots to `count` bars, filling a wide
/// dictation lane and clipping oldest bars on the left (`portal-dictation-strip.tsx:21-46`).
pub(crate) fn render_level_bars_wide(levels: &[u8], count: usize, color: Hsla) -> Div {
    let mut lane = div()
        .debug_selector(|| "portal-dictation-waveform".to_owned())
        .w_full()
        .min_w_0()
        .h(px(MIC_WAVEFORM_HEIGHT_PX))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(WAVE_BAR_GAP_PX))
        .px(px(6.0))
        .overflow_hidden();
    let pad = count.saturating_sub(levels.len());
    let newest = levels.iter().skip(levels.len().saturating_sub(count));
    for &raw in std::iter::repeat_n(&0, pad).chain(newest) {
        lane = lane.child(wave_bar(f32::from(raw) / 255.0, color));
    }
    lane
}

fn wave_bar(level: f32, color: Hsla) -> Div {
    let ink = if level >= WAVE_HOT_LEVEL {
        color
    } else {
        color.opacity(WAVE_QUIET_OPACITY)
    };
    div()
        .flex_none()
        .w(px(WAVE_BAR_WIDTH_PX))
        .h(px(bar_height_px(level, MIC_WAVEFORM_HEIGHT_PX)))
        .rounded(px(radius::PORTAL_RADIUS_ROUND))
        .bg(ink)
}

fn waveform_lane_shell(height_px: f32) -> Div {
    div()
        .debug_selector(|| "portal-mic-waveform".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(WAVE_BAR_GAP_PX))
        .h(px(height_px.max(0.0)))
        .ml(px(WAVE_MARGIN_LEFT_PX))
        .mr(px(WAVE_MARGIN_RIGHT_PX))
}

/// Renders the inner pulsing brand pill and animated equalizer waveform shown inside
/// `#composer-voice` while dictation is recording (`portal-mic-button.tsx:55-56`).
///
/// Shares a single 24 Hz `repeat_synced` `AnimationElement` across the pill pulse, mic
/// glyph opacity, and waveform bars so GPUI schedules one wake timer per recording pill
/// instead of two staggered timers doubling `cx.notify(view)` wakes.
pub(crate) fn render_recording_button_content(levels: &[u8], theme: &Theme) -> AnyElement {
    let brand = theme.brand();
    let levels = levels.to_vec();
    let brand_ink = theme.text_brand();
    div()
        .debug_selector(|| "portal-composer-mic-recording".to_owned())
        .h_full()
        .flex()
        .items_center()
        .gap(px(RECORDING_PILL_GAP_PX))
        .pl(px(RECORDING_PILL_PAD_LEFT_PX))
        .pr(px(RECORDING_PILL_PAD_RIGHT_PX))
        .with_animation(
            "composer-voice-recording-pill",
            voice_cycle_animation(),
            move |el, delta| {
                el.bg(brand.opacity(recording_pulse_bg_alpha(delta)))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .opacity(recording_mic_opacity(delta))
                            .child(icon(Icon::Mic, RECORDING_MIC_ICON_SIZE_PX, brand_ink)),
                    )
                    .child(render_level_bars(&levels, brand_ink))
            },
        )
        .into_any_element()
}

/// Renders the spinning, gently pulsing brand indicator shown inside `#composer-voice`
/// while captured dictation is transcribing.
pub(crate) fn render_transcribing_button_content(theme: &Theme) -> AnyElement {
    let brand_ink = theme.text_brand();
    div()
        .debug_selector(|| "portal-composer-mic-transcribing".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size_full()
        .child(spinner(TRANSCRIBING_SPINNER_SIZE_PX, brand_ink))
        .with_animation(
            "composer-voice-transcribing-pulse",
            voice_cycle_animation(),
            |el, delta| el.opacity(transcribing_opacity(delta)),
        )
        .into_any_element()
}

struct VoiceTooltip {
    label: SharedString,
    theme: Theme,
}

fn voice_tooltip_surface(label: SharedString, theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(label)
}

impl Render for VoiceTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let tip = voice_tooltip_surface(self.label.clone(), &self.theme);
        match self.label.as_ref() {
            strings::COMPOSER_TALK_TO_HERMES => with_hint(tip, "composer.voice"),
            strings::COMPOSER_DICTATE | strings::COMPOSER_TURN_OFF_DICTATION => {
                with_hint(tip, "composer.dictate")
            }
            strings::COMPOSER_QUEUE_MESSAGE => with_hint(tip, "composer.queue"),
            strings::COMPOSER_SEND => with_hint(tip, "composer.send"),
            _ => tip,
        }
    }
}

/// Builds a floating tooltip view matching the Portal chrome tooltip surface.
pub(crate) fn build_voice_tooltip(
    label: impl Into<SharedString>,
    theme: Theme,
    cx: &mut App,
) -> AnyView {
    let label = label.into();
    cx.new(|_| VoiceTooltip { label, theme }).into()
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::CursorStyle;
    use wings_i18n::generated::strings;

    use super::*;
    use crate::model::{ActionHandler, ComposerState};
    use crate::toolbar::{VOICE_TOGGLE_MARGIN_LEFT_PX, render_voice_button, render_voice_toggle};
    use crate::view::CONTROL_SIZE_PX;

    #[test]
    fn voice_animation_uses_synced_24hz_repeating_spin_period() {
        let anim = voice_cycle_animation();
        assert_eq!(
            anim.duration,
            Duration::from_millis(u64::from(duration_ms::PORTAL_MOTION_SPIN))
        );
        assert!(!anim.oneshot);
        assert!(anim.synced);
        assert_eq!(anim.max_fps, Some(24.0));
        assert_eq!(anim.steps, None);
    }

    #[test]
    fn bars_follow_the_measured_level() {
        assert_eq!(bar_height_px(0.0, 16.0), 2.0);
        assert_eq!(bar_height_px(1.0, 16.0), 16.0);
        assert_eq!(bar_height_px(0.5, 16.0), 9.0);
        assert_eq!(bar_height_px(0.5, 1.0), 1.0);
        assert_eq!(bar_height_px(f32::NAN, 16.0), 2.0);
        assert_eq!(bar_height_px(0.5, f32::NAN), 0.0);
        let ink = Theme::dark().text_brand();
        let mut silent = wave_bar(0.0, ink);
        let mut loud = wave_bar(1.0, ink);
        let height = |bar: &mut Div| bar.style().size.height;
        assert_eq!(height(&mut silent), Some(px(WAVE_BAR_WIDTH_PX).into()));
        assert_eq!(height(&mut loud), Some(px(MIC_WAVEFORM_HEIGHT_PX).into()));
    }

    #[test]
    fn pulse_curves_rest_crisp_at_zero_and_stay_bounded() {
        assert!((pulse_phase(0.0) - 0.0).abs() < 1e-6);
        assert!((pulse_phase(0.5) - 1.0).abs() < 1e-6);
        assert!((pulse_phase(1.0) - 0.0).abs() < 1e-6);
        assert!((recording_pulse_bg_alpha(0.0) - 0.0).abs() < 1e-6);
        assert!((recording_pulse_bg_alpha(0.5) - RECORDING_PULSE_BG_MAX).abs() < 1e-6);
        assert!((recording_mic_opacity(0.0) - 1.0).abs() < 1e-6);
        assert!((recording_mic_opacity(0.5) - RECORDING_MIC_OPACITY_MIN).abs() < 1e-6);
        assert!((transcribing_opacity(0.0) - 1.0).abs() < 1e-6);
        assert!((transcribing_opacity(0.5) - TRANSCRIBING_OPACITY_MIN).abs() < 1e-6);

        for step in 0..=40 {
            let delta = step as f32 / 40.0;
            assert!((0.0..=RECORDING_PULSE_BG_MAX).contains(&recording_pulse_bg_alpha(delta)));
            assert!((RECORDING_MIC_OPACITY_MIN..=1.0).contains(&recording_mic_opacity(delta)));
            assert!((TRANSCRIBING_OPACITY_MIN..=1.0).contains(&transcribing_opacity(delta)));
        }
    }

    #[test]
    fn voice_button_and_anim_builders_render_cleanly_in_dark_and_light_themes() {
        for theme in [Theme::dark(), Theme::light()] {
            let handler: ActionHandler = Rc::new(|_, _, _| {});

            // Idle: square 36x36 control, no animations, click handler attached.
            let idle = ComposerState::default();
            let mut idle_btn = render_voice_button(&idle, &theme, &handler);
            assert_eq!(
                idle_btn.style().size.width,
                Some(px(CONTROL_SIZE_PX).into())
            );
            assert_eq!(
                idle_btn.style().size.height,
                Some(px(CONTROL_SIZE_PX).into())
            );
            assert_eq!(
                idle_btn.style().background,
                Some(theme.transparent().into())
            );
            assert_eq!(Rc::strong_count(&handler), 2);
            drop(idle_btn);

            // Recording: auto-width 36px pill hosting animated waveform content.
            let active = ComposerState {
                voice_active: true,
                ..ComposerState::default()
            };
            let mut active_btn = render_voice_button(&active, &theme, &handler);
            assert_eq!(active_btn.style().size.width, None);
            assert_eq!(
                active_btn.style().size.height,
                Some(px(CONTROL_SIZE_PX).into())
            );
            assert_eq!(
                active_btn.style().background,
                Some(theme.control_toggled().into())
            );
            assert_eq!(
                active_btn.style().border_color,
                Some(theme.text_brand().opacity(0.5))
            );
            assert_eq!(
                active_btn.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert_eq!(Rc::strong_count(&handler), 2);
            drop(active_btn);

            // Split chevron untucks while the active bordered pill is expanded.
            let mut active_toggle = render_voice_toggle(&active, &theme, &handler);
            assert_eq!(active_toggle.style().margin.left, Some(px(0.0).into()));
            drop(active_toggle);

            // Transcribing: dimmed 36x36 control hosting animated spinner content; click cancels.
            let transcribing = ComposerState {
                transcribing: true,
                ..ComposerState::default()
            };
            let mut transcribing_btn = render_voice_button(&transcribing, &theme, &handler);
            assert_eq!(
                transcribing_btn.style().size.width,
                Some(px(CONTROL_SIZE_PX).into())
            );
            assert_eq!(
                transcribing_btn.style().size.height,
                Some(px(CONTROL_SIZE_PX).into())
            );
            assert_eq!(
                transcribing_btn.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert_eq!(
                transcribing_btn.style().opacity,
                Some(theme.opacity_disabled())
            );
            assert_eq!(Rc::strong_count(&handler), 2);
            drop(transcribing_btn);

            let mut transcribing_toggle = render_voice_toggle(&transcribing, &theme, &handler);
            assert_eq!(
                transcribing_toggle.style().margin.left,
                Some(px(VOICE_TOGGLE_MARGIN_LEFT_PX).into())
            );
            drop(transcribing_toggle);

            // Direct element builders and tooltip surface build cleanly.
            let mut lane = render_level_bars(&[0, 255], theme.text_brand());
            assert_eq!(
                lane.style().size.height,
                Some(px(MIC_WAVEFORM_HEIGHT_PX).into())
            );
            assert_eq!(lane.style().gap.width, Some(px(WAVE_BAR_GAP_PX).into()));
            let _ = lane.into_any_element();

            let mut tip =
                voice_tooltip_surface(strings::COMPOSER_TURN_OFF_DICTATION.into(), &theme);
            assert_eq!(tip.style().background, Some(theme.floating().into()));
            assert_eq!(tip.style().border_color, Some(theme.border_floating()));
            assert_eq!(
                tip.style().text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
            let _ = tip.into_any_element();

            let _ = render_recording_button_content(&[], &theme);
            let _ = render_transcribing_button_content(&theme);
        }
    }
}
