//! Text rules of the voice conversation: spoken stop commands, end-of-turn timing, and the
//! check that a transcript is not Hermes hearing its own reply.
//!
//! Ports Desktop `lib/voice-stop-word.ts`, `lib/voice-endpointing.ts` and
//! `lib/voice-tts-echo.ts`.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::voice_prefs::VoicePrefs;

const STOP: &[&str] = &[
    "stop",
    "stop listening",
    "stop it",
    "stop please",
    "please stop",
    "stop stop",
    "that is all",
    "that's all",
    "never mind",
    "nevermind",
    "end conversation",
    "end the conversation",
    "goodbye",
    "good bye",
    "bye",
    "cancel",
];
const CANCEL_TASK: &[&str] = &[
    "cancel that",
    "cancel it",
    "cancel the task",
    "stop that",
    "stop the task",
    "never mind",
    "nevermind",
    "forget it",
    "forget that",
    "scrap that",
    "abort",
    "abort that",
];
const ADDRESS: &[&str] = &["hey hermes", "hermes", "ok", "okay", "hey"];
/// Words that promise more to come, so a pause after them is not the end of the turn.
const TRAILING: &[&str] = &[
    "a", "about", "actually", "after", "ah", "an", "and", "as", "at", "because", "before", "but",
    "by", "cause", "er", "erm", "for", "from", "hmm", "if", "in", "into", "is", "like", "mm", "my",
    "of", "on", "or", "our", "so", "than", "that", "the", "their", "then", "to", "uh", "um",
    "unless", "until", "was", "what", "when", "where", "which", "while", "with", "your",
];
/// First words of a question or command, which is usually whole at the first pause.
const OPENERS: &[&str] = &[
    "are", "call", "can", "check", "could", "did", "do", "does", "find", "give", "how", "is",
    "open", "play", "read", "remind", "search", "send", "set", "should", "show", "start", "tell",
    "turn", "was", "what", "when", "where", "which", "who", "why", "will", "would",
];
const ECHO_SIMILARITY: f64 = 0.6;
const ECHO_MIN_FRAGMENT: usize = 10;

/// Which spoken phrases end a conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StopPhrases {
    /// The built-in English list.
    #[default]
    BuiltIn,
    /// `voice.stop_phrases` as the user set it.
    Custom(Vec<String>),
    /// An explicit empty list.
    Off,
}

fn is_punctuation(c: char) -> bool {
    (c.is_ascii_punctuation() && !"$+<=>^`|~".contains(c))
        || matches!(c, '¡' | '§' | '«' | '¶' | '·' | '»' | '¿'
            | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}' | '\u{3001}'..='\u{3003}'
            | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301F}' | '\u{30FB}'
            | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}'..='\u{FF1F}' | '\u{FF61}'..='\u{FF65}')
}

pub(crate) fn normalize(text: &str) -> String {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| if is_punctuation(c) { ' ' } else { c })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn without_address(text: &str) -> &str {
    ADDRESS
        .iter()
        .find_map(|p| text.strip_prefix(p)?.strip_prefix(' '))
        .map_or(text, str::trim)
}

fn is_whole_phrase<'a>(text: &str, phrases: impl IntoIterator<Item = &'a str>) -> bool {
    let said = normalize(text);
    let bare = without_address(&said);
    !said.is_empty()
        && phrases.into_iter().map(normalize).any(|p| {
            // A phrase of punctuation alone must not match every short utterance.
            !p.is_empty() && (p == said || p == bare)
        })
}

impl StopPhrases {
    pub(crate) fn from_config(raw: &Value, defaults: &Value) -> Self {
        let list = |v: &Value| -> Option<Vec<String>> {
            let items = match v {
                Value::String(_) => std::slice::from_ref(v),
                Value::Array(items) => items.as_slice(),
                _ => return None,
            };
            let text = items.iter().filter_map(|v| match v {
                Value::String(s) => Some(s.trim().to_owned()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            Some(text.filter(|s| !s.is_empty()).collect())
        };
        let Some(chosen) = list(raw) else {
            return Self::BuiltIn;
        };
        let lower = |v: &[String]| v.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
        let usual = list(defaults).unwrap_or_else(|| vec!["stop".to_owned()]);
        if chosen.is_empty() {
            Self::Off
        } else if lower(&chosen) == lower(&usual) {
            Self::BuiltIn
        } else {
            Self::Custom(chosen)
        }
    }

    /// The phrase named in the "Say … to end" notice, or `None` when spoken stop is off.
    pub fn advertised(&self) -> Option<&str> {
        match self {
            Self::BuiltIn => Some(STOP[0]),
            Self::Custom(list) => list.first().map(String::as_str),
            Self::Off => None,
        }
    }

    /// Whether the whole utterance is a stop command, optionally addressed to Hermes.
    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::BuiltIn => is_whole_phrase(text, STOP.iter().copied()),
            Self::Custom(list) => is_whole_phrase(text, list.iter().map(String::as_str)),
            Self::Off => false,
        }
    }

    /// Whether an utterance said during a task means "stop the task".
    pub fn cancels_task(&self, text: &str) -> bool {
        self.matches(text) || is_whole_phrase(text, CANCEL_TASK.iter().copied())
    }
}

/// Silence that ends the turn, given the live transcript so far.
pub fn endpoint_hold_ms(transcript: &str, prefs: &VoicePrefs) -> u64 {
    if let Some(fixed) = prefs.silence_override_ms {
        return fixed;
    }
    let text = transcript.trim();
    let lower = text.to_lowercase().replace("'s", "").replace("’s", "");
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    let closers: &[char] = &['"', '\'', '”', '’', ')', ']'];
    let sentence = text
        .trim_end_matches(closers)
        .ends_with(['.', '!', '?', '。', '！', '？']);
    let trails = text.ends_with([',', ';', ':', '-', '–', '—', '…']);
    let complete = match (words.first(), words.last()) {
        (Some(first), Some(last)) => {
            !trails
                && !prefs.stop.matches(text)
                && !TRAILING.contains(last)
                && (sentence || OPENERS.contains(first))
        }
        _ => false,
    };
    if complete {
        prefs.endpoint_ms
    } else {
        prefs.endpoint_ms.max(prefs.endpoint_max_ms)
    }
}

/// `difflib.SequenceMatcher(None, a, b).ratio()`, as the gateway computes it.
fn similarity(a: &[char], b: &[char]) -> f64 {
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let mut places: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, &c) in b.iter().enumerate() {
        places.entry(c).or_default().push(j);
    }
    if b.len() >= 200 {
        let limit = b.len() / 100 + 1;
        places.retain(|_, at| at.len() <= limit);
    }
    let longest = |alo: usize, ahi: usize, blo: usize, bhi: usize| {
        let (mut bi, mut bj, mut size) = (alo, blo, 0);
        let mut runs: HashMap<usize, usize> = HashMap::new();
        for (i, c) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut next = HashMap::new();
            for &j in places.get(c).map_or(&[][..], Vec::as_slice) {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j.checked_sub(1).and_then(|p| runs.get(&p)).unwrap_or(&0) + 1;
                next.insert(j, k);
                if k > size {
                    (bi, bj, size) = (i + 1 - k, j + 1 - k, k);
                }
            }
            runs = next;
        }
        while bi > alo && bj > blo && a[bi - 1] == b[bj - 1] {
            (bi, bj, size) = (bi - 1, bj - 1, size + 1);
        }
        while bi + size < ahi && bj + size < bhi && a[bi + size] == b[bj + size] {
            size += 1;
        }
        (bi, bj, size)
    };
    let (mut matches, mut todo) = (0, vec![(0, a.len(), 0, b.len())]);
    while let Some((alo, ahi, blo, bhi)) = todo.pop() {
        let (i, j, k) = longest(alo, ahi, blo, bhi);
        if k == 0 {
            continue;
        }
        matches += k;
        if alo < i && blo < j {
            todo.push((alo, i, blo, j));
        }
        if i + k < ahi && j + k < bhi {
            todo.push((i + k, ahi, j + k, bhi));
        }
    }
    2.0 * matches as f64 / total as f64
}

/// Whether `heard` is most likely the microphone picking up `spoken`, whole or in part.
pub fn is_own_speech(heard: &str, spoken: &str) -> bool {
    let chars = |s: &str| -> Vec<char> {
        let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
        joined.to_lowercase().chars().collect()
    };
    let (a, b) = (chars(heard), chars(spoken));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if similarity(&a, &b) >= ECHO_SIMILARITY {
        return true;
    }
    if a.len() < ECHO_MIN_FRAGMENT || a.len() >= b.len() {
        return false;
    }
    // Letters in common bound the ratio, so most windows are skipped without a full compare.
    let mine: HashSet<char> = a.iter().copied().collect();
    b.windows(a.len()).any(|w| {
        let shared = w.iter().filter(|c| mine.contains(c)).count();
        shared as f64 / a.len() as f64 >= ECHO_SIMILARITY && similarity(&a, w) >= ECHO_SIMILARITY
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stop_commands_match_whole_utterances_only() {
        let built_in = StopPhrases::default();
        for yes in ["Stop.", "Hey Hermes, stop!", "that's all", "OK goodbye"] {
            assert!(built_in.matches(yes), "{yes}");
        }
        for no in [
            "stop the docker container",
            "how do I stop it",
            "hermes",
            "",
        ] {
            assert!(!built_in.matches(no), "{no}");
        }
        assert!(built_in.cancels_task("cancel that") && !built_in.matches("cancel that"));
        let custom = StopPhrases::from_config(&json!(["отбой"]), &json!(["stop"]));
        assert!(custom.matches("«Отбой»") && !custom.matches("stop"));
        assert_eq!(custom.advertised(), Some("отбой"));
        let off = StopPhrases::from_config(&json!([]), &json!(["stop"]));
        assert!(!off.matches("stop") && off.advertised().is_none());
    }

    #[test]
    fn end_of_turn_waits_longer_for_unfinished_speech() {
        let mut prefs = VoicePrefs::default();
        for (text, want) in [
            ("what time is it", 600),
            ("I like that one.", 600),
            ("open the", 1_400),
            ("", 1_400),
            ("Stop.", 1_400),
            ("I was thinking,", 1_400),
        ] {
            assert_eq!(endpoint_hold_ms(text, &prefs), want, "{text}");
        }
        prefs.silence_override_ms = Some(2_000);
        assert_eq!(endpoint_hold_ms("what time is it", &prefs), 2_000);
    }

    #[test]
    fn own_speech_is_recognised_whole_or_as_a_fragment() {
        let reply = "The build finished in four minutes and every test passed. \
                     I also cleaned the cache so the next run should be quicker.";
        assert!(is_own_speech("every test past I also cleaned", reply));
        assert!(is_own_speech(reply, reply));
        for real in ["yes", "swap Paris for Rome please", "what about Windows"] {
            assert!(!is_own_speech(real, reply), "{real}");
        }
    }
}
