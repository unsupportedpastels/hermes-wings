use super::super::session::Engine;
use super::*;
use crate::voice_live::Action;

fn grant(model: &str) -> Grant {
    Grant {
        engine: Engine::Gemini,
        token: "secret-token".into(),
        url: "wss://voice.test".into(),
        setup: Value::Null,
        model: model.into(),
        voice: "Puck".into(),
        greeting: "Hey.".into(),
        fallback: None,
    }
}

fn tell(m: &mut Gemini, json: Value, now: Ms) -> Vec<Out> {
    let sound = Vec::new();
    m.message(Incoming { json, sound }, now);
    m.take()
}

fn voice(m: &mut Gemini, ms: usize, now: Ms) -> Vec<Out> {
    let json = json!({"serverContent": {"modelTurn": {"parts": []}}});
    let sound = vec![0; ms * 24];
    m.message(Incoming { json, sound }, now);
    m.take()
}

fn done(m: &mut Gemini, now: Ms) -> Vec<Out> {
    tell(m, json!({"serverContent": {"turnComplete": true}}), now)
}

fn mint(out: &[Out]) -> &Mint {
    let mut out = out.iter();
    let mint = out.find_map(|o| match o {
        Out::Reconnect(mint) => Some(mint),
        _ => None,
    });
    mint.expect("asks for a token")
}

/// A call whose greeting is over at 1000.
fn started() -> Gemini {
    let mut m = Gemini::new(History::default());
    m.granted(&grant("gemini-live-1"), 0);
    m.opened(10);
    let setup = json!({"setup": {"model": "models/gemini-live-1"}});
    assert_eq!(m.take(), [Out::Send(setup)]);
    assert!(!m.takes_audio());
    let out = tell(&mut m, json!({"setupComplete": {}}), 20);
    assert!(format!("{out:?}").contains("Hey."), "{out:?}");
    voice(&mut m, 100, 30);
    done(&mut m, 40);
    m.tick(1_000);
    m.take();
    assert!(m.takes_audio());
    m
}

#[test]
fn hermes_words_wait_for_a_quiet_moment() {
    let mut m = started();
    voice(&mut m, 1_000, 1_000);
    done(&mut m, 1_100);
    m.think("reading", 1_200);
    m.think("writing", 1_300);
    m.speak("It is done.", 1_400);
    m.tick(1_999);
    assert_eq!(m.take(), []);
    m.tick(2_000);
    let out = m.take();
    let context = json!({"clientContent": {"turnComplete": false, "turns": [
        {"role": "user", "parts": [{"text": "[Task status] writing"}]}]}});
    let result = json!({"realtimeInput": {"text": "[Task result] It is done."}});
    let want = [
        Out::Event(Event::Speaking(false)),
        Out::Send(context),
        Out::Send(result),
    ];
    assert_eq!(out, want);
    // What the model now says is Hermes' text.
    let words = json!({"serverContent": {"outputTranscription": {"text": "It is done."}}});
    let out = tell(&mut m, words, 2_100);
    assert!(matches!(&out[0], Out::Event(Event::Said(f)) if f.relayed));
}

#[test]
fn interrupting_stops_the_voice() {
    let mut m = started();
    voice(&mut m, 4_000, 1_000);
    m.talk_over(1_500);
    assert_eq!(m.take(), [Out::Hush(true)]);
    let out = tell(
        &mut m,
        json!({"serverContent": {"interrupted": true}}),
        1_700,
    );
    let want = [
        Out::StopSound,
        Out::Hush(false),
        Out::Event(Event::Speaking(false)),
    ];
    assert_eq!(out, want);
}

#[test]
fn tool_calls_run_unless_they_were_withdrawn() {
    let mut m = started();
    tell(
        &mut m,
        json!({"toolCallCancellation": {"ids": ["x"]}}),
        1_000,
    );
    let call = |id: &str| json!({"id": id, "name": "ask_hermes", "args": {"request": "look"}});
    let calls = json!({"toolCall": {"functionCalls": [call("x"), call("y")]}});
    let out = tell(&mut m, calls, 1_000);
    assert_eq!(out.len(), 2);
    let Out::Send(answer) = &out[0] else {
        panic!("{out:?}")
    };
    let answer = &answer["toolResponse"]["functionResponses"][0];
    assert_eq!(
        (&answer["id"], &answer["scheduling"]),
        (&json!("y"), &json!("SILENT"))
    );
    let handoff = Event::Handoff {
        action: Action::Ask,
        request: Some("look".into()),
        settled: false,
    };
    assert_eq!(out[1], Out::Event(handoff));
}

#[test]
fn an_announced_end_moves_the_call_after_the_voice_finished() {
    let mut m = started();
    let handle = json!({"sessionResumptionUpdate": {"resumable": true, "newHandle": "h1"}});
    tell(&mut m, handle, 1_000);
    voice(&mut m, 1_000, 1_000);
    done(&mut m, 1_100);
    assert_eq!(
        tell(&mut m, json!({"goAway": {"timeLeft": "9s"}}), 1_200),
        []
    );
    m.tick(2_000);
    let out = m.take();
    assert_eq!(mint(&out).resume.as_deref(), Some("h1"));
    assert!(!m.takes_audio());
    // The new connection does not greet again.
    m.granted(&grant("gemini-live-1"), 2_100);
    m.opened(2_110);
    m.take();
    assert_eq!(tell(&mut m, json!({"setupComplete": {}}), 2_200), []);
    assert!(m.takes_audio());
}

#[test]
fn a_lost_connection_is_tried_four_times_with_the_words_of_the_call() {
    let mut m = started();
    let words = json!({"serverContent": {"inputTranscription": {"text": "my trip"}}});
    tell(&mut m, words, 1_000);
    m.resume = Some("h1".into());
    m.closed(1006, "", 1_100);
    assert_eq!(mint(&m.take()).resume.as_deref(), Some("h1"));
    let mut now = 1_100;
    for n in 1..ATTEMPTS {
        m.refused("no".into(), now);
        m.tick(now + RETRY_MS * n - 1);
        assert_eq!(m.take(), []);
        now += RETRY_MS * n;
        m.tick(now);
        let out = m.take();
        assert_eq!(mint(&out).resume, None);
        assert!(!mint(&out).history.is_empty());
    }
    m.refused("no".into(), now);
    assert_eq!(m.take().pop(), Some(Out::Ended(End::ConnectionLost)));
}

#[test]
fn an_exhausted_quota_tries_two_ways_around_and_then_says_so() {
    let mut m = Gemini::new(History::default());
    m.granted(&grant("gemini-live-1"), 0);
    m.opened(0);
    m.take();
    m.closed(1011, "Quota exceeded", 10);
    let out = m.take();
    assert!(mint(&out).no_search && mint(&out).model.as_deref() == Some("gemini-live-1"));
    m.granted(&grant("gemini-live-1"), 20);
    m.closed(1011, "Quota exceeded", 30);
    assert_eq!(mint(&m.take()).model.as_deref(), Some(FALLBACK_MODEL));
    m.closed(1011, "Quota exceeded", 40);
    let end = m.take().pop();
    assert!(matches!(end, Some(Out::Ended(End::Refused(w))) if w.contains("out of quota")));
}

#[test]
fn a_replaced_request_is_not_read_to_the_end() {
    let mut m = started();
    m.speak("Old numbers.", 2_000);
    m.take();
    voice(&mut m, 3_000, 2_100);
    m.speak("More old numbers.", 2_200);
    m.drop_reply(2_300);
    let out = m.take();
    assert!(out.contains(&Out::StopSound));
    assert!(format!("{out:?}").contains("Stop reading that result"));
    done(&mut m, 2_400);
    m.tick(9_000);
    assert!(!format!("{:?}", m.take()).contains("More old numbers"));
}
