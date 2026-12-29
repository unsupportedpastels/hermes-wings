use super::*;

fn status(selected: &str, mode: &str, ready: &[Engine]) -> Value {
    let mut engines = json!({});
    for e in Engine::ALL {
        let on = ready.contains(&e);
        engines[e.id()] = json!({"available": on, "reason": "No key."});
    }
    json!({"ok": true, "selected": selected, "mode": mode, "engines": engines})
}

/// What `fetch_status` makes of one answer of a gateway.
fn read_status(code: &str, body: &str) -> Result<Option<Value>, ProxyError> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let conn = Connection {
        url: format!("ws://{}/api/ws", listener.local_addr().unwrap()),
        token: "t".into(),
        profile: String::new(),
        oauth: false,
    };
    let (length, code, body) = (body.len(), code.to_owned(), body.to_owned());
    let gateway = std::thread::spawn(move || {
        let mut stream = crate::tests::accept_request(&listener);
        let _ = stream.read(&mut [0; 4096]).unwrap();
        write!(
            stream,
            "HTTP/1.1 {code}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
        )
        .unwrap();
    });
    let status = fetch_status(&conn, None);
    gateway.join().unwrap();
    status
}

#[test]
fn a_gateway_without_live_voice_leaves_normal_voice_alone() {
    let off = r#"{"ok": false, "enabled": false}"#;
    assert_eq!(read_status("200 OK", off).unwrap(), None);
    assert_eq!(read_status("404 Not Found", "{}").unwrap(), None);
    // A gateway that failed may still have an engine chosen: that is not the same.
    assert!(read_status("500 Internal Server Error", "{}").is_err());
    let normal = Start::Normal { instead_of: None };
    assert_eq!(choose(&Value::Null, &[]), normal);
}

#[test]
fn a_chosen_engine_starts_or_says_why_not() {
    let live = |engine| Start::Live {
        engine,
        auto: false,
        instead_of: None,
    };
    for e in [Engine::Grok, Engine::Gemini, Engine::ElevenLabs] {
        assert_eq!(choose(&status(e.id(), e.id(), &[e]), &[]), live(e));
        let why = Some("No key.".to_owned());
        assert_eq!(
            choose(&status(e.id(), e.id(), &[]), &[]),
            Start::Refused { engine: e, why }
        );
    }
    let gpt = choose(&status("gpt-live", "gpt-live", &Engine::ALL), &[]);
    let engine = Engine::Gpt;
    assert_eq!(gpt, Start::Refused { engine, why: None });
    let normal = Start::Normal { instead_of: None };
    assert_eq!(
        choose(&status("chained", "chained", &Engine::ALL), &[]),
        normal
    );
}

#[test]
fn auto_names_the_engine_it_passes_over() {
    let all = status("auto", "gpt-live", &Engine::ALL);
    let auto = |engine, instead_of| Start::Live {
        engine,
        auto: true,
        instead_of,
    };
    assert_eq!(choose(&all, &[]), auto(Engine::Grok, Some(Engine::Gpt)));
    let grok = status("auto", "grok-live", &[Engine::Grok, Engine::Gemini]);
    assert_eq!(choose(&grok, &[]), auto(Engine::Grok, None));
    assert_eq!(choose(&grok, &[Engine::Grok]), auto(Engine::Gemini, None));
    let eleven = status("auto", "chained", &[Engine::ElevenLabs]);
    assert_eq!(choose(&eleven, &[]), Start::Normal { instead_of: None });
}

#[test]
fn history_keeps_the_newest_turns_that_fit() {
    let turns = [
        (Speaker::User, "old  question".to_owned()),
        (Speaker::Voice, "x".repeat(9_000)),
        (Speaker::User, " ".to_owned()),
        (Speaker::Voice, "newest".to_owned()),
    ];
    let h = History::of_chat(&turns);
    assert_eq!(h.0.len(), 3);
    assert_eq!(h.0[0].1, "old question");
    assert_eq!(h.0[1].1.len(), TURN_CHARS);
    let sent = h.to_value();
    assert_eq!(sent[0]["content"][0]["type"], "input_text");
    assert_eq!(sent[2]["content"][0]["type"], "output_text");
    let many: Vec<_> = (0..40).map(|n| (Speaker::User, n.to_string())).collect();
    let h = History::of_chat(&many);
    assert_eq!((h.0.len(), h.0[23].1.as_str()), (HISTORY_TURNS, "39"));
}

#[test]
fn a_grant_never_prints_its_token() {
    let reply = json!({"ok": true, "token": "tok-secret", "url": "wss://voice.test/?t=url-secret",
                       "session_update": {"type": "session.update"}, "greeting": "Hi",
                       "auth_fallback": {"from": "subscription", "to": "api_key", "reason": "quota"}});
    let grant = read_grant(Engine::Grok, &reply).unwrap();
    assert!(
        grant
            .fallback
            .as_ref()
            .is_some_and(|f| f.quota && !f.to_nous)
    );
    assert!(!format!("{grant:?}").contains("secret"));
    let mut bare = reply;
    bare["token"] = json!("");
    assert!(read_grant(Engine::Grok, &bare).is_none());
}

#[test]
fn a_refusal_is_told_in_the_gateways_words() {
    assert_eq!(
        refusal(&json!({"detail": "No  xAI key."})).unwrap(),
        "No xAI key."
    );
    assert_eq!(
        refusal(&json!({"detail": {"message": "Quota."}})).unwrap(),
        "Quota."
    );
    assert_eq!(refusal(&json!({})), None);
}
