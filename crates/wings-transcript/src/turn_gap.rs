//! The distance between rows of the transcript.

use wings_tokens::generated::spacing;

use super::{assistant_pair_gap, assistant_shows_hover_actions};
use crate::model::{MessageRole, TranscriptMessage};
use crate::spoken_line::is_spoken_line;

/// What was said one after the other in a call is one list (`voice-spoken-lines.tsx`).
const SPOKEN_LINE_GAP_PX: f32 = 2.0;

/// Top margin before message `idx` in `msgs` (`519585b` `thread/redesign.css:490-506`).
/// Settled text-bearing assistant replies mount `[data-slot="aui_msg-actions"]` (`30px`
/// `min-height`) while zeroing `aui_message-group`'s `18px` `padding-bottom`, so the next
/// user row's `12px` prompt clearance adds on top (`30 + 12 = 42px` total).
///
/// A notice belongs to the turn above it: Desktop keeps `18px` before it, under the actions of a
/// reply that has them, and those actions also close the turn after it.
pub(crate) fn message_top_margin(idx: usize, msgs: &[TranscriptMessage]) -> f32 {
    if idx == 0 {
        return 0.0;
    }
    let (prev, curr) = (&msgs[idx - 1], msgs[idx].role);
    let clearance = spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE;
    let turn_gap = spacing::PORTAL_CONVERSATION_TURN_GAP;
    let notice = turn_gap - clearance;
    if is_spoken_line(prev) && is_spoken_line(&msgs[idx]) {
        return SPOKEN_LINE_GAP_PX;
    }
    if curr == MessageRole::System {
        let actions = assistant_shows_hover_actions(prev);
        return if actions { turn_gap + notice } else { notice };
    }
    if prev.role == MessageRole::System && curr == MessageRole::User {
        let mut turn = msgs[..idx].iter().rev();
        let mut turn = turn.by_ref().take_while(|m| m.role != MessageRole::User);
        return if turn.any(assistant_shows_hover_actions) {
            0.0
        } else {
            notice
        };
    }
    match (prev.role, curr) {
        (MessageRole::User, MessageRole::User) => (turn_gap - 2.0 * clearance).max(0.0),
        (MessageRole::Assistant, MessageRole::User) if !prev.content.trim().is_empty() => turn_gap,
        (MessageRole::User, _) | (_, MessageRole::User) => (turn_gap - clearance).max(0.0),
        (MessageRole::Assistant, MessageRole::Assistant) => assistant_pair_gap(prev, &msgs[idx]),
        _ => notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Distances measured in Desktop: an error card and its note, and a reply and its review note.
    #[test]
    fn a_notice_keeps_desktops_distance_from_its_turn() {
        let msg = |role, id: &str, content: &str| TranscriptMessage {
            role,
            id: id.to_owned(),
            content: content.to_owned(),
            ..TranscriptMessage::default()
        };
        let gaps = |reply: TranscriptMessage| {
            let msgs = [
                msg(MessageRole::User, "u", "Go"),
                reply,
                msg(MessageRole::System, "s", "Note"),
                msg(MessageRole::User, "v", "Thanks"),
            ];
            [message_top_margin(2, &msgs), message_top_margin(3, &msgs)]
        };
        assert_eq!(gaps(msg(MessageRole::Assistant, "a", "")), [18.0, 18.0]);
        assert_eq!(gaps(msg(MessageRole::Assistant, "a", "Done.")), [48.0, 0.0]);
    }

    #[test]
    fn lines_of_one_call_stand_close_together() {
        let line = |kind: Option<&str>| TranscriptMessage {
            role: MessageRole::System,
            notice_kind: kind.map(str::to_owned),
            ..TranscriptMessage::default()
        };
        let [user, voice] = [crate::spoken_line::USER, crate::spoken_line::VOICE];
        let msgs = [line(Some(user)), line(Some(voice)), line(None)];
        assert_eq!(message_top_margin(1, &msgs), SPOKEN_LINE_GAP_PX);
        assert_eq!(message_top_margin(2, &msgs), 18.0);
    }
}
