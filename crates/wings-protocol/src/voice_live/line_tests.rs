use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use base64::Engine as _;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, WebSocket, accept};

use super::*;
use crate::voice_live::Action;

const WAIT: Duration = Duration::from_secs(20);

/// A provider on this computer, and the gateway that hands out its token.
struct Fake {
    engine: Engine,
    url: String,
    mints: Mutex<Vec<Mint>>,
}

impl Dial for Fake {
    fn mint(&self, wanted: &Mint) -> Result<Grant, String> {
        self.mints.lock().unwrap().push(wanted.clone());
        Ok(Grant {
            engine: self.engine,
            token: "tok".into(),
            url: self.url.clone(),
            setup: json!({"type": "session.update"}),
            model: "live".into(),
            voice: String::new(),
            greeting: "Hey.".into(),
            fallback: None,
        })
    }

    fn open(&self, grant: &Grant) -> Result<UpstreamWsStream, String> {
        socket::open(grant)
    }
}

#[derive(Debug, PartialEq)]
enum Heard {
    Play(usize),
    Stop,
}

struct Speaker(Sender<Heard>);

impl Loud for Speaker {
    fn play(&mut self, samples: Vec<i16>) {
        let _ = self.0.send(Heard::Play(samples.len()));
    }

    fn stop(&mut self) {
        let _ = self.0.send(Heard::Stop);
    }
}

type Peer = WebSocket<TcpStream>;

/// Reads until the call sends a message that `want` accepts. `None`: it hung up.
fn wait(peer: &mut Peer, want: impl Fn(&Value) -> bool) -> Option<Value> {
    loop {
        match peer.read().ok()? {
            Message::Text(text) => {
                let message: Value = serde_json::from_str(&text).unwrap();
                if want(&message) {
                    return Some(message);
                }
            }
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

fn send(peer: &mut Peer, message: Value) {
    peer.send(Message::text(message.to_string())).unwrap();
}

struct Phone {
    commands: Sender<Command>,
    signals: Receiver<Signal>,
    sound: Receiver<Heard>,
    fake: Arc<Fake>,
    line: std::thread::JoinHandle<()>,
    provider: std::thread::JoinHandle<()>,
}

fn call(engine: Engine, provider: impl FnOnce(&TcpListener) + Send + 'static) -> Phone {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let provider = std::thread::spawn(move || provider(&listener));
    let fake = Arc::new(Fake {
        engine,
        url,
        mints: Mutex::default(),
    });
    let (commands, inbox) = channel();
    let (tell, signals) = channel();
    let (heard, sound) = channel();
    let dial = Arc::clone(&fake);
    let line = std::thread::spawn(move || {
        run(
            engine,
            History::default(),
            dial,
            Box::new(Speaker(heard)),
            &inbox,
            |signal| {
                let _ = tell.send(signal);
            },
        );
    });
    Phone {
        commands,
        signals,
        sound,
        fake,
        line,
        provider,
    }
}

impl Phone {
    fn until(&self, want: impl Fn(&Signal) -> bool) -> Signal {
        loop {
            let signal = self.signals.recv_timeout(WAIT).expect("a signal");
            if want(&signal) {
                return signal;
            }
        }
    }
}

fn answer(listener: &TcpListener) -> Peer {
    let stream = listener.accept().unwrap().0;
    // A failing test ends here instead of waiting for ever.
    stream.set_read_timeout(Some(WAIT)).unwrap();
    accept(stream).unwrap()
}

fn sound(ms: usize) -> String {
    base64::engine::general_purpose::STANDARD.encode(vec![0; ms * 48])
}

#[test]
fn a_whole_call_listens_speaks_is_interrupted_and_hands_over() {
    let phone = call(Engine::Grok, |listener| {
        let mut peer = answer(listener);
        wait(&mut peer, |m| m["type"] == "session.update").unwrap();
        send(&mut peer, json!({"type": "session.updated"}));
        wait(&mut peer, |m| m.to_string().contains("Hey.")).unwrap();
        let reply = json!({"id": "r1"});
        send(
            &mut peer,
            json!({"type": "response.created", "response": reply}),
        );
        let audio = json!({"type": "response.output_audio.delta", "item_id": "i1",
                           "delta": sound(60_000)});
        send(&mut peer, audio);
        // The user's sound arrives, so the provider hears them over the voice.
        wait(&mut peer, |m| m["type"] == "input_audio_buffer.append").unwrap();
        send(
            &mut peer,
            json!({"type": "input_audio_buffer.speech_started"}),
        );
        let cut = wait(&mut peer, |m| m["type"] == "conversation.item.truncate").unwrap();
        assert!(cut["audio_end_ms"].as_u64().unwrap() < 60_000);
        let cut = json!({"id": "r1", "status": "cancelled"});
        send(&mut peer, json!({"type": "response.done", "response": cut}));
        send(
            &mut peer,
            json!({"type": "input_audio_buffer.speech_stopped"}),
        );
        let words = "conversation.item.input_audio_transcription.completed";
        send(&mut peer, json!({"type": words, "transcript": "Check it."}));
        let item = json!({"type": "function_call", "call_id": "c", "name": "ask_hermes",
                          "arguments": "{}", "status": "completed"});
        send(
            &mut peer,
            json!({"type": "response.output_item.done", "item": item}),
        );
        wait(&mut peer, |m| m.to_string().contains("All green.")).unwrap();
        send(&mut peer, json!({"type": "error", "message": "said"}));
        assert_eq!(wait(&mut peer, |_| false), None, "the call hangs up");
    });
    phone.until(|s| matches!(s, Signal::Connected { fallback: None }));
    phone.until(|s| *s == Signal::Event(Event::Speaking(true)));
    assert_eq!(phone.sound.recv_timeout(WAIT), Ok(Heard::Play(60_000 * 24)));
    let mic = |over| Command::Mic {
        pcm: vec![0; PIECE],
        voice: true,
        over,
    };
    phone.commands.send(mic(true)).unwrap();
    assert_eq!(phone.sound.recv_timeout(WAIT), Ok(Heard::Stop));
    phone.until(|s| {
        let handoff = Event::Handoff {
            action: Action::Ask,
            request: None,
            settled: true,
        };
        *s == Signal::Event(handoff)
    });
    phone
        .commands
        .send(Command::Speak("All green.".into()))
        .unwrap();
    phone.until(|s| *s == Signal::Event(Event::Error("said".into())));
    phone.commands.send(Command::HangUp).unwrap();
    phone
        .provider
        .join()
        .unwrap_or_else(|_| panic!("the provider's side failed"));
}

#[test]
fn dropping_the_call_hangs_up_and_silences_it() {
    let phone = call(Engine::Grok, |listener| {
        let mut peer = answer(listener);
        assert_eq!(wait(&mut peer, |_| false), None);
    });
    phone.until(|s| matches!(s, Signal::Connected { .. }));
    drop(phone.commands);
    phone.line.join().unwrap();
    phone.provider.join().unwrap();
    assert_eq!(phone.sound.try_iter().last(), Some(Heard::Stop));
    assert_eq!(phone.signals.try_iter().count(), 0, "no end is announced");
}

#[test]
fn a_muted_call_sends_no_sound() {
    let phone = call(Engine::Grok, |listener| {
        let mut peer = answer(listener);
        send(&mut peer, json!({"type": "session.updated"}));
        send(&mut peer, json!({"type": "error", "message": "ready"}));
        let is_sound = |m: &Value| m["type"] == "input_audio_buffer.append";
        let first = wait(&mut peer, |m| {
            is_sound(m) || m.to_string().contains("[Task status]")
        });
        assert!(!is_sound(&first.unwrap()));
    });
    phone.commands.send(Command::Mute(true)).unwrap();
    phone.until(|s| matches!(s, Signal::Event(Event::Error(_))));
    let pcm = vec![9; PIECE * 4];
    let (voice, over) = (true, false);
    phone
        .commands
        .send(Command::Mic { pcm, voice, over })
        .unwrap();
    phone
        .commands
        .send(Command::Think("reading".into()))
        .unwrap();
    phone.provider.join().unwrap();
    phone.commands.send(Command::HangUp).unwrap();
    phone.line.join().unwrap();
}

#[test]
fn gemini_moves_to_a_new_connection_without_ending_the_call() {
    let phone = call(Engine::Gemini, |listener| {
        let mut peer = answer(listener);
        wait(&mut peer, |m| m["setup"]["model"] == "models/live").unwrap();
        send(&mut peer, json!({"setupComplete": {}}));
        let handle = json!({"resumable": true, "newHandle": "h1"});
        send(&mut peer, json!({"sessionResumptionUpdate": handle}));
        send(&mut peer, json!({"goAway": {"timeLeft": "5s"}}));
        let mut second = answer(listener);
        wait(&mut second, |m| m["setup"].is_object()).unwrap();
        send(&mut second, json!({"setupComplete": {}}));
        let words = json!({"inputTranscription": {"text": "Still there?"}});
        send(&mut second, json!({"serverContent": words}));
        let _ = second.close(None);
        while second.read().is_ok() {}
    });
    phone.until(|s| matches!(s, Signal::Event(Event::Said(f)) if f.text == "Still there?"));
    let mints = phone.fake.mints.lock().unwrap();
    assert_eq!(mints[1].resume.as_deref(), Some("h1"));
}

#[test]
fn a_provider_that_says_no_ends_the_call_with_its_words() {
    let phone = call(Engine::ElevenLabs, |listener| {
        // Not a WebSocket server.
        drop(listener.accept().unwrap());
    });
    let ended = phone.until(|s| matches!(s, Signal::Ended { .. }));
    let why = "Could not connect to ElevenLabs.".to_owned();
    let end = End::Refused(why);
    assert_eq!(ended, Signal::Ended { end, seconds: 0 });
}

#[test]
fn a_hushed_voice_goes_on_where_it_would_be_by_then() {
    let (heard, sound) = channel();
    let mut player = Player {
        loud: Box::new(Speaker(heard)),
        rest: VecDeque::new(),
        ends: 0,
        hushed: false,
    };
    player.play(vec![0; 24_000], 1_000);
    player.hush(true, 1_200);
    player.play(vec![0; 24_000], 1_300);
    player.hush(false, 1_500);
    let want = [Heard::Play(24_000), Heard::Stop, Heard::Play(36_000)];
    assert_eq!(sound.try_iter().collect::<Vec<_>>(), want);
}
