use super::super::cards::Kind;
use super::*;

const STEP: Ms = 200;

struct Sim {
    call: Call,
    chat: Chat,
    now: Ms,
}

impl Sim {
    fn new(busy: Busy) -> Self {
        Self {
            call: Call::new(StopPhrases::default(), busy),
            chat: Chat::default(),
            now: 10_000,
        }
    }

    fn say(&mut self, speaker: Speaker, text: &str) {
        let fragment = Fragment {
            id: 0,
            speaker,
            text: format!("{text} "),
            start: self.now,
            end: self.now,
            item: None,
            relayed: false,
        };
        self.call.event(Event::Said(fragment), self.now);
    }

    fn hand(&mut self, action: Action, request: Option<&str>) -> Vec<Do> {
        let handoff = Event::Handoff {
            action,
            request: request.map(str::to_owned),
            settled: true,
        };
        self.call.event(handoff, self.now);
        self.call.take()
    }

    /// The user asks and the voice hands it over.
    fn ask(&mut self, text: &str) -> Vec<Do> {
        self.say(Speaker::User, text);
        self.hand(Action::Ask, Some(&format!("The user wants: {text}")))
    }

    fn run(&mut self, ms: Ms) -> Vec<Do> {
        for _ in 0..ms / STEP {
            self.now += STEP;
            self.call.tick(self.chat.clone(), self.now);
        }
        self.call.take()
    }

    fn works(&mut self) -> Vec<Do> {
        self.chat.busy = true;
        self.chat.reply = None;
        self.run(2_000)
    }

    fn reply(&mut self, text: &str) {
        self.chat.reply = Some(text.to_owned());
    }
}

fn texts(out: &[Do]) -> Vec<&str> {
    out.iter()
        .filter_map(|d| match d {
            Do::Speak(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn submits(out: &[Do]) -> Vec<(&str, &str)> {
    out.iter()
        .filter_map(|d| match d {
            Do::Submit { text, context } => Some((text.as_str(), context.as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_request_becomes_a_message_in_the_users_words_and_its_answer_is_read() {
    let mut s = Sim::new(Busy::Interrupt);
    let out = s.ask("Check the build.");
    let (text, context) = submits(&out)[0];
    assert_eq!(text, "Check the build.");
    assert!(
        context.contains("restatement of the request: The user wants"),
        "{context}"
    );
    assert!(!out.contains(&Do::Interrupt));
    assert_eq!(s.call.status(), Status::Thinking);
    s.works();
    s.reply("It is green. All tests");
    assert_eq!(texts(&s.run(400)), ["It is green."]);
    s.reply("It is green. All tests passed.");
    s.chat.busy = false;
    let out = s.run(4_000);
    assert_eq!(texts(&out), ["All tests passed."]);
    assert_eq!(out.iter().filter(|d| **d == Do::ReplyTaken).count(), 1);
    assert_eq!(s.call.status(), Status::Listening);
    // The voice then knows that it is over, and is told once.
    assert!(
        matches!(out.last(), Some(Do::Think(n)) if n.contains("already said")),
        "{out:?}"
    );
    s.chat.reply = None;
    assert_eq!(s.run(3_000), []);
}

#[test]
fn an_answer_waits_until_nobody_speaks() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Check the build.");
    s.works();
    s.call.event(Event::Speaking(true), s.now);
    s.reply("It is green. And");
    assert_eq!(texts(&s.run(3_000)), Vec::<&str>::new());
    s.call.event(Event::Speaking(false), s.now);
    assert_eq!(texts(&s.run(400)), Vec::<&str>::new());
    assert_eq!(texts(&s.run(400)), ["It is green."]);
}

#[test]
fn a_newer_request_stops_the_running_turn_and_its_answer() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Check the build.");
    s.works();
    let out = s.ask("Check the weather in Rome.");
    let at = |want: &Do| out.iter().position(|d| d == want).unwrap();
    assert!(at(&Do::Interrupt) < at(&Do::ReplyTaken) && out.contains(&Do::DropReply));
    assert_eq!(submits(&out)[0].0, "Check the weather in Rome.");
    // The old turn still runs for a moment: what it writes is not the answer.
    s.reply("The build is green.");
    assert_eq!(texts(&s.run(1_000)), Vec::<&str>::new());
    s.chat.reply = None;
    s.chat.busy = false;
    s.run(400);
    s.works();
    s.reply("It is sunny. And");
    assert_eq!(texts(&s.run(2_000)), ["It is sunny."]);
    // Gemini repeats a hand-off.
    assert_eq!(
        s.hand(
            Action::Ask,
            Some("the user wants check the weather in rome")
        ),
        []
    );
}

#[test]
fn a_change_goes_into_the_running_turn_or_becomes_a_request() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Plan a trip.");
    s.works();
    s.say(Speaker::User, "Make it Rome.");
    let out = s.hand(Action::Steer, Some("Rome"));
    let steer = Do::Steer {
        text: "Make it Rome.".into(),
        redirect: true,
    };
    assert_eq!(out, [Do::DropReply, steer]);
    s.call.steered(true, s.now);
    assert_eq!(s.call.take(), []);
    s.say(Speaker::User, "In May.");
    s.hand(Action::Steer, None);
    s.call.steered(false, s.now);
    assert_eq!(submits(&s.call.take())[0].0, "In May.");
}

#[test]
fn requests_can_wait_for_the_running_turn() {
    let mut s = Sim::new(Busy::Queue);
    s.ask("Check the build.");
    s.works();
    let out = s.ask("Check the weather in Rome.");
    assert_eq!(out.len(), 1, "{out:?}");
    s.reply("Green.");
    s.chat.busy = false;
    assert_eq!(texts(&s.run(4_000)), ["Green."]);
    assert_eq!(s.call.status(), Status::Thinking);
    s.works();
    s.reply("Sunny. And");
    assert_eq!(texts(&s.run(400)), ["Sunny."]);
}

#[test]
fn cancelling_stops_everything_the_voice_asked_for() {
    let mut s = Sim::new(Busy::Queue);
    s.ask("Check the build.");
    s.works();
    s.ask("Check the weather in Rome.");
    s.say(Speaker::User, "Cancel that.");
    let out = s.hand(Action::Cancel, None);
    let want = [
        Do::Interrupt,
        Do::CancelQueued,
        Do::DropReply,
        Do::ReplyTaken,
    ];
    assert_eq!(out, want);
    s.chat.busy = false;
    s.run(2_000);
    let out = s.ask("Tell me the time in Rome.");
    assert_eq!(submits(&out)[0].0, "Tell me the time in Rome.");
}

#[test]
fn a_permission_is_asked_once_and_only_a_clear_answer_counts() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Delete the folder.");
    s.works();
    s.chat.card = Some(Card {
        key: "approval:1".into(),
        kind: Kind::Permission,
        say: "Should it go ahead?".into(),
        choices: Vec::new(),
    });
    assert_eq!(texts(&s.run(4_000)), ["Should it go ahead?"]);
    s.call.event(Event::Speaking(true), s.now);
    s.run(400);
    s.call.event(Event::Speaking(false), s.now);
    s.run(800);
    s.say(Speaker::User, "Which folder is it?");
    let out = s.run(2_000);
    assert!(!out.iter().any(|d| matches!(d, Do::Card { .. })), "{out:?}");
    s.say(Speaker::User, "Yes, go ahead.");
    let card = |answer| Do::Card {
        key: "approval:1".into(),
        answer,
    };
    let out = s.run(2_000);
    assert_eq!(out, [card(Answer::AllowOnce)]);
    // The hand-off that follows for the same words is not a new request.
    assert_eq!(s.hand(Action::Ask, Some("Go ahead")), []);
    // A second yes is not sent, unless the first one did not arrive.
    s.say(Speaker::User, "Yes.");
    let again = s.run(2_000);
    assert!(!again.contains(&card(Answer::AllowOnce)));
    s.call.card_refused();
    s.say(Speaker::User, "No.");
    assert!(s.run(2_000).contains(&card(Answer::Deny)));
}

#[test]
fn a_card_that_was_not_read_out_cannot_be_answered() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Delete the folder.");
    s.works();
    s.call.event(Event::Speaking(true), s.now);
    s.chat.card = Some(Card {
        key: "approval:1".into(),
        kind: Kind::Permission,
        say: "Should it go ahead?".into(),
        choices: Vec::new(),
    });
    s.say(Speaker::User, "Yes.");
    let out = s.run(2_000);
    assert!(!out.iter().any(|d| matches!(d, Do::Card { .. })), "{out:?}");
}

#[test]
fn a_status_question_is_no_request() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Check the build.");
    s.chat.note = Some("reading".into());
    s.works();
    assert_eq!(s.run(1_000), [Do::Think("reading".into())]);
    s.say(Speaker::User, "How's it going?");
    assert_eq!(s.hand(Action::Ask, Some("How is it going?")), []);
    s.say(Speaker::User, "Use the main branch. How's it going?");
    let out = s.hand(Action::Steer, None);
    assert!(matches!(&out[1], Do::Steer { text, .. } if text == "Use the main branch."));
}

#[test]
fn stop_ends_the_call_only_when_nothing_follows() {
    let mut s = Sim::new(Busy::Interrupt);
    s.say(Speaker::User, "Stop.");
    s.run(2_000);
    s.say(Speaker::User, "Actually, wait.");
    assert!(!s.run(5_000).contains(&Do::HangUp));
    s.say(Speaker::User, "Stop.");
    assert!(s.run(3_200).contains(&Do::HangUp));
}

#[test]
fn a_voice_that_made_the_words_up_sends_nothing() {
    let mut s = Sim::new(Busy::Interrupt);
    s.say(Speaker::Voice, "What about the weather?");
    assert_eq!(s.hand(Action::Ask, None), []);
}

#[test]
fn a_long_task_gets_few_spoken_lines_and_a_stopped_one_none() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Check the build.");
    s.chat.busy = true;
    let lines = |out: Vec<Do>| out.iter().filter(|d| matches!(d, Do::Progress(_))).count();
    assert_eq!(lines(s.run(11_800)), 0);
    assert_eq!(lines(s.run(400)), 1);
    // The same status again waits longer each time.
    assert_eq!(lines(s.run(100_000)), 1);
    s.reply("Half an answer. ");
    s.chat.stopped = true;
    s.chat.busy = false;
    let out = s.run(3_000);
    assert!(texts(&out).is_empty() && out.contains(&Do::DropReply));
    assert_eq!(s.call.status(), Status::Listening);
}

#[test]
fn a_refused_message_is_said() {
    let mut s = Sim::new(Busy::Interrupt);
    s.ask("Check the build.");
    s.call.submitted(false);
    assert_eq!(texts(&s.call.take()), [UNREACHABLE]);
    assert_eq!(s.call.status(), Status::Listening);
}
