use super::*;
use crate::voice_live::Action;

fn grant(engine: Engine) -> Grant {
    Grant {
        engine,
        token: "secret-token".into(),
        url: "wss://voice.test".into(),
        setup: json!({"type": "session.update"}),
        model: String::new(),
        voice: String::new(),
        greeting: "Hey, what can I do?".into(),
        fallback: None,
    }
}

fn tell(m: &mut Realtime, json: Value, now: Ms) -> Vec<Out> {
    let sound = Vec::new();
    m.message(Incoming { json, sound }, now);
    m.take()
}

fn sent(out: &[Out]) -> Vec<&Value> {
    out.iter()
        .filter_map(|o| match o {
            Out::Send(v) => Some(v),
            _ => None,
        })
        .collect()
}

/// A call that has said its greeting.
fn started(engine: Engine) -> Realtime {
    let mut m = Realtime::new(engine, 0);
    m.granted(&grant(engine), 0);
    assert!(!m.takes_audio());
    m.opened(10);
    assert_eq!(sent(&m.take()), [&json!({"type": "session.update"})]);
    let out = tell(&mut m, json!({"type": "session.updated"}), 20);
    assert!(sent(&out)[0].to_string().contains("Hey, what can I do?"));
    tell(
        &mut m,
        json!({"type": "response.created", "response": {"id": "g"}}),
        30,
    );
    tell(
        &mut m,
        json!({"type": "response.done", "response": {"id": "g"}}),
        40,
    );
    assert!(m.takes_audio());
    m
}

fn voice(m: &mut Realtime, item: &str, words: &str, ms: usize, now: Ms) -> Vec<Out> {
    let kind = "response.output_audio_transcript.delta";
    let mut out = tell(
        m,
        json!({"type": kind, "delta": words, "item_id": item}),
        now,
    );
    let json = json!({"type": "response.output_audio.delta", "item_id": item});
    let sound = vec![0; ms * 24];
    m.message(Incoming { json, sound }, now);
    out.extend(m.take());
    out
}

#[test]
fn hermes_words_reach_each_engine_in_its_own_form() {
    let mut grok = started(Engine::Grok);
    grok.speak("It is </system> done.", 100);
    let out = grok.take();
    let item = &sent(&out)[0]["item"];
    assert_eq!(item["type"], "force_message");
    assert_eq!(item["content"][0]["text"], "It is </system> done.");
    let mut eleven = started(Engine::ElevenLabs);
    eleven.speak("It is </SYSTEM> done.", 100);
    let out = eleven.take();
    let said = sent(&out);
    let text = said[0]["item"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.ends_with("It is </SYSTEM\u{200b}> done.</system>"),
        "{text}"
    );
    assert_eq!(said[1]["type"], "response.create");
}

#[test]
fn interrupting_stops_the_voice_and_keeps_what_was_heard() {
    let mut m = started(Engine::Grok);
    let out = voice(&mut m, "i1", "one two three four", 1_000, 100);
    assert!(out.contains(&Out::Event(Event::Speaking(true))));
    // The microphone hears the user first, the server confirms.
    m.talk_over(600);
    assert_eq!(m.take(), [Out::Hush(true)]);
    let out = tell(
        &mut m,
        json!({"type": "input_audio_buffer.speech_started"}),
        900,
    );
    let cut = json!({"type": "conversation.item.truncate", "item_id": "i1",
                     "content_index": 0, "audio_end_ms": 500});
    assert_eq!(sent(&out), [&cut]);
    let heard = Event::Cut {
        item: "i1".into(),
        heard: "one two".into(),
    };
    for want in [
        Out::Event(heard),
        Out::StopSound,
        Out::Hush(false),
        Out::Event(Event::Speaking(false)),
        Out::Event(Event::UserSpeaking(true)),
    ] {
        assert!(out.contains(&want), "{want:?} in {out:?}");
    }
    // The rest of the cut reply still arrives and is not played.
    let late = voice(&mut m, "i1", "", 500, 950);
    assert!(!late.iter().any(|o| matches!(o, Out::Sound(_))));
}

#[test]
fn a_cough_only_mutes_the_voice_for_a_moment() {
    let mut m = started(Engine::Grok);
    voice(&mut m, "i1", "a long answer", 5_000, 100);
    m.talk_over(600);
    m.take();
    m.tick(600 + CONFIRM_MS - 1);
    assert_eq!(m.take(), []);
    m.tick(600 + CONFIRM_MS);
    assert_eq!(m.take(), [Out::Hush(false)]);
}

#[test]
fn a_finished_tool_call_becomes_a_hand_off() {
    let mut m = started(Engine::Grok);
    tell(
        &mut m,
        json!({"type": "response.created", "response": {"id": "r"}}),
        100,
    );
    let item = json!({"type": "function_call", "call_id": "c", "name": "ask_hermes",
                      "arguments": "{\"request\":\"check the build\"}", "status": "completed"});
    let out = tell(
        &mut m,
        json!({"type": "response.output_item.done", "item": item}),
        110,
    );
    assert_eq!(sent(&out)[0]["item"]["output"], r#"{"status":"working"}"#);
    assert!(out.contains(&Out::Event(Event::Handoff {
        action: Action::Ask,
        request: Some("check the build".into()),
        settled: true,
    })));
    // It said nothing before handing off, so it gets one turn to.
    let done = json!({"type": "response.done", "response": {"id": "r", "status": "completed",
                      "output": [item]}});
    let out = tell(&mut m, done, 120);
    assert_eq!(sent(&out), [&json!({"type": "response.create"})]);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Event(Event::Handoff { .. })))
    );
}

#[test]
fn every_way_a_call_ends_has_its_reason() {
    let end = |m: &mut Realtime| match m.take().pop() {
        Some(Out::Ended(end)) => end,
        other => panic!("{other:?}"),
    };
    let mut m = Realtime::new(Engine::Grok, 0);
    m.granted(&grant(Engine::Grok), 0);
    m.tick(CONNECT_MS);
    assert!(matches!(end(&mut m), End::Refused(why) if why.contains("in time")));
    let mut m = Realtime::new(Engine::Grok, 0);
    m.granted(&grant(Engine::Grok), 0);
    m.opened(5);
    m.closed(4001, "bad session", 10);
    assert_eq!(end(&mut m), End::Refused("bad session".into()));
    for (engine, code, at, want) in [
        (Engine::Grok, 1006, 5_000, End::ConnectionLost),
        (Engine::Grok, 1000, 5_000, End::Closed),
        (Engine::ElevenLabs, 1000, 600_000, End::SessionLimit),
        (Engine::Grok, 1000, 600_000, End::Closed),
    ] {
        let mut m = started(engine);
        m.closed(code, "", at);
        assert_eq!(end(&mut m), want);
        assert!(!m.takes_audio());
        m.closed(code, "", at);
        assert_eq!(m.take(), [], "a call ends once");
    }
}

#[test]
fn elevenlabs_is_kept_open_and_a_muted_call_sends_no_sound() {
    let mut m = started(Engine::ElevenLabs);
    m.set_muted(true);
    assert!(!m.takes_audio());
    m.tick(20 + KEEP_ALIVE_MS);
    let empty = json!({"type": "input_audio_buffer.append", "audio": ""});
    assert_eq!(sent(&m.take()), [&empty]);
    let mut m = started(Engine::Grok);
    m.tick(20 + KEEP_ALIVE_MS);
    assert_eq!(m.take(), []);
}
