//! A question or permission that the running turn waits for, asked aloud and answered by voice.
//! Desktop `store/voice-prompts.ts`.
//!
//! A permission needs a plain yes, which allows this one time, or a no. Everything else leaves the
//! card as it is.

use super::squash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Permission,
    Question,
    /// Only told, never answered by voice.
    Screen,
}

/// The card on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub key: String,
    pub kind: Kind,
    /// What is read aloud.
    pub say: String,
    pub choices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    AllowOnce,
    Deny,
    Text(String),
}

pub(super) fn normalized(text: &str) -> String {
    let text = text.to_lowercase().replace(['\u{2018}', '\u{2019}'], "'");
    let keep = |c: char| c.is_alphanumeric() || c == '\'';
    squash(&text.replace(|c| !keep(c), " "))
}

fn normalize(text: &str) -> String {
    normalized(text)
}

/// Phrases of `list` at the start of `text`, longest first; what follows them.
fn strip<'a>(text: &'a str, list: &[&str]) -> Option<&'a str> {
    let fits = |p: &str| {
        let rest = text.strip_prefix(p)?;
        (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim_start())
    };
    list.iter().filter_map(|p| fits(p)).min_by_key(|r| r.len())
}

fn permission(text: &str) -> Option<Answer> {
    const NO: &[&str] = &[
        "no", "nope", "nah", "not", "never", "dont", "cannot", "deny", "denied", "reject",
        "cancel", "stop", "abort", "refuse", "negative",
    ];
    const YES: &[&str] = &[
        "yes",
        "yeah",
        "yep",
        "yup",
        "sure",
        "ok",
        "okay",
        "alright",
        "all right",
        "approve",
        "approved",
        "approve it",
        "allow",
        "allowed",
        "allow it",
        "confirm",
        "confirmed",
        "go ahead",
        "go for it",
        "do it",
        "run it",
        "proceed",
        "please do",
        "fine",
        "absolutely",
        "definitely",
        "of course",
        "sounds good",
        "correct",
    ];
    let said = normalize(text);
    if said
        .split(' ')
        .any(|w| NO.contains(&w) || w.ends_with("n't"))
    {
        return Some(Answer::Deny);
    }
    if text.contains(['?', '\u{ff1f}', '\u{61f}', '\u{00bf}', '\u{203d}']) {
        return None;
    }
    let mut rest = said.as_str();
    while let Some(next) = strip(rest, &["hermes", "um", "uh", "well", "oh"]) {
        rest = next;
    }
    rest = strip(rest, YES)?;
    while let Some(next) = strip(strip(rest, &["and"]).unwrap_or(rest), YES) {
        rest = next;
    }
    while let Some(next) = strip(rest, &["please", "thanks", "thank you", "hermes"]) {
        rest = next;
    }
    rest.is_empty().then_some(Answer::AllowOnce)
}

/// The choice an answer names: its text, "the second one", "last" or "option 2".
fn choice<'a>(text: &str, choices: &'a [String]) -> Option<&'a String> {
    const ORDINALS: [&str; 5] = ["first", "second", "third", "fourth", "fifth"];
    const NUMBERS: [&str; 5] = ["one", "two", "three", "four", "five"];
    let said = normalize(text);
    let same = choices.iter().find(|c| normalize(c) == said);
    let within = |c: &&String| {
        let c = normalize(c);
        !c.is_empty() && said.contains(&c)
    };
    let named = same.or_else(|| choices.iter().filter(within).max_by_key(|c| c.len()));
    if named.is_some() {
        return named;
    }
    let words: Vec<&str> = said.split(' ').collect();
    if words.contains(&"last") {
        return choices.last();
    }
    let ordinal = words
        .iter()
        .find_map(|w| ORDINALS.iter().position(|o| o == w));
    if let Some(at) = ordinal {
        return choices.get(at);
    }
    let marked = words
        .iter()
        .position(|w| matches!(*w, "option" | "number" | "choice"));
    let pick = match marked {
        Some(at) => words.get(at + 1)?,
        None if words.len() == 1 => words.first()?,
        None => return None,
    };
    let number = pick.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    choices.get(number.or_else(|| NUMBERS.iter().position(|n| n == pick))?)
}

/// What the user's words answer. `None`: they do not answer this card.
pub(super) fn answer(card: &Card, text: &str) -> Option<Answer> {
    match card.kind {
        Kind::Permission => return permission(text),
        Kind::Screen => return None,
        Kind::Question => {}
    }
    let text = text.trim();
    let answer = choice(text, &card.choices).map_or(text, String::as_str);
    (!answer.is_empty()).then(|| Answer::Text(answer.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(kind: Kind, choices: &[&str]) -> Card {
        Card {
            key: "k".into(),
            kind,
            say: String::new(),
            choices: choices.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn only_a_plain_yes_allows_and_any_no_denies() {
        let card = card(Kind::Permission, &[]);
        for yes in [
            "Yes.",
            "Um, okay go ahead please",
            "Sure and do it",
            "Approve it, thanks!",
        ] {
            assert_eq!(answer(&card, yes), Some(Answer::AllowOnce), "{yes}");
        }
        for no in [
            "No.",
            "Okay, don't run it",
            "sure... no wait",
            "I wouldn\u{2019}t",
        ] {
            assert_eq!(answer(&card, no), Some(Answer::Deny), "{no}");
        }
        for open in [
            "yes, but delete the other folder first",
            "okay and",
            "you sure?",
            "yes?",
            "always allow it",
            "what does it do",
            "",
        ] {
            assert_eq!(answer(&card, open), None, "{open}");
        }
    }

    #[test]
    fn a_question_takes_a_choice_or_the_words() {
        let card = card(Kind::Question, &["Paris", "Paris, Texas", "Rome"]);
        for (said, want) in [
            ("paris texas", "Paris, Texas"),
            ("let's take Rome", "Rome"),
            ("the second one", "Paris, Texas"),
            ("Option 3", "Rome"),
            ("one", "Paris"),
            ("last", "Rome"),
            ("somewhere warm", "somewhere warm"),
        ] {
            assert_eq!(
                answer(&card, said),
                Some(Answer::Text(want.into())),
                "{said}"
            );
        }
        assert_eq!(answer(&card, "  "), None);
        assert_eq!(answer(&self::card(Kind::Screen, &[]), "yes"), None);
    }
}
