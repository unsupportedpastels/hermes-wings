//! Where progress notes end, and which earlier answer must stay readable.
use crate::model::TranscriptMessage;
use std::borrow::Cow;

const FULL_ANSWER_LENGTH: usize = 600;

pub(super) struct Notes {
    until: usize,
    answer: Option<usize>,
}

impl Notes {
    pub(super) fn of(turn: &[TranscriptMessage]) -> Self {
        // A message's prose precedes its calls. Keep the last prose even if a late
        // call shares its bubble, and all prose after the last call.
        // A card repeats its body in content for display, not as assistant prose.
        let last_text = turn
            .iter()
            .rposition(|m| m.error_card.is_none() && !m.content.trim().is_empty());
        let last_call = turn.iter().rposition(|m| !m.tool_calls.is_empty());
        let until = last_call
            .zip(last_text)
            .map_or(0, |(call, text)| text.min(call + 1));
        // Avoid scanning the (often large) answer unless a note could outgrow it.
        let mut threshold = None;
        let answer = turn[..until].iter().rposition(|m| {
            if m.content.len() <= FULL_ANSWER_LENGTH || !candidate(m) {
                return false;
            }
            let limit = threshold.get_or_insert_with(|| {
                turn[until..]
                    .iter()
                    .filter(|m| m.error_card.is_none())
                    .map(|m| read_length(&m.content))
                    .sum::<usize>()
                    .max(FULL_ANSWER_LENGTH)
            });
            read_length(&m.content) > *limit
        });
        Self { until, answer }
    }

    pub(super) fn folds(&self, row: usize, msg: &TranscriptMessage) -> bool {
        row < self.until && self.answer != Some(row) && candidate(msg)
    }
}

fn candidate(msg: &TranscriptMessage) -> bool {
    let text = &msg.content;
    msg.error_card.is_none()
        && msg.attachments.is_empty()
        && !text.trim().is_empty()
        && !text
            .lines()
            .any(|line| line.trim_start().starts_with("MEDIA:"))
        && !text.match_indices("](").any(|(i, _)| {
            text[i + 2..].trim_start().starts_with("#media:")
                || text[..i]
                    .rsplit([']', '\n'])
                    .next()
                    .is_some_and(|alt| alt.contains("!["))
        })
}

/// Match the readable length used by `turn-work-fold.tsx`, in UTF-16 code units.
/// A broken link cannot swallow the rest of a line, or rescan it at every `](`.
fn read_length(text: &str) -> usize {
    let text = without_reasoning(text);
    let mut length = 0;
    let mut space = false;
    let mut count = |s: &str| {
        for c in s.chars() {
            if c.is_whitespace() || c == '\u{feff}' {
                space = length > 0;
            } else {
                length += usize::from(space) + c.len_utf16();
                space = false;
            }
        }
    };
    for mut line in text.split_inclusive('\n') {
        while let Some((label, target)) = line.split_once("](") {
            let Some((_, tail)) = target.split_once(')') else {
                break;
            };
            count(label);
            count("]");
            line = tail;
        }
        count(line);
    }
    length
}

/// Closed inline thoughts separate neighboring words. An unfinished thought
/// only hides the tail when it starts a block (`markdown-preprocess.ts`).
fn without_reasoning(text: &str) -> Cow<'_, str> {
    const TAGS: [&str; 7] = [
        "think",
        "thinking",
        "reasoning",
        "thought",
        "reasoning_scratchpad",
        "scratchpad",
        "analysis",
    ];
    if !text.contains('<') {
        return Cow::Borrowed(text);
    }
    let lower = text.to_ascii_lowercase();
    let mut missing = [false; TAGS.len()];
    let mut result = String::new();
    let mut start = 0;
    let mut scan = 0;
    while let Some(at) = lower[scan..].find('<').map(|i| scan + i) {
        scan = at + 1;
        let rest = &lower[scan..];
        let Some(index) = TAGS
            .iter()
            .position(|tag| rest.strip_prefix(tag).is_some_and(|s| s.starts_with('>')))
        else {
            continue;
        };
        if missing[index] {
            continue;
        }
        let tag = TAGS[index];
        let close = format!("</{tag}>");
        let Some(end) = rest.find(&close) else {
            // No later opener of this tag can close either.
            missing[index] = true;
            continue;
        };
        result.push_str(&text[start..at]);
        result.push(' ');
        scan += end + close.len();
        start = scan;
    }
    result.push_str(&text[start..]);
    let mut offset = 0;
    for line in result.split_inclusive('\n') {
        if let Some(after) = line.trim_start_matches([' ', '\t']).strip_prefix('<') {
            let name = after.split_once('>').map(|(name, _)| name);
            if TAGS.iter().any(|tag| match name {
                Some(name) => tag.eq_ignore_ascii_case(name),
                None => tag
                    .get(..after.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(after)),
            }) {
                break;
            }
        }
        offset += line.len();
    }
    result.truncate(offset);
    Cow::Owned(result)
}
