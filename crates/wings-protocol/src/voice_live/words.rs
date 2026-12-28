//! Reads what people say in a call: is it a question about the running task, did the voice answer it
//! by itself, did it promise work, and which words make up the request. Desktop
//! `hooks/live-voice-prompt.ts`, `lib/voice-live-promise.ts` and `lib/voice-stop-word.ts`.

use super::reply::split_sentences;
use super::{Fragment, Speaker, squash};
use crate::voice_text::normalize;

/// Whether `rest` is one alternative of each part, in order.
fn fits(rest: &str, parts: &[&[&str]]) -> bool {
    let Some((first, more)) = parts.split_first() else {
        return rest.is_empty();
    };
    first
        .iter()
        .any(|a| rest.strip_prefix(a).is_some_and(|r| fits(r, more)))
}

fn strip_any<'a>(mut text: &'a str, words: &[&str]) -> &'a str {
    while let Some(rest) = words
        .iter()
        .find_map(|w| text.strip_prefix(w)?.strip_prefix(' '))
    {
        text = rest;
    }
    text
}

/// "How far along are you?": the voice answers that itself.
pub(super) fn is_status_question(text: &str) -> bool {
    const LEAD: &[&str] = &[
        "so",
        "and",
        "um",
        "uh",
        "okay",
        "ok",
        "hey",
        "hermes",
        "thanks",
        "thank you",
        "great",
        "cool",
        "nice",
        "alright",
        "all right",
        "got it",
        "perfect",
    ];
    const END: &[&str] = &["", " yet", " now", " so far", " there"];
    let said = normalize(text);
    let said = strip_any(&said, LEAD);
    let forms: [&[&[&str]]; 11] = [
        &[
            &["how far along", "how far on", "how far in", "how far"],
            &[" are you", " are we", " is it", " have you got"],
            &["", " with it", " with that", " with this"],
            END,
        ],
        &[
            &["how s ", "how is "],
            &["it ", "that ", "this "],
            &["going", "coming along", "coming"],
            END,
        ],
        &[&["are you ", "is it "], &["done", "finished", "ready"], END],
        &[
            &["got any ", "any "],
            &["updates", "update", "news", "progress"],
            END,
        ],
        &[
            &["what s the ", "what is the "],
            &["status", "update", "progress"],
            END,
        ],
        &[&["status"], &[" update", " check", ""], END],
        &[
            &["are you ", ""],
            &["still "],
            &["working on it", "working", "on it"],
            END,
        ],
        &[&["how much longer"], END],
        &[&["what s taking so long"], END],
        &[&["where are you at"], END],
        &[&["where are you with it", "where are you with that"], END],
    ];
    forms.iter().any(|form| fits(said, form))
}

/// `text` without the sentences that only ask how it is going.
pub(super) fn without_status_questions(text: &str) -> String {
    let mut kept = split_sentences(text);
    kept.retain(|s| !is_status_question(s));
    kept.join(" ")
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// "Sure, I'll check that.": the voice said that Hermes would do something.
pub(super) fn promises_work(reply: &str) -> bool {
    const LEAD: &[&str] = &[
        "sure",
        "okay",
        "ok",
        "alright",
        "all right",
        "yes",
        "yeah",
        "yep",
        "got it",
        "great",
        "right",
        "of course",
    ];
    const WORK: &[&str] = &[
        "check",
        "look",
        "find",
        "search",
        "pull",
        "grab",
        "fetch",
        "dig",
        "take a look",
        "compare",
        "add",
        "save",
        "send",
        "schedule",
        "book",
        "write",
        "draft",
        "create",
        "set up",
        "run",
        "get",
    ];
    let clean = squash(reply);
    let answers = clean
        .split_once(':')
        .is_some_and(|(_, after)| !after.trim().is_empty());
    if clean.is_empty() || clean.split(' ').count() > 16 || clean.contains('?') || answers {
        return false;
    }
    let text = words(&clean).join(" ");
    // `rest` begins with a whole phrase; what follows it.
    let after = |rest: &str, phrase: &str| -> Option<String> {
        let rest = rest.strip_prefix(phrase)?;
        (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim_start().to_owned())
    };
    let any = |rest: &str, phrases: &[&str]| phrases.iter().find_map(|p| after(rest, p));
    let works = |rest: &str| {
        WORK.iter().any(|w| {
            after(rest, w).is_some_and(|next| match *w {
                "run" => any(&next, &["you", "through"]).is_none(),
                "get" => {
                    let what = any(&next, &["this", "that", "it"]);
                    what.is_none_or(|n| any(&n, &["straight", "right"]).is_none())
                }
                _ => true,
            })
        })
    };
    let starts = text
        .match_indices(' ')
        .map(|(at, _)| at + 1)
        .chain(std::iter::once(0));
    for start in starts {
        let first = [
            "i'll",
            "i will",
            "let me",
            "let's",
            "i'm going to",
            "i'm gonna",
        ];
        if let Some(rest) = any(&text[start..], &first) {
            let rest = strip_any(&rest, &["just", "quickly", "go and", "go"]);
            if works(rest) {
                return true;
            }
        }
    }
    let rest = strip_any(&text, LEAD);
    let not =
        |next: Option<String>, stop: &[&str]| next.is_some_and(|next| any(&next, stop).is_none());
    let what = ["looking", "pulling"];
    let up = any(rest, &what)
        .and_then(|r| any(&r, &["it", "that", "this", "them", "those"]))
        .and_then(|r| after(&r, "up"));
    let moment = any(rest, &["one", "just a", "give me a"])
        .and_then(|r| any(&r, &["moment", "sec", "second", "minute"]));
    let begins = [
        "on it",
        "looking into",
        "looking for",
        "searching",
        "grabbing",
        "fetching",
    ];
    up.is_some()
        || any(rest, &begins).is_some()
        || not(
            any(rest, &["checking", "comparing"]),
            &["is", "means", "was", "in"],
        )
        || not(moment, &["is", "means", "was", "ago"])
        || not(any(rest, &["hang on", "hold on"]), &["to"])
}

/// The user's words only ask, greet or thank: nothing in them is work.
fn only_asks(text: &str) -> bool {
    const OPENERS: &str =
        " about also and but cool hey me nice now oh ok okay remind so tell then um uh well ";
    const ASKING: &str = " what what's whats who who's whom whose where where's when when's why \
        how how's which is isn't are aren't was were do does did can could will would should \
        shall may might has have am ";
    const REACTIONS: &str = " afternoon all alright awesome bye cheers cool evening first good \
        goodbye got great hello hey hi hiya it later morning nice night no nope ok okay oh one \
        perfect please question quick right see so start sure thank thanks thing to well wow \
        yeah yep yes you ";
    let is_in = |list: &str, w: &str| list.contains(&format!(" {w} "));
    let marks = ['.', '!', '?', ';', ':'];
    let mut parts: Vec<Vec<String>> = Vec::new();
    for sentence in text.split_inclusive(marks) {
        let said = words(sentence);
        if sentence.trim_end().ends_with('?') {
            parts.push(said);
        } else {
            let joins = |w: &String| matches!(w.as_str(), "and" | "also" | "then");
            parts.extend(said.split(joins).map(<[String]>::to_vec));
        }
    }
    parts.retain(|p| !p.is_empty());
    !parts.is_empty()
        && parts.iter().all(|said| {
            let start = said.iter().position(|w| !is_in(OPENERS, w));
            let real = &said[start.unwrap_or(said.len())..];
            let at = |i: usize| real.get(i).map_or("", String::as_str);
            let work = (matches!(at(0), "can" | "could" | "would" | "will")
                && matches!(at(1), "you" | "we"))
                || at(0) == "please"
                || (at(0), at(1), at(2)) == ("do", "you", "mind");
            (is_in(ASKING, at(0)) && !work) || said.iter().all(|w| is_in(REACTIONS, w))
        })
}

fn is_answer(reply: &str) -> bool {
    !reply.is_empty() && !reply.ends_with('?') && !promises_work(reply)
}

fn turns(window: &[Fragment]) -> Vec<(Speaker, String)> {
    let mut turns: Vec<(Speaker, String)> = Vec::new();
    for f in window {
        match turns.last_mut() {
            Some(last) if last.0 == f.speaker => last.1.push_str(&f.text),
            _ => turns.push((f.speaker, f.text.clone())),
        }
    }
    for turn in &mut turns {
        turn.1 = squash(&turn.1);
    }
    turns.retain(|t| !t.1.is_empty());
    turns
}

/// Whether the voice dealt with the user's words that end with fragment `filed`.
pub(super) fn answered_by_voice(window: &[Fragment], filed: u64) -> bool {
    let Some(at) = window.iter().position(|f| f.id == filed) else {
        return false;
    };
    let said = turns(&window[..=at]).pop();
    let reply = turns(&window[at + 1..]).into_iter().next();
    let said = said.filter(|t| t.0 == Speaker::User && only_asks(&t.1));
    said.is_some() && reply.is_some_and(|r| r.0 == Speaker::Voice && is_answer(&r.1))
}

/// The user's words for one request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Heard {
    /// The recent conversation, for the model only.
    pub context: String,
    pub prompt: String,
    /// The last fragment of the user's that this takes.
    pub through: u64,
}

/// The user's words after fragment `through` that nobody dealt with. A short remark of the voice
/// does not end a request; a question it answered in a full sentence does.
pub(super) fn request(window: &[Fragment], through: u64) -> Heard {
    let from = window.iter().position(|f| f.id > through);
    let fresh = turns(&window[from.unwrap_or(window.len())..]);
    let mut parts: Vec<&str> = Vec::new();
    for (i, (speaker, text)) in fresh.iter().enumerate().rev() {
        if *speaker == Speaker::User {
            parts.insert(0, text);
            continue;
        }
        let asked = i.checked_sub(1).map(|b| &fresh[b]);
        let asked = asked.is_some_and(|q| q.0 == Speaker::User && only_asks(&q.1));
        if !parts.is_empty() && asked && is_answer(text) && text.split(' ').count() >= 5 {
            break;
        }
    }
    let line = |(speaker, text): &(Speaker, String)| match speaker {
        Speaker::User => format!("User: {text}"),
        Speaker::Voice => format!("Voice assistant: {text}"),
    };
    let last = window.iter().rfind(|f| f.speaker == Speaker::User);
    Heard {
        context: turns(window)
            .iter()
            .map(line)
            .collect::<Vec<_>>()
            .join("\n"),
        prompt: parts.join(" "),
        through: last.map_or(through, |f| f.id.max(through)),
    }
}

/// A request in a form that can be compared.
pub(super) fn request_key(request: Option<&str>) -> Option<String> {
    let lower = request?.to_lowercase();
    let words = lower.split(|c: char| !c.is_alphanumeric());
    let key: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    (!key.is_empty()).then(|| key.join(" "))
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod tests;
