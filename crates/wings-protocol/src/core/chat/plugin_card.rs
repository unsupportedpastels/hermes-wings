//! Cards that plugins post into a chat. Wings shows a card's own text; drawing the card itself
//! takes the plugin's Desktop code. A card has one row, whether it came from its event, from the
//! stored chat or from both.

use serde_json::Value;

use super::*;
use crate::core::history::normalize::parse_display_metadata;

/// Marks [`Row::call`] of a card; the second part names the plugin and the card.
const CARD: &str = "plugin.card";

type Id = (String, String);

/// Which card `card` is, or `None` when it does not say.
fn id_of(card: &Value) -> Option<Id> {
    let (plugin, id) = (
        field(card, "plugin_id").trim(),
        field(card, "card_id").trim(),
    );
    let named = !plugin.is_empty() && !id.is_empty();
    named.then(|| (CARD.to_owned(), format!("{plugin}\n{id}")))
}

/// True when the stored message `m` is a card. Its role says that the user wrote it.
pub(in crate::core) fn is_stored(m: &Value) -> bool {
    field(m, "display_kind").trim() == "plugin_card"
}

impl Chat {
    /// Adds the row of a stored card. Its content is a line for the model, so the card's own text
    /// is shown when it has one. Returns `false` when `m` is no card.
    pub(super) fn push_stored_card(&mut self, m: &Value) -> bool {
        if !is_stored(m) {
            return false;
        }
        let meta = parse_display_metadata(&m["display_metadata"]).unwrap_or_default();
        let shown = field(&meta, "display_text").trim();
        let text = if shown.is_empty() {
            body_and_media(m).0
        } else {
            shown.to_owned()
        };
        if !text.trim().is_empty() {
            let i = self.push("system", text);
            let row = &mut self.rows[i];
            row.durable = m["row_id"].as_u64().or_else(|| m["id"].as_u64());
            row.durable_id = row.durable;
            row.call = id_of(&meta["plugin_card"]);
            row.created_at_ms = parse_unix_ms(&m["timestamp"]);
            row.created_at = row.created_at_ms.map(|t| t / 1000);
        }
        true
    }

    /// Adds the card of a `plugin.card` event unless the chat has it.
    pub(in crate::core) fn push_live_card(&mut self, payload: &Value) {
        let id = id_of(payload);
        if id.is_some() && !self.rows.iter().any(|r| r.call == id) {
            let i = self.push("system", field(payload, "text").trim().to_owned());
            self.rows[i].call = id;
        }
    }

    /// Removes the cards from events that the stored chat has too.
    pub(super) fn drop_repeated_cards(&mut self) {
        let is_card = |r: &&Row| r.call.as_ref().is_some_and(|(kind, _)| kind == CARD);
        let stored = self.rows.iter().filter(is_card);
        let stored: Vec<_> = stored
            .filter(|r| r.durable.is_some())
            .map(|r| r.call.clone())
            .collect();
        if stored.is_empty() {
            return;
        }
        for i in (0..self.rows.len()).rev() {
            let row = &self.rows[i];
            if row.durable.is_none() && row.call.is_some() && stored.contains(&row.call) {
                self.remove_row(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn stored(id: u64) -> Value {
        json!({ "id": id, "role": "user", "content": "[deploys posted a card c1]",
            "display_kind": "plugin_card", "display_metadata": {
                "display_text": "Deploy finished",
                "plugin_card": { "plugin_id": "deploys", "card_id": "c1" } } })
    }

    fn live() -> Value {
        json!({ "plugin_id": "deploys", "card_id": "c1", "text": "Deploy finished" })
    }

    fn shown(chat: &Chat) -> Vec<(&str, &str)> {
        let rows = chat.rows.iter();
        rows.map(|r| (r.role, r.text.as_str())).collect()
    }

    #[test]
    fn a_stored_card_shows_its_own_text_and_is_not_the_users() {
        let mut chat = Chat::snapshot(&json!({ "messages": [stored(4)] }));
        assert_eq!(shown(&chat), [("system", "Deploy finished")]);
        chat.push_live_card(&live());
        assert_eq!(chat.rows.len(), 1, "a replayed event adds nothing");
    }

    #[test]
    fn a_card_from_its_event_gives_way_to_the_stored_one() {
        let mut chat = Chat::default();
        chat.push_live_card(&live());
        let other = json!({ "plugin_id": "deploys", "card_id": "c2", "text": "Another" });
        chat.push_live_card(&other);
        let page = Chat::snapshot(&json!({ "messages": [stored(4)] })).rows;
        chat.replace_prefix(0, page);
        assert_eq!(
            shown(&chat),
            [("system", "Deploy finished"), ("system", "Another")]
        );
        assert_eq!(chat.rows[0].durable, Some(4));
    }

    #[test]
    fn a_card_without_metadata_keeps_its_text() {
        let raw =
            json!({ "id": 1, "role": "user", "content": "Plain", "display_kind": "plugin_card" });
        let chat = Chat::snapshot(&json!({ "messages": [raw] }));
        assert_eq!(shown(&chat), [("system", "Plain")]);
    }
}
