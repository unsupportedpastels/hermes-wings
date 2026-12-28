//! The colored light under the message box that follows the voice in a conversation
//! (`portal-voice-strip.tsx` `PortalVoiceGlow`, `portal-composer.css:1686`).

use gpui::{BoxShadow, Div, InteractiveElement, ParentElement, Rgba, Styled, div, point, relative};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::voice_ui::{TalkStatus, VoiceUi};

/// What the light rests at while the agent speaks: the meter only hears the user.
const SPEAKING_FLOOR: f32 = 0.3;
/// Blurred spots side by side, enough of them to look like one gradient.
const SPOTS: usize = 12;
/// Where the gradient reaches red.
const RED_AT: f32 = 0.7;

/// How strong the light is, from 0 to 1. `None`: it is off.
pub(crate) fn strength(voice: &VoiceUi) -> Option<f32> {
    let talk = voice.talk.as_ref().filter(|t| !t.muted)?;
    let level = voice.levels.last().map_or(0.0, |l| f32::from(*l) / 255.0);
    let floor = if talk.status == TalkStatus::Speaking {
        SPEAKING_FLOOR
    } else {
        0.0
    };
    Some(level.max(floor))
}

/// Puts the light behind the lower edge of `card`, which clips what it holds itself.
pub(crate) fn wrap(card: Div, voice: &VoiceUi, theme: &Theme) -> Div {
    let Some(level) = strength(voice) else {
        return card;
    };
    let [brand, red, yellow] = [
        colors::PORTAL_SURFACE_BRAND,
        colors::PORTAL_SPECTRUM_RED,
        colors::PORTAL_SPECTRUM_YELLOW,
    ]
    .map(|color| Rgba::from(theme.color(color)));
    let opacity = 0.08 + level * 0.55;
    let spot = |n: usize| {
        let at = n as f32 / (SPOTS - 1) as f32;
        let (from, to, part) = if at < RED_AT {
            (brand, red, at / RED_AT)
        } else {
            (red, yellow, (at - RED_AT) / (1.0 - RED_AT))
        };
        let mix = |a: f32, b: f32| a + (b - a) * part;
        let color = Rgba {
            r: mix(from.r, to.r),
            g: mix(from.g, to.g),
            b: mix(from.b, to.b),
            a: opacity,
        };
        div().flex_1().h_full().shadow(vec![BoxShadow {
            color: color.into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(12.0 + level * 20.0),
            spread_radius: px(2.0),
            inset: false,
        }])
    };
    let height = 24.0 * (0.25 + level * 0.9);
    let glow = div()
        .debug_selector(|| "portal-voice-glow".to_owned())
        .absolute()
        .left(relative(0.03))
        .right(relative(0.03))
        .bottom(px(-height / 2.0))
        .h(px(height))
        .flex()
        .children((0..SPOTS).map(spot));
    div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .child(glow)
        .child(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice_ui::TalkUi;

    #[test]
    fn the_light_follows_the_voice_and_goes_out_with_the_microphone() {
        let mut voice = VoiceUi::default();
        voice.push_level(1.0);
        assert_eq!(strength(&voice), None);
        voice.talk = Some(TalkUi::default());
        assert_eq!(strength(&voice), Some(1.0));
        voice.push_level(0.0);
        assert_eq!(strength(&voice), Some(0.0));
        if let Some(talk) = &mut voice.talk {
            talk.status = TalkStatus::Speaking;
        }
        assert_eq!(strength(&voice), Some(SPEAKING_FLOOR));
        if let Some(talk) = &mut voice.talk {
            talk.muted = true;
        }
        assert_eq!(strength(&voice), None);
    }
}
