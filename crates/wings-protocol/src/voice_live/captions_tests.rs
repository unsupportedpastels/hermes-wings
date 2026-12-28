use super::*;
use Speaker::{User, Voice};

struct Talk {
    captions: Captions,
    next: u64,
}

impl Talk {
    fn new() -> Self {
        let captions = Captions {
            after: Some(7),
            ..Captions::default()
        };
        Self { captions, next: 0 }
    }

    fn say(&mut self, speaker: Speaker, text: &str, now: Ms, relayed: bool, item: Option<&str>) {
        self.next += 1;
        let fragment = Fragment {
            id: self.next,
            speaker,
            text: text.into(),
            start: now,
            end: now,
            item: item.map(str::to_owned),
            relayed,
        };
        self.captions.said(&fragment, now);
    }

    fn shown(&mut self, now: Ms) -> Vec<(Speaker, String)> {
        self.captions.tick(now, false);
        self.captions.tick(now, false);
        let lines = self.captions.take_lines();
        lines.into_iter().map(|l| (l.speaker, l.text)).collect()
    }
}

#[test]
fn small_talk_shows_in_the_order_it_was_said() {
    let mut t = Talk::new();
    t.say(User, "Hey, how ", 0, false, None);
    t.say(User, "are you? ", 200, false, None);
    assert_eq!(t.captions.interim(), "Hey, how are you?");
    t.say(Voice, "Doing well.", 1_000, false, Some("a"));
    assert_eq!(t.shown(2_300), []);
    let want = [
        (User, "Hey, how are you?".into()),
        (Voice, "Doing well.".into()),
    ];
    assert_eq!(t.shown(3_900), want);
    assert_eq!(
        (t.captions.take_filed(), t.captions.interim()),
        (vec![2], String::new())
    );
}

#[test]
fn a_request_and_what_is_read_for_hermes_are_not_repeated() {
    let mut t = Talk::new();
    t.say(User, "Book a table", 0, false, None);
    t.say(Voice, "On it.", 500, false, Some("a"));
    t.captions.delegated(600, false);
    assert_eq!(t.captions.interim(), "");
    assert_eq!(t.shown(3_000), [(Voice, "On it.".into())]);
    t.say(Voice, "Done, it is", 4_000, true, Some("b"));
    t.say(Voice, " at eight.", 4_100, true, Some("b"));
    assert_eq!(t.shown(9_000), []);
}

#[test]
fn a_reading_that_follows_the_voices_own_words_is_told_apart() {
    let mut t = Talk::new();
    t.say(Voice, "Let me", 0, false, None);
    t.say(Voice, " see. The answer is 4.", 100, true, None);
    assert_eq!(t.shown(3_000), [(Voice, "Let me see.".into())]);
}

#[test]
fn an_interrupted_line_keeps_what_was_heard() {
    let mut t = Talk::new();
    t.say(Voice, "one two three", 0, false, Some("a"));
    t.captions.cut("a", "one");
    assert_eq!(t.shown(3_000), [(Voice, "one".into())]);
}

#[test]
fn an_interjection_while_the_user_talks_on_is_dropped() {
    let mut t = Talk::new();
    t.say(User, "So I was", 0, false, None);
    t.say(Voice, "Mm-hm.", 300, false, Some("a"));
    t.say(User, " thinking", 800, false, None);
    t.captions.flush(900);
    assert_eq!(t.shown(900), [(User, "So I was thinking".into())]);
}
