//! Tests for inline `VoiceSpeechFailureNotice` classification, rendering, and state
//! clearing in `voice_conv` (`parity13b #21`).

use gpui::{Modifiers, VisualTestContext, px, size};
use wings_composer::voice_ui::{
    SpeechFailureKind, SpeechFailureUi, TalkStatus, TalkUi, classify_speech_failure,
    speech_failure_message,
};
use wings_shell::model::NavDestination;

use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;

#[test]
fn classify_speech_failure_matches_desktop_rules() {
    let key = classify_speech_failure("ElevenLabs HTTP 401 invalid_api_key");
    assert_eq!(key.kind, SpeechFailureKind::Key);
    assert_eq!(key.provider.as_deref(), Some("ElevenLabs"));
    assert!(speech_failure_message(&key).contains("ElevenLabs rejected the key"));

    let other = classify_speech_failure("OpenAI HTTP 500 upstream error 1401");
    assert_eq!(other.kind, SpeechFailureKind::Other);
    assert_eq!(other.provider.as_deref(), Some("OpenAI"));
    assert!(speech_failure_message(&other).contains("OpenAI failed"));

    assert_eq!(
        classify_speech_failure("xai timeout").provider.as_deref(),
        Some("xAI")
    );
    assert_eq!(classify_speech_failure("proxyxai timeout").provider, None);
    assert_eq!(
        classify_speech_failure("edge tts 403").provider.as_deref(),
        Some("Edge")
    );
    assert_eq!(
        classify_speech_failure("edge tts 403").kind,
        SpeechFailureKind::Key
    );
    assert_eq!(
        classify_speech_failure("knowledge base error").provider,
        None
    );
    assert!(
        speech_failure_message(&classify_speech_failure("boom"))
            .contains("the voice provider failed")
    );
    assert_eq!(
        classify_speech_failure("grok 503").provider.as_deref(),
        Some("xAI")
    );
    assert_eq!(
        classify_speech_failure("google 503").provider.as_deref(),
        Some("Gemini")
    );
    assert_eq!(
        speech_failure_message(&SpeechFailureUi::unavailable()),
        s::NOTIFICATIONS_VOICE_SPEECH_UNAVAILABLE
    );
}

#[gpui::test]
fn speech_failures_show_inline_notice_and_link_voice_settings(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| crate::globals::register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.voice.talk = Some(TalkUi {
            agent: "Hermes".into(),
            status: TalkStatus::Listening,
            muted: false,
            mic_open: true,
        });
        let before = ws.shell.toasts.len();
        tell(
            ws,
            Notice::Playback("ElevenLabs HTTP 401 invalid_api_key".into()),
            cx,
        );
        assert_eq!(ws.shell.toasts.len(), before);
        assert_eq!(
            ws.workspace
                .composer
                .voice
                .speech_failure
                .as_ref()
                .map(|f| f.kind),
            Some(SpeechFailureKind::Key)
        );
    })
    .unwrap();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("voice-speech-failure").is_some());
    assert!(
        vcx.debug_bounds("voice-speech-failure-settings").is_none(),
        "only Unavailable renders the Voice settings link"
    );

    win.update(&mut vcx, |ws, _, cx| {
        let before = ws.shell.toasts.len();
        tell(ws, Notice::NoSpeech, cx);
        assert_eq!(ws.shell.toasts.len(), before);
        assert_eq!(
            ws.workspace.composer.voice.speech_failure,
            Some(SpeechFailureUi::unavailable())
        );
    })
    .unwrap();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let link = vcx
        .debug_bounds("voice-speech-failure-settings")
        .expect("Voice settings link rendered for Unavailable");
    vcx.simulate_click(link.center(), Modifiers::none());
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/settings?tab=config:voice")
        );
        // Ending the conversation clears the inline speech failure notice.
        project(ws);
        assert!(ws.workspace.composer.voice.speech_failure.is_none());
    })
    .unwrap();
}
