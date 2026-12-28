use super::*;
use std::future::Future;
use std::task::{Context, Poll, Waker};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn online() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:9".into(),
        profile: "default".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn sent(rx: &mut Rx) -> (u64, String, Value) {
    match rx.try_recv() {
        Ok(Command::Rpc { id, method, params }) => (id, method, params),
        _ => panic!("expected an RPC"),
    }
}

fn now<T: DeserializeOwned>(reply: WakeReply<T>) -> Result<T, String> {
    let mut fut = Box::pin(reply.recv());
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("reply not delivered"),
    }
}

fn reply<T: DeserializeOwned>(
    c: &mut Client,
    rx: &mut Rx,
    pending: WakeReply<T>,
    want: (&str, Value),
    result: Value,
) -> T {
    let (id, method, params) = sent(rx);
    assert_eq!((method.as_str(), params), want);
    c.event(Event::Result {
        id,
        result: Ok(result),
    });
    now(pending).unwrap()
}

fn gesture() -> WakeStartParams {
    WakeStartParams {
        surface: Some(WAKE_SURFACE.into()),
        persist: Some(true),
        ..Default::default()
    }
}

fn detected() -> Value {
    json!({
        "type": "wake.detected",
        "session_id": "",
        "payload": {"phrase": "hey hermes", "profile": null, "start_new_session": true},
    })
}

#[test]
fn wake_methods_send_contract_params_and_parse_results() {
    let (mut c, mut rx) = online();
    let p = c.wake_status();
    let status = reply(
        &mut c,
        &mut rx,
        p,
        (
            "wake.status",
            json!({"surface": "gui", "profile": "default"}),
        ),
        json!({
            "listening": false, "owned_by_caller": false, "owner_surface": null,
            "phrase": "hey hermes", "provider": "openwakeword", "configured_surface": "auto",
            "input_device": {"selector": 2, "name": "Mic", "default_samplerate": 48000.0},
            "available": true, "hint": "", "enabled": true, "audio_silent": false,
            "engine_error": "", "capture": "local", "local_input_available": true,
            "sample_rate": 16000, "frame_length": 1280,
            "unheard": [{"phrase": "yo", "profile": "b", "reason": "taken_by", "taken_by": "a"}],
        }),
    );
    assert!(status.available && status.enabled && !status.listening);
    assert_eq!(status.unheard.unwrap()[0].taken_by.as_deref(), Some("a"));
    assert_eq!(status.input_device.unwrap().selector, Some(json!(2)));

    let p = c.wake_start(&gesture());
    let started = reply(
        &mut c,
        &mut rx,
        p,
        (
            "wake.start",
            json!({"surface": "gui", "persist": true, "profile": "default"}),
        ),
        json!({"started": true, "phrase": "hey hermes", "capture": "client", "frame_length": 1280}),
    );
    assert!(started.started && is_client_capture(started.capture.as_deref()));
    assert!(c.wake_listener_online());

    let p = c.wake_pause();
    let want = ("wake.pause", json!({"profile": "default"}));
    let paused = reply(
        &mut c,
        &mut rx,
        p,
        want,
        json!({"paused": true, "reason": null}),
    );
    assert!(paused.paused && paused.reason.is_none());

    let p = c.wake_resume();
    let want = ("wake.resume", json!({"profile": "default"}));
    let body = json!({"resumed": false, "reason": "not_owner"});
    let resumed = reply(&mut c, &mut rx, p, want, body);
    assert_eq!(resumed.reason.as_deref(), Some("not_owner"));

    let p = c.wake_feed(&[1, -1]);
    let want = json!({"pcm": "AQD//w==", "sample_rate": 16000, "profile": "default"});
    let fed = reply(
        &mut c,
        &mut rx,
        p,
        ("wake.feed", want),
        json!({"fed": true}),
    );
    assert!(fed.fed);

    for (persist, want) in [
        (true, json!({"persist": true, "profile": "default"})),
        (false, json!({"profile": "default"})),
    ] {
        let p = c.wake_stop(persist);
        let body = json!({"stopped": true, "disabled_persisted": persist, "reason": null});
        let stopped = reply(&mut c, &mut rx, p, ("wake.stop", want), body);
        assert!(stopped.stopped && stopped.disabled_persisted == persist);
    }
}

#[test]
fn wake_feed_bounds_are_checked_before_sending() {
    let (mut c, mut rx) = online();
    assert!(now(c.wake_feed(&[])).is_err());
    assert!(now(c.wake_feed(&vec![0; MAX_WAKE_FEED_BYTES / 2 + 1])).is_err());
    assert!(rx.try_recv().is_err());
    let _full = c.wake_feed(&vec![0; MAX_WAKE_FEED_BYTES / 2]);
    assert_eq!(sent(&mut rx).1, "wake.feed");
}

#[test]
fn wake_errors_and_malformed_replies_surface_as_text() {
    let (mut c, mut rx) = online();
    let p = c.wake_status();
    let id = sent(&mut rx).0;
    let result = Err("wake module unavailable".to_owned());
    c.event(Event::Result { id, result });
    assert!(now(p).unwrap_err().contains("wake module unavailable"));
    let p = c.wake_status();
    let id = sent(&mut rx).0;
    let result = Ok(json!({"nope": 1}));
    c.event(Event::Result { id, result });
    assert!(now(p).unwrap_err().contains("unexpected"));
    c.phase = Phase::Lost;
    assert!(
        now(c.wake_start(&gesture()))
            .unwrap_err()
            .contains("Offline")
    );
    assert_eq!(c.wake.word.home(), None);
}

#[test]
fn wake_detected_is_accepted_only_from_the_listener_home() {
    let (mut c, _rx) = online();
    c.wake_word_event("event", &detected());
    assert!(c.wake.word.take_detected().is_none());
    let _pending = c.wake_start(&gesture());
    c.wake_word_event("other", &detected());
    assert!(c.wake.word.take_detected().is_none());
    c.wake_word_event("event", &detected());
    let hit = c.wake.word.take_detected().unwrap();
    assert_eq!((hit.phrase.as_str(), hit.profile), ("hey hermes", None));
    assert!(hit.start_new_session && c.wake.word.take_detected().is_none());
    c.wake.word.release();
    c.wake_word_event("event", &detected());
    assert!(c.wake.word.take_detected().is_none());
}

#[test]
fn wake_calls_stay_on_the_home_socket_after_an_agent_switch() {
    let (mut c, mut rx) = online();
    let _pending = c.wake_start(&gesture());
    assert_eq!(sent(&mut rx).1, "wake.start");
    let home = c.agent_slot();
    c.set_agents_for_test(vec!["default".into(), "beta".into()]);
    let beta = c.ensure_agent("beta").unwrap();
    let Ok(Command::Fork {
        commands: mut beta_rx,
        ..
    }) = rx.try_recv()
    else {
        panic!("expected fork")
    };
    assert!(c.activate(beta));
    while beta_rx.try_recv().is_ok() {}
    assert!(c.wake_listener_online());
    let _pause = c.wake_pause();
    let (_, method, params) = sent(&mut rx);
    assert_eq!(
        (method.as_str(), &params["profile"]),
        ("wake.pause", &json!("default"))
    );
    assert!(beta_rx.try_recv().is_err());
    assert_eq!((c.agent_slot(), c.wake.word.home()), (beta, Some(home)));
    // The phrase is heard on the parked home socket, not on the agent on screen.
    c.phase = Phase::Online;
    c.wake_word_event("event", &detected());
    assert!(c.wake.word.take_detected().is_none());
    c.parked.get_mut(&home).unwrap().phase = Phase::Lost;
    assert!(!c.wake_listener_online());
}
