//! When an open model picker needs its usage read again.
//!
//! The gateway answers `model.options` from its cache and reads the accounts in the background,
//! so a first answer can lack a reading. It sends no event when one arrives.
//!
//! Some logins are read only for an open picker (`usage.on_demand`). For a chat the gateway
//! leaves out the chat's own login, and every login while the chat's agent is not running.
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::chat::{array, field};
use super::picker_usage::{ModelsScope, PoolAccountState, ProviderUsage};
use super::{Action, CatalogProvider, Chat, Client};

/// The gateway drops a reading after this long.
const READING_LIFETIME: Duration = Duration::from_secs(15 * 60);

fn waits_for_reading(row: &CatalogProvider) -> bool {
    row.usage_pending
        || row.usage.as_ref().is_some_and(|u| {
            u.accounts
                .iter()
                .any(|a| a.state == PoolAccountState::Unknown)
        })
}

fn reports_usage(row: &CatalogProvider) -> bool {
    row.usage.is_some() || row.plan_usage.is_some() || !row.usage_windows.is_empty()
}

impl ProviderUsage {
    /// How this login's usage is shown, without any numbers.
    pub(super) fn without_reading(&self) -> Self {
        Self {
            windows: Vec::new(),
            model_shares: Vec::new(),
            last_known: None,
            unavailable: false,
            ..self.clone()
        }
    }
}

impl CatalogProvider {
    fn is_named(&self, provider: &str) -> bool {
        self.slug.trim().eq_ignore_ascii_case(provider.trim())
    }

    /// Whether the usage in this row says anything in `chat`. An open picker reads the logins of
    /// the profile, and a chat can use another account at its own provider.
    pub fn usage_counts_in(&self, chat: &Chat) -> bool {
        let own = &chat.model.provider;
        let draft = chat.id.is_empty() && chat.stored.is_empty();
        draft || !self.is_on_demand_usage() || !(own.trim().is_empty() || self.is_named(own))
    }
}

impl Client {
    /// Drops the numbers of an earlier opening. They are read again.
    pub(super) fn forget_readings(&mut self) {
        let mut changed = false;
        for row in &mut self.model_catalog {
            if !row.is_on_demand_usage() {
                continue;
            }
            let empty = row.usage.as_ref().map(ProviderUsage::without_reading);
            if row.usage != empty {
                (row.usage, row.usage_windows) = (empty, Vec::new());
                changed = true;
            }
        }
        if changed {
            self.picker_usage.bump_revision();
        }
    }

    /// Asks for the logins that are read only for an open picker, as `chat` may see them.
    pub(super) fn ask_usage(&mut self, chat: Option<String>) -> bool {
        self.picker_usage.invalidate_open();
        let mut params = json!({"explicit_only": true, "picker_usage": true});
        if let Some(id) = &chat {
            params["session_id"] = json!(id);
        }
        self.picker_usage.asked_chat = chat;
        let action = Action::PickerUsage(self.picker_usage.open_gen);
        self.rpc_sent(action, "model.options", params)
    }

    /// Asks once more, without the chat, if `v` is what the gateway says for a chat whose agent
    /// is not running. A running chat gets every login but its own, so an empty answer is not
    /// enough if that could be the one left out: the chat must be idle and on a known provider.
    pub(super) fn ask_usage_without_chat(&mut self, v: &Value) -> bool {
        let Some(asked) = self.picker_usage.asked_chat.take() else {
            return false;
        };
        let slot = self.slot;
        let mut tabs = self.tabs.iter();
        let Some(tab) = tabs.find(|t| t.slot == slot && t.chat.id == asked) else {
            return false;
        };
        let none = v["providers"].is_array() && array(&v["providers"]).is_empty();
        let own = &tab.chat.model.provider;
        let known = self.model_catalog.iter().any(|row| row.is_named(own));
        let mut rows = self.model_catalog.iter();
        let useful = rows.any(|row| row.is_on_demand_usage() && row.usage_counts_in(&tab.chat));
        none && !tab.chat.busy && known && useful && self.ask_usage(None)
    }

    /// Whether a login in the list still has no reading.
    pub fn usage_missing(&self) -> bool {
        self.model_catalog.iter().any(waits_for_reading)
    }

    /// Whether the list shows readings the gateway itself would no longer show at `now`.
    pub fn usage_out_of_date(&self, now: Instant) -> bool {
        self.picker_usage
            .catalog_at
            .get(&self.slot)
            .is_some_and(|at| now.saturating_duration_since(*at) >= READING_LIFETIME)
            && self.model_catalog.iter().any(reports_usage)
    }

    /// Finishes a new list. `old` is the one it replaced: readings an open picker asked for
    /// on their own are not part of `model.options` and would vanish with it. A list for a chat
    /// can lack even the note that a login is read that way, which does not depend on the chat.
    pub(super) fn catalog_replaced(
        &mut self,
        old: &[CatalogProvider],
        scope: Option<&ModelsScope>,
        v: &Value,
    ) {
        self.picker_usage
            .catalog_at
            .insert(self.slot, Instant::now());
        let of_chat =
            !field(v, "session_id").is_empty() || scope.is_some_and(|s| !s.session_id.is_empty());
        if !of_chat
            && !self.model_catalog.is_empty()
            && let Ok(bytes) = serde_json::to_vec(v)
            && bytes.len() <= 2 * 1024 * 1024
        {
            self.picker_usage.raw_unscoped_models.insert(
                self.slot,
                (
                    self.profile().to_owned(),
                    self.picker_usage.revision,
                    std::sync::Arc::new(bytes),
                ),
            );
        }
        for row in &mut self.model_catalog {
            let mut on_demand = old.iter().filter(|p| p.is_on_demand_usage());
            let Some(prev) = on_demand.find(|p| p.slug == row.slug) else {
                continue;
            };
            let bare = row.is_single_account() && row.usage.is_none() && row.plan_usage.is_none();
            if of_chat && bare {
                row.usage = prev.usage.as_ref().map(ProviderUsage::without_reading);
            }
            if self.picker_usage.is_open && row.is_on_demand_usage() {
                row.usage.clone_from(&prev.usage);
                row.usage_windows.clone_from(&prev.usage_windows);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Action;
    use serde_json::{Value, json};

    fn listed(rows: Value) -> Client {
        let mut c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
        c.receipt(1, Action::Models, json!({"providers": rows}));
        c
    }

    #[test]
    fn a_login_without_a_reading_is_missing_until_it_arrives() {
        let row = json!([{"slug": "p", "models": ["m"], "usage_pending": true}]);
        assert!(listed(row).usage_missing());
        let pool = json!([{"slug": "p", "models": ["m"], "usage": {"windows": [],
            "accounts": [{"id": "a", "label": "A", "state": "unknown"}]}}]);
        assert!(listed(pool).usage_missing());
        let read = json!([{"slug": "p", "models": ["m"],
            "usage": {"windows": [{"label": "5h", "used_percent": 10.0}]}}]);
        let c = listed(read);
        assert!(!c.usage_missing());
        let now = Instant::now();
        assert!(!c.usage_out_of_date(now));
        assert!(c.usage_out_of_date(now + READING_LIFETIME));
    }

    #[test]
    fn a_new_list_keeps_the_readings_an_open_picker_asked_for() {
        let rows = json!([{"slug": "p", "models": ["m"], "authenticated": true,
            "usage": {"on_demand": true, "windows": []}}]);
        let mut c = listed(rows.clone());
        c.picker_usage.is_open = true;
        assert!(c.apply_picker_usage(&json!({"providers": [{"slug": "p",
            "usage": {"on_demand": true, "windows": [{"label": "5h", "used_percent": 10.0}]}}]})));
        c.receipt(2, Action::Models, json!({"providers": rows}));
        assert_eq!(c.model_catalog[0].usage_windows.len(), 1);
    }
}
