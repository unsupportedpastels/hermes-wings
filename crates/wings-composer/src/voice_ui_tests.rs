use std::rc::Rc;

use super::*;
use crate::model::{ComposerState, record_click_actions};
use crate::toolbar::{render_send_button, render_voice_button};

fn talk(status: TalkStatus) -> TalkUi {
    TalkUi {
        agent: "Ada".into(),
        status,
        muted: false,
        mic_open: true,
    }
}

#[test]
fn talk_and_mic_are_different_controls() {
    let (theme, handler): (_, ActionHandler) = (Theme::dark(), Rc::new(|_, _, _| {}));
    let mut state = ComposerState::default();
    let clicks = |f: &dyn Fn()| record_click_actions(f).1;
    let primary =
        |state: &ComposerState| clicks(&|| drop(render_send_button(state, &theme, &handler)));
    let mic =
        |state: &ComposerState| clicks(&|| drop(render_voice_button(state, &theme, &handler)));
    assert_eq!(
        primary(&state),
        [ComposerAction::Voice(VoiceAction::ToggleTalk)]
    );
    assert_eq!(mic(&state), [ComposerAction::ToggleVoice]);

    state.voice_active = true;
    assert_eq!(
        primary(&state),
        [ComposerAction::Voice(VoiceAction::SendDictation)]
    );
    state.voice_active = false;
    state.voice.unavailable = true;
    assert!(primary(&state).is_empty() && mic(&state).is_empty());
}

#[test]
fn strip_names_each_state_and_never_claims_to_listen_with_a_closed_mic() {
    for (status, want) in [
        (TalkStatus::Listening, "Ada is listening…"),
        (TalkStatus::Speaking, "Ada is talking…"),
        (TalkStatus::Thinking, "Thinking"),
        (TalkStatus::Transcribing, "Transcribing"),
    ] {
        assert_eq!(talk_label(&talk(status)), want);
    }
    let mut t = talk(TalkStatus::Idle);
    t.mic_open = false;
    assert_eq!(talk_label(&t), "Connecting");
    t.muted = true;
    assert_eq!(talk_label(&t), "Ada is muted");
}

#[test]
fn strip_offers_mute_and_end() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let voice = VoiceUi::default();
    let (_, clicks) = record_click_actions(|| {
        render_talk_strip(&talk(TalkStatus::Idle), &voice, &Theme::light(), &handler)
    });
    assert_eq!(
        clicks,
        [
            ComposerAction::Voice(VoiceAction::ToggleMute),
            ComposerAction::Voice(VoiceAction::EndTalk)
        ]
    );
}

#[test]
fn meter_keeps_only_the_newest_readings() {
    let mut v = VoiceUi::default();
    for n in 0..LEVEL_BARS + 5 {
        v.push_level(if n < 5 { 1.0 } else { 0.0 });
    }
    assert_eq!(v.levels, vec![0; LEVEL_BARS]);
}

#[gpui::test]
fn narrow_strip_keeps_speech_failure_readable_and_clear_of_controls(cx: &mut gpui::TestAppContext) {
    struct StripHost {
        voice: VoiceUi,
    }
    impl gpui::Render for StripHost {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let handler: ActionHandler = Rc::new(|_, _, _| {});
            div().w_full().child(render_talk_strip(
                &talk(TalkStatus::Listening),
                &self.voice,
                &Theme::dark(),
                &handler,
            ))
        }
    }
    let voice = VoiceUi {
        levels: vec![20, 80, 120, 60],
        speech_failure: Some(SpeechFailureUi::unavailable()),
        ..Default::default()
    };
    let win = cx.open_window(gpui::size(gpui::px(420.0), gpui::px(200.0)), |_, _| {
        StripHost { voice }
    });
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let text = vcx
        .debug_bounds("voice-speech-failure-text")
        .expect("speech failure text element");
    let link = vcx
        .debug_bounds("voice-speech-failure-settings")
        .expect("voice settings link");
    let mute = vcx.debug_bounds("composer-talk-mute").expect("mute button");
    assert!(
        f32::from(text.size.width) >= 120.0,
        "reason text must stay readable at 420px, got width {:?}",
        text.size.width
    );
    assert!(
        text.top() >= mute.bottom() || text.right() + gpui::px(4.0) <= link.left(),
        "reason text must not overlap controls or link"
    );
    assert!(
        link.top() >= mute.bottom(),
        "failure row sits cleanly below controls at narrow width so nothing touches meter/mute"
    );
    assert_eq!(
        speech_failure_tooltip(&SpeechFailureUi::unavailable()),
        s::NOTIFICATIONS_VOICE_SPEECH_UNAVAILABLE
    );
    assert!(
        speech_failure_tooltip(&classify_speech_failure("OpenAI HTTP 500"))
            .contains("OpenAI HTTP 500")
    );
}

#[gpui::test]
fn dictation_strip_renders_cancel_stop_and_send_and_disables_while_transcribing(
    cx: &mut gpui::TestAppContext,
) {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let mut voice = VoiceUi {
        words: "hello room".into(),
        levels: vec![20, 120, 200],
        ..Default::default()
    };
    let (_, rec_clicks) = record_click_actions(|| {
        render_dictation_strip(&voice, false, 65, &Theme::dark(), &handler)
    });
    assert_eq!(
        rec_clicks,
        [
            ComposerAction::Voice(VoiceAction::CancelDictation),
            ComposerAction::ToggleVoice,
            ComposerAction::Voice(VoiceAction::SendDictation),
        ]
    );
    let (_, tx_clicks) =
        record_click_actions(|| render_dictation_strip(&voice, true, 65, &Theme::dark(), &handler));
    assert!(
        tx_clicks.is_empty(),
        "all three dictation strip buttons must be disabled while transcribing"
    );
    voice.words.clear();
    struct Host(VoiceUi);
    impl gpui::Render for Host {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let h: ActionHandler = Rc::new(|_, _, _| {});
            div().w(px(520.0)).child(render_dictation_strip(
                &self.0,
                false,
                65,
                &Theme::dark(),
                &h,
            ))
        }
    }
    let win = cx.open_window(gpui::size(gpui::px(560.0), gpui::px(120.0)), |_, _| {
        Host(voice)
    });
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    for sel in [
        "group-room-dictation-strip",
        "room-dictation-cancel",
        "room-dictation-timer",
        "room-dictation-stop",
        "room-dictation-send",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing {sel}");
    }
}

#[test]
fn avatar_uses_registered_agent_orb_and_keeps_closed_mic_truth() {
    set_agent_orb_renderer(|_, size, _| div().size(px(size)).bg(gpui::rgb(0x123456)));
    let mut t = talk(TalkStatus::Listening);
    let mut open = avatar(&t, &Theme::dark());
    assert_eq!(open.style().margin.left, Some(px(4.0).into()));
    // Muted keeps 0.55 avatar opacity (matching `portal-composer.css:1657`) and drops halo.
    t.muted = true;
    let mut muted = avatar(&t, &Theme::dark());
    assert_eq!(muted.style().background, None);
    // Closed mic still reports Connecting instead of falsely claiming Listening.
    t.muted = false;
    t.mic_open = false;
    assert_eq!(talk_label(&t), s::COMMON_CONNECTING);
}
