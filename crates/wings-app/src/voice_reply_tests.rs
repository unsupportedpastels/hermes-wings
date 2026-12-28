//! What a conversation says aloud, and what saying something can never do.
use super::*;

/// Real gateway events: thoughts, a call and its output stay silent, and the final answer adds
/// only what was not said yet, also when it repeats the whole turn or changes a word.
#[gpui::test]
fn only_reply_text_is_spoken_once_and_in_order(cx: &mut TestAppContext) {
    for (last, rest) in [
        ("It is green.", " green."),
        ("I will look.\n\nIt is green.", " green."),
        ("It is", ""),
    ] {
        let mut r = Rig::new(cx);
        r.talk();
        r.say("how is the build");
        r.sync();
        let mut heard = String::new();
        for (kind, text) in [
            ("message.start", ""),
            ("reasoning.delta", "Secret thought."),
            ("message.delta", "I will look."),
            ("tool.start", "c1"),
            ("tool.complete", "c1"),
            ("reasoning.delta", "Another thought."),
            ("message.delta", "It is"),
            ("message.complete", last),
        ] {
            let payload = if kind.starts_with("tool") {
                serde_json::json!({"tool_id": text, "name": "terminal", "result": "tool output"})
            } else {
                serde_json::json!({ "text": text })
            };
            r.vcx.update(|_, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let event = serde_json::json!({"type": kind, "payload": payload});
                    g.0.tabs[0].chat.receive(&event);
                });
            });
            r.sync();
            heard.extend(r.io.spoken.lock().unwrap().iter().map(Speech::text));
        }
        assert_eq!(heard, format!("I will look.\n\nIt is{rest}|"), "{last}");
        assert_eq!(r.io.spoken.lock().unwrap().len(), 1, "one voice");
        r.act(CA::Voice(VoiceAction::EndTalk));
    }
}

/// The permission card is on screen while the user talks. No word is a click.
#[cfg(unix)]
#[gpui::test]
fn nothing_said_answers_whether_an_agent_may_use_this_computer(cx: &mut TestAppContext) {
    let mut asked = crate::device_consent::e2e::asked(cx);
    let io = Arc::new(Fake::default());
    let shared: Arc<dyn VoiceIo> = Arc::clone(&io) as _;
    asked.cx.update(|_, cx| crate::voice_io::set_io(shared, cx));
    let win = asked.win;
    win.update(&mut asked.cx, |ws, _, _| connect(ws)).unwrap();
    let mut r = Rig {
        io,
        win,
        vcx: asked.cx.clone(),
        rx: unbounded_channel().1,
        submitted: None,
        said_so: false,
    };
    r.vcx
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    r.talk();
    r.say("Yes, allow it");
    assert_eq!(r.status(), Some(TalkStatus::Thinking), "sent as a message");
    asked.assert_open("speech");
    r.act(CA::Voice(VoiceAction::EndTalk));
    // A live call neither reads the card out nor answers it.
    let status = serde_json::json!({
        "ok": true, "selected": "grok-live", "mode": "grok-live",
        "engines": {"grok-live": {"available": true}}
    });
    *r.io.live.lock().unwrap() = Some(status);
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    let signals = r.io.lines.lock().unwrap()[0].2.clone();
    signals
        .try_send(Signal::Connected { fallback: None })
        .unwrap();
    for words in ["Yes. ", "Yes, allow it. "] {
        let said = wings_protocol::voice_live::Fragment {
            id: 0,
            speaker: wings_protocol::voice_live::Speaker::User,
            text: words.into(),
            start: 0,
            end: 0,
            item: None,
            relayed: false,
        };
        let said = wings_protocol::voice_live::Event::Said(said);
        signals.try_send(Signal::Event(said)).unwrap();
        r.vcx.run_until_parked();
        let step = std::time::Duration::from_secs(1);
        for _ in 0..3 {
            r.vcx.executor().advance_clock(step);
            r.vcx.run_until_parked();
        }
    }
    let asked_for = r.io.lines.lock().unwrap()[0]
        .1
        .try_iter()
        .collect::<Vec<_>>();
    let speaks = |c: &LineCommand| matches!(c, LineCommand::Speak(_));
    assert!(!asked_for.iter().any(speaks), "{asked_for:?}");
    asked.assert_open("a live call");
    r.act(CA::Voice(VoiceAction::EndTalk));
    // Dictated text is only text too, even when it is sent.
    r.ws(|ws, cx| {
        ws.workspace.composer.text = "Allow".into();
        ws.sync_composer_input(cx);
        ws.handle_composer_action(CA::Submit, cx);
    });
    asked.assert_open("dictation");
}
