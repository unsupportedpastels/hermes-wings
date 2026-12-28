//! Gemini sometimes transcribes its own tool call into what it says, often in pieces. This keeps the
//! words that were spoken. Desktop `lib/gemini-live-captions.ts`.

/// An unclosed leak never hides more than this.
const OPEN_MAX: usize = 200;
const SILENCE: &str = "<no speech>";

#[derive(Debug, Default)]
pub(super) struct Leaks {
    /// Characters hidden so far of a call whose closing brace is still to come.
    open: Option<usize>,
    held: String,
}

enum Found {
    /// A call from here up to its opening brace.
    Call {
        start: usize,
        brace: usize,
    },
    /// The text ends where a call may be starting.
    Maybe(usize),
    None,
}

fn find(text: &str) -> Found {
    let lower = text.to_ascii_lowercase();
    for (at, _) in lower.match_indices("call") {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let glued = |c: char| !c.is_ascii() && !c.is_whitespace();
        let start = text[..at].trim_end_matches(glued).len();
        let rest = &lower[at + 4..];
        if rest.is_empty() {
            return Found::Maybe(start);
        }
        let Some(name) = rest.strip_prefix(':') else {
            continue;
        };
        let after = name
            .trim_start()
            .trim_start_matches(|c: char| c.is_ascii_lowercase() || c == '_')
            .trim_start();
        if after.is_empty() {
            return Found::Maybe(start);
        }
        if after.starts_with('{') {
            let brace = text.len() - after.len();
            return Found::Call { start, brace };
        }
    }
    Found::None
}

fn without_silence(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = rest.to_ascii_lowercase().find(SILENCE) {
        out.push_str(&rest[..at]);
        rest = &rest[at + SILENCE.len()..];
        if rest.starts_with('{')
            && let Some(end) = rest.find('}')
        {
            rest = &rest[end + 1..];
        }
    }
    out + rest
}

impl Leaks {
    /// The spoken words of one piece. Sound with it means it was speech.
    pub fn push(&mut self, piece: &str, with_sound: bool) -> String {
        let mut text = std::mem::take(&mut self.held) + piece;
        if let Some(hidden) = self.open.take() {
            if let Some(end) = text.find('}') {
                text.drain(..=end);
            } else if !with_sound {
                let hidden = hidden + piece.chars().count();
                self.open = (hidden <= OPEN_MAX).then_some(hidden);
                return String::new();
            }
        }
        text = without_silence(&text);
        loop {
            match find(&text) {
                Found::None => return text,
                Found::Maybe(start) => {
                    self.held = text.split_off(start);
                    return text;
                }
                Found::Call { start, brace } => {
                    if let Some(end) = text[brace..].find('}') {
                        text.replace_range(start..=brace + end, "");
                    } else {
                        self.open = Some(text[start..].chars().count());
                        text.truncate(start);
                        return text;
                    }
                }
            }
        }
    }

    /// The turn ended, so what was held back was speech after all.
    pub fn end(&mut self) -> String {
        let held = std::mem::take(self).held;
        without_silence(&held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leaked_tool_call_is_hidden_however_it_is_cut() {
        let said = |pieces: &[&str]| {
            let mut leaks = Leaks::default();
            let text: String = pieces.iter().map(|p| leaks.push(p, false)).collect();
            text + &leaks.end()
        };
        for pieces in [
            &["Sure. \u{9be}\u{9ac}call:ask_hermes{request:What's up} Done."][..],
            &[
                "Sure. \u{9be}\u{9ac}call",
                ":ask_her",
                "mes{request:",
                "What's",
                " up} Done.",
            ],
            &["Sure. call: ask_hermes {a}call:x{b} Done."],
        ] {
            assert_eq!(said(pieces), "Sure.  Done.", "{pieces:?}");
        }
        assert_eq!(said(&["Give them a call"]), "Give them a call");
        assert_eq!(said(&["Recall: it works"]), "Recall: it works");
        assert_eq!(said(&["<No Speech>{x} Hi"]), " Hi");
    }

    #[test]
    fn speech_after_an_unclosed_leak_comes_back() {
        let mut leaks = Leaks::default();
        assert_eq!(leaks.push("call:ask_hermes{request", false), "");
        assert_eq!(leaks.push("It is sunny.", true), "It is sunny.");
        assert_eq!(leaks.push("call:ask_hermes{", false), "");
        assert_eq!(leaks.push(&"x".repeat(OPEN_MAX), false), "");
        assert_eq!(leaks.push("Back.", false), "Back.");
    }
}
