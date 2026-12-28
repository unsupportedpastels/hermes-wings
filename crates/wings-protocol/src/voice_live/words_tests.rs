use super::*;

fn window(lines: &[(Speaker, &str)]) -> Vec<Fragment> {
    let fragment = |(i, (speaker, text)): (usize, &(Speaker, &str))| Fragment {
        id: i as u64 + 1,
        speaker: *speaker,
        text: format!("{text} "),
        start: i as u64 * 1_000,
        end: i as u64 * 1_000 + 500,
        item: None,
        relayed: false,
    };
    lines.iter().enumerate().map(fragment).collect()
}

use Speaker::{User, Voice};

#[test]
fn status_questions_are_told_from_requests() {
    for yes in [
        "How far along are you?",
        "Okay, how's it going?",
        "Are you done yet?",
        "Any updates so far",
        "Thanks. Are you still working on it?",
        "where are you with that",
        "Status check.",
    ] {
        assert!(is_status_question(yes), "{yes}");
    }
    for no in [
        "How far is Rome?",
        "Is it raining?",
        "Are you done with the garden?",
        "",
    ] {
        assert!(!is_status_question(no), "{no}");
    }
    let mixed = "Swap Paris for Rome. How's it going?";
    assert_eq!(without_status_questions(mixed), "Swap Paris for Rome.");
}

#[test]
fn a_promise_is_told_from_an_answer() {
    for yes in [
        "Sure, I'll check that.",
        "Let me look that up.",
        "Okay, checking Rome",
        "On it.",
        "I'm going to quickly compare them.",
        "One moment.",
        "Hang on.",
        "Looking it up now.",
    ] {
        assert!(promises_work(yes), "{yes}");
    }
    for no in [
        "Which city should I check?",
        "Let me check: it is fifty-six.",
        "One second is a thousand milliseconds.",
        "Hold on to your hat.",
        "Let me get that straight.",
        "I can look that up",
        "On it's own it works.",
        "Mount Fuji.",
    ] {
        assert!(!promises_work(no), "{no}");
    }
}

#[test]
fn a_request_is_the_users_words_that_nobody_dealt_with() {
    let talk = window(&[
        (User, "What's 17 times 23?"),
        (Voice, "17 times 23 is 391."),
        (User, "Book a table"),
        (Voice, "Go on."),
        (User, "for two at Nopa."),
    ]);
    let heard = request(&talk, 0);
    assert_eq!(heard.prompt, "Book a table for two at Nopa.");
    assert_eq!(heard.through, 5);
    assert!(
        heard
            .context
            .starts_with("User: What's 17 times 23?\nVoice assistant: 17")
    );
    assert_eq!(request(&talk, 3).prompt, "for two at Nopa.");
    assert_eq!(request(&talk, 5).prompt, "");
    // The voice's own lines are never taken for the user's.
    assert_eq!(
        request(&window(&[(Voice, "What about Rome?")]), 0).prompt,
        ""
    );
}

#[test]
fn only_small_talk_counts_as_answered_by_the_voice() {
    for (said, reply, want) in [
        ("Hi there Hermes", "Hello!", false),
        ("Hey, good morning", "Good morning!", true),
        ("What's the tallest mountain in Japan", "Mount Fuji.", true),
        ("What's two plus two, and book a table", "Four.", false),
        ("Can you find a restaurant", "Sure.", false),
        ("What's the weather", "Let me check.", false),
        ("What's the weather", "Where?", false),
    ] {
        let talk = window(&[(User, said), (Voice, reply)]);
        assert_eq!(answered_by_voice(&talk, 1), want, "{said} / {reply}");
    }
}

#[test]
fn the_same_request_is_recognised() {
    let key = |t| request_key(Some(t));
    assert_eq!(key("Book  a table!"), key("book a table"));
    assert_eq!((key("?!"), request_key(None)), (None, None));
}
