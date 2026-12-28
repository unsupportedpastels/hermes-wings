//! Keeps archived and deleted chats out of session lists requested before the removal.
use super::{Action, Client};
use std::collections::HashMap;

/// Newest request id sent when a chat was removed, per `(slot, session id)`.
#[derive(Default)]
pub(in crate::core) struct RemovedSessions(HashMap<(u64, String), u64>);

impl RemovedSessions {
    fn hides(&self, slot: u64, rpc_id: u64, id: &str) -> bool {
        !self.0.is_empty()
            && self
                .0
                .get(&(slot, id.to_owned()))
                .is_some_and(|&newest| rpc_id <= newest)
    }
}

impl Client {
    /// Records confirmed removals. Every list already requested was read before them, so its rows
    /// for these chats are stale. A later request is trusted again, which is how Undo restores one.
    pub(in crate::core) fn note_removed_sessions(&mut self, ids: &[String]) {
        let oldest_read = self
            .pending
            .iter()
            .filter(|(_, p)| matches!(p.action, Action::List { .. }))
            .map(|(&id, _)| id)
            .min();
        let slot = self.slot;
        self.removed_sessions
            .0
            .retain(|(s, _), newest| *s != slot || oldest_read.is_some_and(|id| id <= *newest));
        if oldest_read.is_none() {
            return;
        }
        for id in ids {
            self.removed_sessions
                .0
                .insert((slot, id.clone()), self.next_id);
        }
    }

    pub(in crate::core) fn is_removed_row(&self, rpc_id: u64, id: &str) -> bool {
        self.removed_sessions.hides(self.slot, rpc_id, id)
    }
}

#[cfg(test)]
mod tests {
    use crate::api::{Command, Connection, Event};
    use crate::core::{Client, Phase};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn online() -> (Client, UnboundedReceiver<Command>) {
        let (tx, rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.test_set_profile("default");
        (c, rx)
    }

    fn lists(rx: &mut UnboundedReceiver<Command>) -> Vec<u64> {
        let mut ids = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "session.list"
            {
                ids.push(id);
            }
        }
        ids
    }

    fn answer(c: &mut Client, ids: &[u64], rows: &Value) {
        for &id in ids {
            let result = Ok(json!({"sessions": rows}));
            c.event(Event::Result { id, result });
        }
    }

    fn shown(c: &Client) -> Vec<&str> {
        c.sessions.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn list_requested_before_a_removal_cannot_bring_the_chat_back() {
        let (mut c, mut rx) = online();
        let rows = json!([
            {"session_id": "gone", "title": "Gone", "message_count": 2, "last_active": 2.0},
            {"session_id": "kept", "title": "Kept", "message_count": 2, "last_active": 1.0},
        ]);
        c.list(false);
        let sent = lists(&mut rx);
        assert_eq!(sent.len(), 2);
        let profile = c.profile().to_owned();
        c.retire_closed(&profile, &["gone".to_owned()]);
        answer(&mut c, &sent, &rows);
        assert_eq!(shown(&c), ["kept"]);
        assert!(lists(&mut rx).is_empty(), "the fence must not add a read");

        // Undo restores the chat, and the next read shows it.
        c.list(false);
        let again = lists(&mut rx);
        answer(&mut c, &again, &rows);
        assert_eq!(shown(&c), ["gone", "kept"]);
    }
}
