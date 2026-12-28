//! Who may speak next. A provider runs one response at a time and answers the user first; Hermes'
//! sentences and progress lines wait here. Desktop `lib/realtime-socket-turns.ts`.

use std::collections::VecDeque;

use super::Ms;

const RELAYED_KEPT: usize = 16;
/// A response the server never confirms must not hold the slot.
const CONFIRM_MS: Ms = 2_500;
/// How long the user's own answer may take to start before other work goes on.
const ANSWER_MS: Ms = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Progress,
    /// The end of a long answer.
    Close,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Turn {
    Say(String),
    /// Ask the model for a response, to `note` when there is one.
    Respond(Option<String>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Slot {
    #[default]
    Free,
    Requested,
    Active,
}

/// What the server owes the user after they stop talking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Answer {
    #[default]
    None,
    Awaited,
    Running,
}

#[derive(Debug, Default)]
pub(super) struct Turns {
    slot: Slot,
    active: String,
    confirm_by: Option<Ms>,
    answer: Answer,
    answer_id: String,
    answer_by: Option<Ms>,
    user_speaking: bool,
    /// Lines to say, and whether each is Hermes' text.
    lines: VecDeque<(bool, String)>,
    waiting: VecDeque<(Kind, Option<String>)>,
    requesting_relayed: bool,
    relayed: VecDeque<String>,
    transcript: String,
    out: Vec<Turn>,
}

impl Turns {
    pub fn take(&mut self) -> Vec<Turn> {
        std::mem::take(&mut self.out)
    }

    /// Words said so far in the present response.
    pub fn words(&self) -> usize {
        self.transcript.split_whitespace().count()
    }

    pub fn said(&mut self, delta: &str) {
        self.transcript.push_str(delta);
    }

    /// Whether a response reads out Hermes' text.
    pub fn is_relayed(&self, response: &str) -> bool {
        let id = if response.is_empty() {
            &self.active
        } else {
            response
        };
        self.relayed.iter().any(|r| r == id)
    }

    pub fn created(&mut self, response: &str) {
        self.confirm_by = None;
        if self.slot == Slot::Requested && self.requesting_relayed && !response.is_empty() {
            self.relayed.push_back(response.to_owned());
            if self.relayed.len() > RELAYED_KEPT {
                self.relayed.pop_front();
            }
        }
        self.slot = Slot::Active;
        response.clone_into(&mut self.active);
        self.transcript.clear();
        if self.answer == Answer::Awaited {
            self.answer = Answer::Running;
            self.answer_by = None;
            response.clone_into(&mut self.answer_id);
        }
    }

    pub fn done(&mut self, response: &str, now: Ms) {
        if self.answer == Answer::Running
            && (self.answer_id.is_empty() || response == self.answer_id)
        {
            self.answer = Answer::None;
        }
        let other = !response.is_empty() && !self.active.is_empty() && response != self.active;
        if self.slot == Slot::Active && !other {
            self.release();
        }
        self.pump(now);
    }

    pub fn user_started(&mut self) {
        self.user_speaking = true;
        self.answer = Answer::None;
        self.answer_by = None;
        self.lines.clear();
    }

    pub fn user_stopped(&mut self, now: Ms) {
        self.user_speaking = false;
        self.answer = Answer::Awaited;
        self.answer_id.clear();
        self.answer_by = Some(now + ANSWER_MS);
    }

    /// `relayed`: the text is Hermes' answer, not a line of the voice's own.
    pub fn speak(&mut self, text: &str, relayed: bool, now: Ms) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        // The answer is here, so a progress line still waiting is out of date.
        if relayed {
            self.forget(Kind::Progress);
        }
        self.lines.push_back((relayed, text.to_owned()));
        self.pump(now);
    }

    pub fn request(&mut self, kind: Kind, note: Option<String>, now: Ms) {
        if kind == Kind::Progress && self.waiting.iter().any(|(k, _)| *k == Kind::Close) {
            return;
        }
        self.forget(Kind::Progress);
        self.waiting.push_back((kind, note));
        self.pump(now);
    }

    /// The request was replaced: nothing of its answer that waits is said.
    pub fn drop_relayed(&mut self) {
        self.lines.retain(|(relayed, _)| !relayed);
        self.forget(Kind::Close);
    }

    pub fn tick(&mut self, now: Ms) {
        if self.confirm_by.is_some_and(|at| now >= at) {
            self.release();
        }
        if self.answer_by.is_some_and(|at| now >= at) {
            self.answer_by = None;
            self.answer = Answer::None;
        }
        self.pump(now);
    }

    fn forget(&mut self, kind: Kind) {
        self.waiting.retain(|(k, _)| *k != kind);
    }

    fn release(&mut self) {
        self.confirm_by = None;
        self.slot = Slot::Free;
        self.active.clear();
    }

    fn pump(&mut self, now: Ms) {
        if self.slot != Slot::Free || self.user_speaking || self.answer != Answer::None {
            return;
        }
        let (relayed, turn) = if let Some((relayed, text)) = self.lines.pop_front() {
            (relayed, Turn::Say(text))
        } else if let Some((kind, note)) = self.waiting.pop_front() {
            (kind == Kind::Close, Turn::Respond(note))
        } else {
            return;
        };
        self.requesting_relayed = relayed;
        self.slot = Slot::Requested;
        self.active.clear();
        self.transcript.clear();
        self.confirm_by = Some(now + CONFIRM_MS);
        self.out.push(turn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(text: &str) -> Vec<Turn> {
        vec![Turn::Say(text.into())]
    }

    #[test]
    fn sentences_wait_for_the_one_before() {
        let mut t = Turns::default();
        t.speak("One.", true, 0);
        t.speak("Two.", true, 0);
        assert_eq!(t.take(), say("One."));
        t.created("r1");
        assert!(t.is_relayed("r1") && t.is_relayed(""));
        t.done("older", 10);
        assert_eq!(t.take(), []);
        t.done("r1", 20);
        assert_eq!(t.take(), say("Two."));
        // Never confirmed: the slot is free again after a while.
        t.speak("Three.", true, 30);
        t.tick(20 + CONFIRM_MS - 1);
        assert_eq!(t.take(), []);
        t.tick(20 + CONFIRM_MS);
        assert_eq!(t.take(), say("Three."));
    }

    #[test]
    fn the_users_answer_goes_first() {
        let mut t = Turns::default();
        t.speak("Reply.", true, 0);
        t.created("r1");
        t.speak("Rest.", true, 0);
        t.user_started();
        t.user_stopped(100);
        t.speak("New.", true, 100);
        t.done("r1", 110);
        assert_eq!(t.take(), say("Reply."));
        t.created("answer");
        assert!(!t.is_relayed("answer"));
        t.done("answer", 900);
        assert_eq!(t.take(), say("New."), "the cut reply's rest is gone");
        // No answer comes: the wait ends by itself.
        t.created("r2");
        t.done("r2", 950);
        t.user_started();
        t.user_stopped(1_000);
        t.speak("Later.", true, 1_000);
        t.tick(1_000 + ANSWER_MS - 1);
        assert_eq!(t.take(), []);
        t.tick(1_000 + ANSWER_MS);
        assert_eq!(t.take(), say("Later."));
    }

    #[test]
    fn stale_lines_are_never_said() {
        let mut t = Turns::default();
        t.speak("Hi.", false, 0);
        t.take();
        t.request(Kind::Progress, Some("a".into()), 0);
        t.request(Kind::Progress, Some("b".into()), 0);
        t.done("", 1);
        t.created("r");
        t.done("r", 2);
        assert_eq!(t.take(), [Turn::Respond(Some("b".into()))]);
        t.request(Kind::Progress, Some("c".into()), 3);
        t.speak("Answer.", true, 3);
        t.request(Kind::Close, Some("end".into()), 3);
        t.drop_relayed();
        t.created("p");
        t.done("p", 4);
        assert_eq!(t.take(), []);
    }
}
