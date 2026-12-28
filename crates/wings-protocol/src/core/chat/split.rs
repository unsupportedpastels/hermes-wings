//! Where one paragraph of a reply ends and the next begins.
//!
//! The gateway seals the text before a tool call with `message.interim`. That frame can be missed,
//! or never sent, so a tool call ends the text above it either way
//! (`lib/chat-messages/parts.ts:645-668`). Without this, later text would grow the earlier
//! paragraph and the final answer would overwrite it.
use super::Chat;

impl Chat {
    /// The streaming row, once a tool call sits below it.
    fn text_above_tool(&self) -> Option<usize> {
        let i = self.stream?;
        let below = self.rows.get(i + 1..)?;
        below.iter().any(|r| r.role == "tool").then_some(i)
    }

    /// Ends the streaming paragraph when a tool call followed it, keeping the stream position.
    pub(super) fn split_at_tool(&mut self) {
        if let Some(i) = self.text_above_tool() {
            self.cut_text.push_str(&self.rows[i].text);
            let offset = self.offset;
            self.seal_active_stream();
            self.offset = offset;
        }
    }

    /// The part of a turn's final `text` that belongs below its last tool call.
    pub(super) fn own_answer(&mut self, text: String) -> String {
        let shown = self.text_above_tool().map(|i| self.rows[i].text.trim());
        if text.is_empty() || shown == Some(text.trim()) {
            return text;
        }
        self.split_at_tool();
        // Some gateways send every paragraph of the turn again; only an exact repeat is dropped.
        let cut = std::mem::take(&mut self.cut_text);
        match text.strip_prefix(cut.as_str()) {
            Some(rest) if !cut.is_empty() => rest.trim_start().to_owned(),
            _ => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Runs a turn and returns its rows as `(role, text)`.
    fn turn(events: &[(&str, &str)]) -> Vec<(&'static str, String)> {
        let mut chat = Chat::default();
        chat.begin("Fix it".into(), "s1".into());
        for (kind, text) in events {
            let payload = if kind.starts_with("tool") {
                json!({"tool_id": text, "name": "terminal", "result": "ok"})
            } else {
                json!({"text": text})
            };
            chat.receive(&json!({"type": kind, "payload": payload}));
        }
        let rows = chat.rows.iter().skip(1);
        rows.map(|r| (r.role, r.text.clone())).collect()
    }

    fn said(rows: &[(&'static str, String)]) -> Vec<String> {
        let said = rows.iter().filter(|(role, _)| *role == "assistant");
        said.map(|(_, text)| text.clone()).collect()
    }

    const NOTE: (&str, &str) = ("message.delta", "I will patch.");
    const START: (&str, &str) = ("tool.start", "c1");
    const END: (&str, &str) = ("tool.complete", "c1");

    #[test]
    fn a_tool_call_ends_the_text_above_it() {
        let (all, fixed) = (("message.delta", "All "), ("message.delta", "fixed"));
        let live = turn(&[NOTE, START, END, all, fixed]);
        let roles: Vec<_> = live.iter().map(|(role, _)| *role).collect();
        assert_eq!(roles, ["assistant", "tool", "assistant"]);
        assert_eq!(said(&live), ["I will patch.", "All fixed"]);
    }

    #[test]
    fn the_final_answer_replaces_only_the_last_paragraph() {
        // The second is a gateway that repeats the whole turn.
        for last in ["All fixed.", "I will patch.\n\nAll fixed."] {
            let done = ("message.complete", last);
            let draft = ("message.delta", "All");
            for rows in [
                turn(&[NOTE, START, END, draft, done]),
                turn(&[NOTE, START, END, done]),
            ] {
                assert_eq!(said(&rows), ["I will patch.", "All fixed."]);
            }
        }
    }

    #[test]
    fn an_answer_already_above_a_late_call_is_not_repeated() {
        let done = ("message.complete", "I will patch.");
        assert_eq!(said(&turn(&[NOTE, START, END, done])), ["I will patch."]);
        // The gateway's own seal may also come after the call has started.
        let seal = ("message.interim", "I will patch.");
        assert_eq!(said(&turn(&[NOTE, START, seal, END])), ["I will patch."]);
    }
}
