//! What of Hermes' reply is said aloud, sentence by sentence, and where a long answer stops.
//! Desktop `lib/voice-live-reply.ts` and `lib/voice-reply-length.ts`.

use std::collections::HashMap;

use super::{clip, squash};
use crate::speech_text::speakable;

const ENDS: &[char] = &[
    '.', '!', '?', '\u{2026}', '\u{3002}', '\u{ff01}', '\u{ff1f}', '\u{61f}',
];
const ASKS: &[char] = &['?', '\u{ff1f}', '\u{61f}'];
const CLOSERS: &[char] = &['"', '\'', '\u{201d}', '\u{2019}', ')', ']'];
/// Words of an ordinary answer that are said before it is cut.
const LONG_WORDS: usize = 60;
const OPTION_WORDS: usize = 8;
const UNHEARD_CHARS: usize = 1_500;

fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(CLOSERS).ends_with(ENDS)
}

/// Whole sentences of `text`, in order. A full stop inside a word or number is not an end.
pub(super) fn split_sentences(text: &str) -> Vec<&str> {
    let (mut out, mut start, mut ended) = (Vec::new(), 0, false);
    for (at, c) in text.char_indices() {
        if ended && c.is_whitespace() {
            out.push(text[start..at].trim());
            start = at;
        }
        ended = ENDS.contains(&c) || (ended && CLOSERS.contains(&c));
    }
    out.push(text[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// The sentences to hand over now. `done`: Hermes stopped writing; `sealed`: and has not gone on.
/// The last paragraph may still grow, so its last sentence waits. A finished answer whose last
/// sentence has no end mark waits as a whole.
pub(super) fn sentences(text: &str, done: bool, sealed: bool) -> Vec<String> {
    let paragraphs: Vec<&str> = text.split("\n\n").collect();
    let mut out = Vec::new();
    for (index, paragraph) in paragraphs.iter().enumerate() {
        let said = speakable(paragraph);
        let mut parts = split_sentences(&said);
        let whole = parts.last().is_none_or(|last| ends_sentence(last));
        if index + 1 == paragraphs.len() && !sealed && !(done && whole) {
            if done {
                return Vec::new();
            }
            parts.pop();
        }
        out.extend(parts.into_iter().map(str::to_owned));
    }
    out
}

/// Which sentences were handed over, counted, so one the answer repeats is said again.
#[derive(Debug, Default)]
pub(super) struct Ledger(HashMap<String, usize>);

impl Ledger {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn unsaid(&self, sentences: Vec<String>) -> Vec<String> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut unsaid = |s: &String| {
            let nth = seen.entry(s.clone()).or_default();
            *nth += 1;
            *nth > self.0.get(s).copied().unwrap_or(0)
        };
        sentences.into_iter().filter(|s| unsaid(s)).collect()
    }

    pub fn mark(&mut self, sentences: &[String]) {
        for s in sentences {
            *self.0.entry(s.clone()).or_default() += 1;
        }
    }
}

/// Tells Hermes that the user never heard the end of the answer before.
pub(super) fn unheard(sentences: &[String]) -> String {
    let text = sentences.join(" ");
    format!(
        "[Not heard yet: the previous task had finished, but this part of its answer was never \
         spoken to the user: \"{}\". If the new request adds to or follows from that task, your \
         reply must include that result; if it replaces the task, ignore it.]",
        clip(&text, UNHEARD_CHARS)
    )
}

/// The part of an answer that is said, and what the rest of it holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Capped {
    pub text: String,
    pub cut: bool,
    pub more_items: usize,
    /// What the rest asks the user, and what there is to choose from.
    pub ask: String,
    pub options: Vec<String>,
}

impl Capped {
    /// Said after the start of an answer that ends with a question.
    pub fn closing(&self) -> String {
        let more = match self.more_items {
            _ if !self.options.is_empty() => "There's more".to_owned(),
            0 => "There's more".to_owned(),
            1 => "There is one more item".to_owned(),
            n => format!("There are {n} more items"),
        };
        let line = format!("{more}; the full answer is in the chat.");
        let mut parts = self.options.clone();
        parts.extend([line, self.ask.clone()]);
        parts.join(" ")
    }
}

fn without_mark(line: &str) -> Option<&str> {
    let line = line.trim_start_matches([' ', '\t']);
    let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = if digits.len() < line.len() {
        digits.strip_prefix(['.', ')'])
    } else {
        line.strip_prefix(['-', '*', '\u{2022}'])
    }?;
    let text = rest.trim_start();
    (text.len() < rest.len() && !text.is_empty()).then_some(text)
}

/// A line's words without markup.
fn plain(line: &str) -> String {
    let line = without_mark(line).unwrap_or_else(|| line.trim_start().trim_start_matches('#'));
    let (mut out, mut rest) = (String::new(), line);
    while let Some(open) = rest.find('[') {
        let link = rest[open..].find("](").and_then(|mid| {
            let end = rest[open + mid..].find(')')?;
            Some((open + mid, open + mid + end + 1))
        });
        let Some((mid, end)) = link else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..mid]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    squash(&out.replace("**", "").replace("__", "").replace('`', ""))
}

fn asks(sentence: &str) -> bool {
    let lower = sentence.to_lowercase();
    let lower = lower.strip_prefix("please ").unwrap_or(&lower);
    let requests = [
        "let me know",
        "tell me",
        "confirm",
        "choose",
        "pick",
        "select",
        "decide",
        "reply with",
    ];
    sentence.ends_with(ASKS)
        || requests.iter().any(|r| {
            let rest = lower.strip_prefix(r);
            rest.is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
}

fn first_clause(text: &str, stops: &[&str]) -> String {
    let end = stops.iter().filter_map(|s| text.find(s)).min();
    let words = text[..end.unwrap_or(text.len())].split_whitespace();
    words.take(OPTION_WORDS).collect::<Vec<_>>().join(" ")
}

const CLAUSE: &[&str] = &[",", ";", ".", "("];

/// One option in short: "Hestia, contemporary American."
fn option(line: &str) -> Option<String> {
    if line.trim_start().starts_with('|') {
        let cells: Vec<String> = line
            .split('|')
            .map(plain)
            .filter(|c| !c.is_empty())
            .collect();
        let (name, about) = (cells.first()?, cells.get(1)?);
        return Some(format!("{name}, {}.", first_clause(about, CLAUSE)));
    }
    let text = plain(line);
    let named = [": ", " \u{2014} ", " \u{2013} ", " - "]
        .iter()
        .filter_map(|m| text.split_once(m))
        .min_by_key(|(name, _)| name.len());
    if let Some((name, about)) = named.filter(|(name, _)| !name.is_empty()) {
        return Some(format!("{name}, {}.", first_clause(about, CLAUSE)));
    }
    without_mark(line).map(|_| format!("{}.", first_clause(&text, &[";", ".", "("])))
}

fn is_rule(line: &str) -> bool {
    line.contains('-') && line.chars().all(|c| " \t:|-".contains(c))
}

fn cut_at(raw: &str, end: usize, more_items: usize) -> Option<Capped> {
    let tail = &raw[end..];
    if tail.trim().is_empty() {
        return None;
    }
    let lines: Vec<&str> = tail.lines().collect();
    let words: Vec<String> = lines.iter().map(|l| plain(l)).collect();
    let mut said = words
        .iter()
        .rev()
        .flat_map(|l| split_sentences(l).into_iter().rev());
    let ask = said.find(|s| asks(s)).unwrap_or_default().to_owned();
    let lower = ask.to_lowercase();
    let picks = ["which", "choose", "pick", "prefer", "select"];
    let chooses = lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| picks.contains(&w));
    let mut options = Vec::new();
    for (index, line) in lines.iter().enumerate().filter(|_| chooses) {
        let heads = lines.get(index + 1).is_some_and(|next| is_rule(next));
        if !is_rule(line) && !heads && !words[index].contains(&ask) {
            options.extend(option(line));
        }
    }
    Some(Capped {
        text: raw[..end].trim_end().to_owned(),
        cut: true,
        more_items,
        ask,
        options,
    })
}

/// Cuts a long answer: a list after its first entry, a table or code before it, and long text after
/// about sixty words. While it is still written the cut never moves back.
pub(super) fn cap(raw: &str, writing: bool) -> Capped {
    let mut at = 0;
    let lines = raw.split_inclusive('\n').map(|line| {
        let start = at;
        at += line.len();
        (start, line)
    });
    let lines: Vec<(usize, &str)> = lines.collect();
    let items: Vec<_> = lines
        .iter()
        .filter(|l| without_mark(l.1).is_some())
        .collect();
    let list = items
        .first()
        .and_then(|(start, line)| cut_at(raw, start + line.trim_end().len(), items.len() - 1));
    let block = |l: &&(usize, &str)| {
        let line = l.1.trim_start_matches([' ', '\t']);
        line.starts_with('|') || line.starts_with("```")
    };
    let table = || {
        let start = lines.iter().find(block)?.0;
        let rows = lines.iter().filter(|l| l.0 >= start);
        let rows = rows.filter(|l| l.1.trim().starts_with('|')).count();
        cut_at(raw, start, rows.saturating_sub(2))
    };
    let count = |text: &str| text.split_whitespace().count();
    let long = || {
        let limit = if writing {
            LONG_WORDS
        } else {
            LONG_WORDS * 3 / 2
        };
        if count(raw) < limit {
            return None;
        }
        let mut before = ' ';
        let mut chars = raw.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            let next = chars.peek().map(|n| n.1);
            let stop = matches!(c, '.' | '!' | '?' | '\u{2026}')
                && !before.is_ascii_digit()
                && next.is_some_and(char::is_whitespace);
            let end = at + c.len_utf8();
            if (stop || c == '\n') && count(&raw[..end]) >= LONG_WORDS {
                return cut_at(raw, end, 0);
            }
            before = c;
        }
        None
    };
    list.or_else(table).or_else(long).unwrap_or_else(|| Capped {
        text: raw.to_owned(),
        ..Capped::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_growing_reply_gives_only_whole_sentences() {
        let text = "It costs 3.50 now. And";
        assert_eq!(sentences(text, false, false), ["It costs 3.50 now."]);
        assert_eq!(sentences(text, true, false), Vec::<String>::new());
        assert_eq!(sentences(text, true, true), ["It costs 3.50 now.", "And"]);
        assert_eq!(sentences("Head\n\nBody.", false, false), ["Head"]);
        assert_eq!(
            sentences("He said \"yes.\" Then", false, false),
            ["He said \"yes.\""]
        );
        let mut ledger = Ledger::default();
        let all = |n| vec!["No.".to_owned(); n];
        ledger.mark(&all(1));
        assert_eq!(ledger.unsaid(all(2)), all(1));
    }

    #[test]
    fn a_long_answer_stops_after_its_start_and_keeps_its_question() {
        let list = "Three places:\n1. **Hestia** \u{2014} new American, loud\n2. Nopa: cosy (late)\n\
                    3. [Zuni](http://x) - roast chicken\n\nWhich one would you like?";
        let capped = cap(list, false);
        assert_eq!(
            capped.text,
            "Three places:\n1. **Hestia** \u{2014} new American, loud"
        );
        assert_eq!(
            (capped.more_items, capped.ask.as_str()),
            (2, "Which one would you like?")
        );
        assert_eq!(capped.options, ["Nopa, cosy.", "Zuni, roast chicken."]);
        assert_eq!(
            capped.closing(),
            "Nopa, cosy. Zuni, roast chicken. There's more; the full answer is in the chat. \
             Which one would you like?"
        );
        let table = "Prices:\n| a | b |\n|---|---|\n| x | 1 |\n| y | 2 |";
        assert_eq!(
            (
                cap(table, false).text.as_str(),
                cap(table, false).more_items
            ),
            ("Prices:", 2)
        );
        let one = "Only one:\n- this";
        assert!(!cap(one, false).cut);
    }

    #[test]
    fn the_cut_of_long_text_never_moves_back_while_it_grows() {
        let text = "one two three four five six seven eight nine ten. ".repeat(12);
        let whole = cap(&text, false).text;
        assert_eq!(whole.split_whitespace().count(), 60);
        for (end, _) in text.char_indices().skip(300) {
            let part = cap(&text[..end], true).text;
            assert!(
                !part.contains("ten. one") || part.starts_with(&whole) || whole.starts_with(&part)
            );
        }
        assert!(
            !cap(&text[..400], false).cut,
            "a little over the limit is read whole"
        );
    }
}
