//! Failed turns as transcript rows: added live or from history, dismissed, and what they forbid.

use serde_json::Value;

use super::chat::{now_ms, parse_unix_ms};
use super::error_surface::ErrorSurface;
use super::{Chat, Client, ErrorCardData, Row, history};

impl Chat {
    /// Appends a failed turn's card.
    pub(in crate::core) fn push_error_card(
        &mut self,
        error: &str,
        surface: Option<ErrorSurface>,
    ) -> usize {
        let i = self.push("error", error.to_owned());
        self.rows[i].error_card = Some(ErrorCardData {
            surface,
            error: error.to_owned(),
            model: self.model.model.clone(),
            provider: self.model.provider.clone(),
            failed_at_ms: Some(now_ms()),
            draft_restored: false,
        });
        i
    }

    /// Appends the card a stored failed turn kept. Returns `true` when it replaces the stored
    /// notice: the free-plan card says everything the notice does, and offers the resend.
    pub(in crate::core) fn push_stored_failure(&mut self, msg: &Value) -> bool {
        let Some(card) = history::machine_notice::failed_turn_card(msg) else {
            return false;
        };
        let replaces = card
            .surface
            .as_ref()
            .is_some_and(ErrorSurface::is_free_plan_limit);
        let i = self.push("error", card.error.clone());
        let ms = parse_unix_ms(&msg["timestamp"]);
        self.rows[i].created_at_ms = ms;
        self.rows[i].created_at = ms.map(|t| t / 1000);
        self.rows[i].error_card = Some(ErrorCardData {
            failed_at_ms: ms,
            ..card
        });
        replaces
    }
}

impl Client {
    /// Drops the error card with row key `key` from `view_id`'s transcript.
    pub fn dismiss_error(&mut self, view_id: u64, key: u64) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| {
            let found = |r: &Row| r.key == key && r.error_card.is_some();
            if let Some(i) = c.chat.rows.iter().position(found) {
                c.chat.remove_row(i);
            }
        });
    }
}
