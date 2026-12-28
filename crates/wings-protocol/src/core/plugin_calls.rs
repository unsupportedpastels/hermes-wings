//! What the plugin host needs from a gateway connection: free-form requests, and notes a
//! `composer.middleware` handler adds to the agent's copy of one message.

use serde_json::Value;

use super::*;

/// Notes waiting for their message. Old ones go first, so an abandoned send leaves no growth.
const MAX_AGENT_NOTES: usize = 32;

/// `(text as sent, note)` pairs, oldest first.
#[derive(Default)]
pub struct AgentNotes(Vec<(String, String)>);

impl AgentNotes {
    fn add(&mut self, text: &str, note: String) {
        let text = text.trim();
        self.0.retain(|(sent, _)| sent != text);
        if note.is_empty() {
            return;
        }
        if self.0.len() >= MAX_AGENT_NOTES {
            self.0.remove(0);
        }
        self.0.push((text.to_owned(), note));
    }

    fn take(&mut self, text: &str) -> Option<String> {
        let at = self.0.iter().position(|(sent, _)| sent == text.trim())?;
        Some(self.0.remove(at).1)
    }
}

impl Client {
    /// Sends `method` for a plugin on the connection of `profile`, or the active one.
    ///
    /// It waits for a connection that is being made. `None` when there is none to be had or
    /// `params` is not an object.
    pub fn plugin_request(
        &mut self,
        profile: Option<&str>,
        method: &str,
        params: Value,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        if !params.is_object() {
            return None;
        }
        let own = self.slot;
        let slot = match profile.map(str::trim).filter(|p| !p.is_empty()) {
            Some(name) => self.ensure_agent(name)?,
            None => own,
        };
        self.request_when_online(slot, method, params)
    }

    /// Id of the newest request, for tests that answer it.
    #[doc(hidden)]
    pub fn last_request_id(&self) -> u64 {
        self.next_id
    }

    /// Adds `note` to the agent's copy of the next message whose text is `text`.
    pub fn stage_agent_note(&mut self, text: &str, note: String) {
        self.agent_notes.add(text, note);
    }

    /// `session.steer` has no field for a note.
    pub(super) fn drop_agent_note(&mut self, text: &str) {
        let _ = self.agent_notes.take(text);
    }

    /// Adds a staged note to a resent `prompt.submit`.
    pub(super) fn add_agent_note(&mut self, params: &mut Value) {
        let text = params["text"].as_str().unwrap_or_default().to_owned();
        if let Some(note) = self.agent_notes.take(&text) {
            params["api_text"] = Value::String(format!("{text}{note}"));
        }
    }

    /// `roster` followed by a note staged for `text`, if either exists.
    pub(super) fn join_agent_note(&mut self, text: &str, roster: Option<String>) -> Option<String> {
        match (roster, self.agent_notes.take(text)) {
            (Some(mut both), Some(note)) => {
                both.push_str(&note);
                Some(both)
            }
            (roster, note) => roster.or(note),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentNotes;

    #[test]
    fn a_note_goes_to_its_own_message_once() {
        let mut notes = AgentNotes::default();
        notes.add("hello", " [ctx]".into());
        notes.add("other", String::new());
        assert_eq!(notes.take("something else"), None);
        assert_eq!(notes.take(" hello ").as_deref(), Some(" [ctx]"));
        assert_eq!(notes.take("hello"), None);
        (0..100).for_each(|i| notes.add(&i.to_string(), "n".into()));
        assert_eq!((notes.take("0"), notes.0.len()), (None, 32));
    }
}
