//! When an open model picker needs its usage read again.
//!
//! The gateway answers `model.options` from its cache and reads the accounts in the background,
//! so a first answer can lack a reading. It sends no event when one arrives.
use std::time::{Duration, Instant};

use super::picker_usage::PoolAccountState;
use super::{CatalogProvider, Client};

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

impl Client {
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
    /// on their own are not part of `model.options` and would vanish with it.
    pub(super) fn catalog_replaced(&mut self, old: &[CatalogProvider]) {
        self.picker_usage
            .catalog_at
            .insert(self.slot, Instant::now());
        if !self.picker_usage.is_open {
            return;
        }
        for row in &mut self.model_catalog {
            if row.is_on_demand_usage()
                && let Some(prev) = old
                    .iter()
                    .find(|p| p.slug == row.slug && p.is_on_demand_usage())
            {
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
