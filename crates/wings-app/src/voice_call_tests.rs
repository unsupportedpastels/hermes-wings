use std::sync::atomic::Ordering;

use gpui::{BorrowAppContext, TestAppContext};
use serde_json::json;
use wings_composer::model::ComposerAction as CA;
use wings_composer::voice_ui::{TalkStatus, VoiceAction};
use wings_protocol::core::Client;
use wings_protocol::voice_live::line::{Command, Signal};
use wings_protocol::voice_live::{Action, End, Event, Fragment, Speaker};

use super::*;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::voice_conv::tests::Rig;

pub(super) fn status(selected: &str, mode: &str, ready: &[Engine]) -> Value {
    let mut engines = json!({});
    for e in ready {
        engines[e.id()] = json!({"available": true});
    }
    json!({"ok": true, "selected": selected, "mode": mode, "engines": engines})
}

pub(super) struct Phone {
    pub(super) r: Rig,
    /// When the newest words were said.
    at: u64,
}

impl Phone {
    /// Presses the voice button with these settings.
    pub(super) fn press(cx: &mut TestAppContext, status: Value) -> Self {
        let mut r = Rig::new(cx);
        *r.io.live.lock().unwrap() = Some(status);
        r.act(CA::Voice(VoiceAction::ToggleTalk));
        Self { r, at: 0 }
    }

    /// A call that is connected and listens.
    pub(super) fn call(cx: &mut TestAppContext) -> Self {
        let engine = Engine::Grok;
        let mut p = Self::press(cx, status(engine.id(), engine.id(), &[engine]));
        assert_eq!(p.r.status(), Some(TalkStatus::Idle));
        assert_eq!(
            p.r.io.open(),
            0,
            "nothing listens before the engine answers"
        );
        p.signal(Signal::Connected { fallback: None });
        assert_eq!(
            (p.r.status(), p.r.io.open()),
            (Some(TalkStatus::Listening), 1)
        );
        p.commands();
        p
    }

    pub(super) fn signal(&mut self, signal: Signal) {
        let to = self.r.io.lines.lock().unwrap().last().unwrap().2.clone();
        to.try_send(signal).unwrap();
        self.r.vcx.run_until_parked();
    }

    pub(super) fn event(&mut self, event: Event) {
        self.signal(Signal::Event(event));
    }

    pub(super) fn say(&mut self, speaker: Speaker, text: &str) {
        self.at += 100;
        self.event(Event::Said(Fragment {
            id: 0,
            speaker,
            text: format!("{text} "),
            start: self.at,
            end: self.at,
            item: None,
            relayed: false,
        }));
    }

    pub(super) fn ask(&mut self, text: &str) {
        self.say(Speaker::User, text);
        self.event(Event::Handoff {
            action: Action::Ask,
            request: Some(text.to_owned()),
            settled: true,
        });
    }

    pub(super) fn commands(&self) -> Vec<Command> {
        let lines = self.r.io.lines.lock().unwrap();
        lines.last().unwrap().1.try_iter().collect()
    }

    pub(super) fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 200 {
            let step = std::time::Duration::from_millis(200);
            self.r.vcx.executor().advance_clock(step);
            self.r.vcx.run_until_parked();
        }
    }

    pub(super) fn client(&mut self, f: impl FnOnce(&mut Client)) {
        self.r
            .vcx
            .update(|_, cx| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)));
    }

    pub(super) fn toasts(&mut self) -> Vec<ToastItem> {
        self.r.ws(|ws, _| ws.shell.toasts.clone())
    }

    pub(super) fn calls(&self) -> usize {
        self.r.io.lines.lock().unwrap().len()
    }
}

pub(super) fn spoken(commands: &[Command]) -> Vec<&str> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Speak(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_call_sends_requests_reads_answers_and_hangs_up(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.ask("Check the build.");
    assert_eq!(p.r.sent(), ["Check the build."]);
    assert_eq!(p.r.status(), Some(TalkStatus::Thinking));
    p.wait(400);
    p.r.reply("It is green.");
    p.wait(4_000);
    assert_eq!(spoken(&p.commands()), ["It is green."]);
    assert_eq!(p.r.status(), Some(TalkStatus::Listening));
    p.r.act(CA::Voice(VoiceAction::EndTalk));
    assert_eq!(p.commands(), [Command::HangUp, Command::HangUp]);
    p.r.assert_released("End");
}

#[gpui::test]
fn the_microphone_goes_to_the_line_and_mute_closes_it(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.r.hear(0.5, 240);
    let sound = |c: &Command| {
        matches!(
            c,
            Command::Mic {
                voice: true,
                over: false,
                ..
            }
        )
    };
    assert!(p.commands().iter().all(sound));
    p.event(Event::Speaking(true));
    p.r.hear(0.0, 640);
    // The sound of these tests is not cleaned, so the voice's echo is left out.
    let silent = |c: &Command| matches!(c, Command::Mic { pcm, .. } if pcm.iter().all(|s| *s == 0));
    p.r.hear(0.1, 80);
    assert!(p.commands().iter().all(silent));
    p.r.hear(0.9, 800);
    let over = |c: &&Command| matches!(c, Command::Mic { over: true, .. });
    assert_eq!(p.commands().iter().filter(over).count(), 1);
    p.r.act(CA::Voice(VoiceAction::ToggleMute));
    assert_eq!(
        (p.r.io.open(), p.commands()),
        (0, vec![Command::Mute(true)])
    );
    p.r.act(CA::Voice(VoiceAction::ToggleMute));
    assert_eq!(
        (p.r.io.open(), p.commands()),
        (1, vec![Command::Mute(false)])
    );
}

#[gpui::test]
fn leaving_the_chat_in_any_way_ends_the_call(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    type Exit = fn(&mut Ws, &mut Cx<'_>);
    let exits: [(&str, Exit); 4] = [
        ("the Talk shortcut", |ws, cx| {
            voice_conv::handle(ws, VoiceAction::ToggleTalk, cx);
        }),
        ("another agent", |ws, _| {
            ws.workspace.active_profile = "other".into();
            voice_ctrl::cancel_if_disconnected(ws);
            ws.workspace.active_profile = String::new();
        }),
        ("a new connection", |ws, _| {
            ws.live.connection_generation += 1;
            voice_ctrl::cancel_if_disconnected(ws);
        }),
        ("a closed tab", |ws, _| voice_ctrl::cancel_voice(ws)),
    ];
    for (what, exit) in exits {
        p.r.ws(exit);
        assert!(p.commands().contains(&Command::HangUp), "{what}");
        p.r.assert_released(what);
        p.r.act(CA::Voice(VoiceAction::ToggleTalk));
        p.signal(Signal::Connected { fallback: None });
        assert_eq!(p.r.io.open(), 1, "{what}");
        p.commands();
    }
}

#[gpui::test]
fn an_engine_that_cannot_run_is_never_replaced_silently(cx: &mut TestAppContext) {
    let gpt = Engine::Gpt;
    let mut p = Phone::press(cx, status(gpt.id(), gpt.id(), &[gpt]));
    assert_eq!((p.calls(), p.r.io.opened.load(Ordering::SeqCst)), (0, 0));
    p.r.assert_released("a refusal");
    let toast = p.toasts().pop().unwrap();
    assert_eq!(toast.title, "GPT-Live could not start");
    assert_eq!(toast.action_label.as_deref(), Some(t::USE_NORMAL));
    let command = toast.action_command.unwrap();
    let rest = command.strip_prefix(COMMAND_PREFIX).unwrap().to_owned();
    p.r.ws(|ws, cx| run(ws, &rest, cx));
    assert_eq!((p.r.status(), p.calls()), (Some(TalkStatus::Listening), 0));
}

#[gpui::test]
fn a_provider_that_refuses_ends_the_call_with_its_reason(cx: &mut TestAppContext) {
    let engine = Engine::Gemini;
    let mut p = Phone::press(cx, status(engine.id(), engine.id(), &[engine]));
    let end = End::Refused("Out of quota for tok-secret-42.".into());
    p.signal(Signal::Ended { end, seconds: 1 });
    p.r.assert_released("a refusal");
    let toast = p.toasts().pop().unwrap();
    assert_eq!(toast.title, "Gemini Live could not start");
    let why = toast.message.unwrap();
    assert!(
        why.contains("Out of quota") && !why.contains("secret"),
        "{why}"
    );
}

#[gpui::test]
fn auto_goes_to_the_next_engine_and_says_so(cx: &mut TestAppContext) {
    let ready = [Engine::Grok, Engine::Gemini];
    let mut p = Phone::press(cx, status("auto", "grok-live", &ready));
    let refused = || Signal::Ended {
        end: End::Refused("no".into()),
        seconds: 0,
    };
    p.signal(refused());
    assert_eq!(
        (p.calls(), p.r.io.lines.lock().unwrap()[1].0),
        (2, Engine::Gemini)
    );
    let said = |p: &mut Phone, text| p.toasts().iter().any(|t| t.title.contains(text));
    assert!(said(&mut p, "Auto is using Gemini Live"));
    p.signal(refused());
    assert!(said(&mut p, "Auto is using Voice Chat (not live)"));
    assert_eq!((p.calls(), p.r.status()), (2, Some(TalkStatus::Listening)));
}

#[gpui::test]
fn a_lost_call_offers_another_one(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.say(Speaker::Voice, "Hello!");
    let end = End::ConnectionLost;
    p.signal(Signal::Ended { end, seconds: 65 });
    p.r.assert_released("a lost connection");
    let toast = p.toasts().pop().unwrap();
    assert_eq!(
        toast.message.as_deref(),
        Some("The live voice chat lost its connection. (65s)")
    );
    assert_eq!(p.calls(), 1, "no call starts by itself");
    p.r.ws(|ws, cx| run(ws, AGAIN, cx));
    assert_eq!(p.calls(), 2);
}

/// Puts a permission request into the chat.
pub(super) fn permission(p: &mut Phone, id: &str, runs_on: &str) {
    let data = json!({"command": "rm -r out", "description": "delete the folder out",
                      "choices": ["once", "always", "deny"], "env_type": runs_on,
                      "runs_on": runs_on});
    p.client(|c| c.tabs[0].chat.ask(json!(id), Some(0), true, data));
}

pub(super) fn answers(p: &mut Phone) -> Vec<Value> {
    p.r.answers("approval.respond")
}

#[gpui::test]
fn a_permission_is_read_out_and_only_ever_allowed_once(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.ask("Clean up.");
    p.client(|c| c.tabs[0].chat.busy = true);
    permission(&mut p, "a1", "local");
    p.wait(3_000);
    let asked = "Hermes wants to run rm -r out. Should it go ahead? Say yes or no.";
    assert_eq!(spoken(&p.commands()), [asked]);
    p.event(Event::Speaking(true));
    p.wait(400);
    p.event(Event::Speaking(false));
    p.wait(800);
    p.say(Speaker::User, "Always allow that.");
    p.wait(3_000);
    assert_eq!(answers(&mut p), Vec::<Value>::new());
    p.say(Speaker::User, "Yes, go ahead.");
    p.wait(3_000);
    let answers = answers(&mut p);
    assert_eq!((answers.len(), &answers[0]["choice"]), (1, &json!("once")));
}

#[gpui::test]
fn what_runs_on_this_computer_is_never_allowed_by_voice(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.ask("Clean up.");
    p.client(|c| c.tabs[0].chat.busy = true);
    permission(&mut p, "a1", "device");
    p.wait(3_000);
    assert_eq!(spoken(&p.commands()), [t::NEEDS_SCREEN]);
    for words in ["Yes.", "Go ahead.", "No."] {
        p.say(Speaker::User, words);
        p.wait(3_000);
    }
    assert_eq!(answers(&mut p), Vec::<Value>::new());
}

#[gpui::test]
fn small_talk_stays_in_the_chat_and_is_never_sent(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.say(Speaker::User, "Good morning.");
    p.say(Speaker::Voice, "Good morning! What can I do?");
    p.wait(6_000);
    let shown = p.r.ws(|ws, _| {
        let messages = &ws.workspace.transcript.messages;
        let lines = messages.iter().filter(|m| m.notice_kind.is_some());
        lines.map(|m| m.content.clone()).collect::<Vec<_>>()
    });
    assert_eq!(shown, ["Good morning.", "Good morning! What can I do?"]);
    assert!(p.r.sent().is_empty());
}

#[gpui::test]
fn nothing_is_asked_or_called_before_the_user_starts(cx: &mut TestAppContext) {
    let r = Rig::new(cx);
    let engine = Engine::Grok;
    *r.io.live.lock().unwrap() = Some(status(engine.id(), engine.id(), &[engine]));
    let step = std::time::Duration::from_secs(60);
    r.vcx.executor().advance_clock(step);
    r.vcx.run_until_parked();
    assert_eq!(r.io.lines.lock().unwrap().len(), 0);
    assert_eq!(r.io.opened.load(Ordering::SeqCst), 0);
}
