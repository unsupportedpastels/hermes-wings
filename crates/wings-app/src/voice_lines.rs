//! Places what was said in a live call between the messages of its chat.

use wings_protocol::voice_live::Speaker;
use wings_protocol::voice_live::captions::Line;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::spoken_line::{USER, VOICE};

fn is_line(m: &TranscriptMessage) -> bool {
    matches!(m.notice_kind.as_deref(), Some(USER | VOICE))
}

/// Adds each line after the message that was last when it began. A message that is no longer known
/// by that name, as after a reload, is found by its time.
pub(crate) fn add(messages: &mut Vec<TranscriptMessage>, lines: &[(i64, Line)]) {
    for (n, (at, line)) in lines.iter().enumerate() {
        let id = line.after.map(|key| format!("row-{key}"));
        let named = id.and_then(|id| messages.iter().rposition(|m| m.id == id));
        let mut to = named.map_or_else(
            || {
                let later = |m: &TranscriptMessage| m.created_at_ms.is_some_and(|t| t > *at);
                let first = messages.iter().position(|m| !is_line(m) && later(m));
                first.unwrap_or(messages.len())
            },
            |i| i + 1,
        );
        while messages.get(to).is_some_and(is_line) {
            to += 1;
        }
        let kind = match line.speaker {
            Speaker::User => USER,
            Speaker::Voice => VOICE,
        };
        messages.insert(
            to,
            TranscriptMessage {
                id: format!("voice-line-{at}-{n}"),
                role: MessageRole::System,
                content: line.text.clone(),
                notice_kind: Some(kind.to_owned()),
                ..TranscriptMessage::default()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_stand_where_they_were_said() {
        let message = |id: &str, at| TranscriptMessage {
            id: id.into(),
            created_at_ms: Some(at),
            ..TranscriptMessage::default()
        };
        let line = |text: &str, after, at| {
            let line = Line {
                speaker: Speaker::User,
                text: text.into(),
                after,
                start: 0,
            };
            (at, line)
        };
        let mut all = vec![message("row-1", 10), message("row-2", 30)];
        let lines = [
            line("a", Some(1), 11),
            line("b", Some(1), 12),
            // The chat was loaded again and its messages have other names.
            line("c", Some(99), 20),
            line("d", None, 40),
        ];
        add(&mut all, &lines);
        let order: Vec<&str> = all
            .iter()
            .map(|m| {
                if is_line(m) {
                    m.content.as_str()
                } else {
                    m.id.as_str()
                }
            })
            .collect();
        assert_eq!(order, ["row-1", "a", "b", "c", "row-2", "d"]);
    }
}
