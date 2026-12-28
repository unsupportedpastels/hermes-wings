//! "Waiting on teammates" (`bot_delivery.list`) state and helpers
//! (1:1 port of Desktop `plugins/hermes-bots/teammate-waits.tsx` and `teammate-wait-locales.ts`).

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TeammateDelivery {
    pub delivery_id: String,
    pub target: String,
    #[serde(default)]
    pub target_handle: String,
    pub state: String,
    #[serde(default)]
    pub since: f64,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub waiting_on: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

pub const TITLE: &str = "Waiting on teammates";
pub const STALE_COPY: &str = "Couldn't refresh — showing the last known state.";
pub const NEVER_RESENT_COPY: &str = "Nothing here is ever resent. An unknown outcome means the teammate may already have acted — open its chat before asking again.";
const MAX_DELIVERIES: usize = 1_024;

/// Plain words for a failed row's typed reason (Desktop `teammate-wait-locales.ts`).
pub fn failure_reason_text(reason: Option<&str>, error: Option<&str>) -> String {
    match reason {
        Some("provider_auth_or_access") => "its model provider rejected the key".into(),
        Some("provider_quota_limit") => "its provider is out of credits".into(),
        Some("provider_rate_limit") => "its provider is rate-limiting".into(),
        Some("provider_server_error") => "its provider is unreachable".into(),
        Some("missing_config") => "it has no model set up".into(),
        Some("model_unavailable") => "its model is unavailable".into(),
        Some("context_overflow") => "its context is full".into(),
        Some("runtime_offline") => "it is offline".into(),
        Some("queued_expired") => "it never picked it up".into(),
        Some("delivery_timeout") => "timed out".into(),
        Some("agent_blocked") => "it is blocked".into(),
        Some("cancelled") => "cancelled".into(),
        _ => error
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown error")
            .to_owned(),
    }
}

pub fn delivery_status_label(row: &TeammateDelivery) -> String {
    match row.state.as_str() {
        "queued" => "Queued".into(),
        "claimed" => "Picked up".into(),
        "working" => "Working on it".into(),
        "waiting_on_you" => {
            if row.waiting_on.as_deref() == Some("approval") {
                "Waiting on you — approve or deny".into()
            } else {
                "Waiting on you — answer its question".into()
            }
        }
        "failed" => {
            if row.reason.as_deref() == Some("unknown_outcome") {
                "Outcome unknown".into()
            } else {
                format!(
                    "Failed: {}",
                    failure_reason_text(row.reason.as_deref(), row.error.as_deref())
                )
            }
        }
        other => other.to_owned(),
    }
}

pub fn compact_age(since_secs: f64, now_secs: f64) -> String {
    if !since_secs.is_finite() || !now_secs.is_finite() {
        return "0s".into();
    }
    let diff = (now_secs - since_secs).max(0.0) as u64;
    if diff < 60 {
        format!("{diff}s")
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86400)
    }
}

pub fn visible_deliveries<'a>(
    rows: &'a [TeammateDelivery],
    dismissed: &HashSet<String>,
) -> Vec<&'a TeammateDelivery> {
    rows.iter()
        .filter(|row| row.state != "failed" || !dismissed.contains(&row.delivery_id))
        .collect()
}

fn is_missing_method(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("-32601")
        || lower.contains("method not found")
        || lower.contains("method-not-found")
        || lower.contains("unknown method")
        || lower.contains("no such method")
        || lower.contains("not implemented")
        || lower.contains("unsupported")
}

impl Client {
    pub fn poll_teammate_waits(&mut self) -> bool {
        if self.phase != Phase::Online {
            return false;
        }
        let Some(tab) = self.tabs.get(self.routing.unwrap_or(self.selected)) else {
            return false;
        };
        if tab.bot_root.is_none() || tab.teammate_waits_unsupported {
            return false;
        }
        let view = tab.view_id;
        if self
            .pending
            .values()
            .any(|p| matches!(p.action, Action::BotDeliveryList(v) if v == view))
        {
            return false;
        }
        self.rpc(
            Action::BotDeliveryList(view),
            "bot_delivery.list",
            json!({}),
        );
        true
    }

    pub fn dismiss_delivery(&mut self, delivery_id: &str) {
        if !delivery_id.is_empty()
            && !self.dismissed_deliveries.contains(delivery_id)
            && self.dismissed_deliveries.len() < MAX_DELIVERIES
        {
            self.dismissed_deliveries.insert(delivery_id.to_owned());
        }
    }

    pub(super) fn teammate_waits_receipt(&mut self, view_id: u64, v: &Value) {
        if !self.in_scope(v)
            || v.get("sender")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty() && s != self.profile())
        {
            return;
        }
        let Some(idx) = self.index_of(view_id) else {
            return;
        };
        let rows: Vec<TeammateDelivery> = v["deliveries"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .take(MAX_DELIVERIES)
                    .filter_map(|item| {
                        serde_json::from_value::<TeammateDelivery>(item.clone()).ok()
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.tabs[idx].teammate_waits = rows;
        self.tabs[idx].teammate_waits_stale = false;
    }

    pub(super) fn teammate_waits_failed(&mut self, view_id: u64, message: &str) {
        let Some(idx) = self.index_of(view_id) else {
            return;
        };
        if is_missing_method(message) {
            self.tabs[idx].teammate_waits.clear();
            self.tabs[idx].teammate_waits_stale = false;
            self.tabs[idx].teammate_waits_unsupported = true;
        } else {
            self.tabs[idx].teammate_waits_stale = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teammate_waits_parses_scopes_and_classifies_errors() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            profile: "atlas".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        assert!(!c.poll_teammate_waits(), "requires bot_root");
        c.bot_root = Some("root".into());
        assert!(c.poll_teammate_waits());
        let view = c.view_id;
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::Rpc { method, params, .. })
                if method == "bot_delivery.list" && params == json!({"profile": "atlas"})
        ));
        assert!(!c.poll_teammate_waits(), "dedupes in-flight poll");

        // Foreign sender or profile is ignored.
        c.teammate_waits_receipt(
            view,
            &json!({"sender": "birch", "deliveries": [{"delivery_id": "d0", "target": "x", "state": "queued"}]}),
        );
        c.teammate_waits_receipt(
            view,
            &json!({"profile": "birch", "deliveries": [{"delivery_id": "d0", "target": "x", "state": "queued"}]}),
        );
        assert!(c.teammate_waits.is_empty());

        // Matching sender with null optional fields.
        c.teammate_waits_receipt(
            view,
            &json!({
                "sender": "atlas",
                "deliveries": [
                    {
                        "delivery_id": "d1",
                        "target": "birch",
                        "target_handle": "@birch",
                        "state": "waiting_on_you",
                        "since": 100.0,
                        "preview": "Check PR",
                        "waiting_on": "approval",
                        "reason": null,
                        "error": null
                    },
                    {
                        "delivery_id": "d2",
                        "target": "cedar",
                        "state": "failed",
                        "reason": "unknown_outcome"
                    }
                ]
            }),
        );
        assert_eq!(c.teammate_waits.len(), 2);
        assert_eq!(
            delivery_status_label(&c.teammate_waits[0]),
            "Waiting on you — approve or deny"
        );
        assert_eq!(
            delivery_status_label(&c.teammate_waits[1]),
            "Outcome unknown"
        );
        c.dismiss_delivery("d2");
        assert_eq!(
            visible_deliveries(&c.teammate_waits, &c.dismissed_deliveries).len(),
            1
        );
        assert_eq!(compact_age(100.0, 90.0), "0s");
        assert_eq!(compact_age(f64::NAN, 90.0), "0s");
        assert_eq!(compact_age(f64::INFINITY, 90.0), "0s");
        assert_eq!(compact_age(100.0, f64::INFINITY), "0s");
        assert_eq!(compact_age(f64::NEG_INFINITY, 90.0), "0s");

        // Transient error marks stale without dropping rows.
        c.teammate_waits_failed(view, "storage_unavailable");
        assert!(c.teammate_waits_stale);
        assert!(!c.teammate_waits_unsupported);
        assert_eq!(c.teammate_waits.len(), 2);

        // Missing-method variants mark unsupported and clear rows.
        for msg in ["-32601", "Method-not-found", "no such method"] {
            c.teammate_waits_unsupported = false;
            c.teammate_waits_failed(view, msg);
            assert!(c.teammate_waits_unsupported, "{msg}");
        }
    }

    #[test]
    fn poll_teammate_waits_is_noop_when_tabs_empty_or_cursor_oob() {
        for (clear, selected, routing) in [
            (false, 99, None),
            (false, 0, Some(42)),
            (false, 99, Some(42)),
            (true, 0, None),
            (true, 99, Some(42)),
        ] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut c = Client::new(tx);
            c.phase = Phase::Online;
            c.bot_root = Some("root".into());
            let view = c.view_id;
            if clear {
                c.tabs.clear();
            }
            c.selected = selected;
            c.routing = routing;
            assert!(!c.poll_teammate_waits());
            if clear {
                c.teammate_waits_receipt(view, &json!({"deliveries": []}));
                c.teammate_waits_failed(view, "unavailable");
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn teammate_waits_caps_deliveries_dismissed_and_resets_unsupported_on_reconnect() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://host.invalid".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        c.bot_root = Some("root".into());
        let view = c.view_id;

        // `deliveries` is capped at `MAX_DELIVERIES`.
        let many: Vec<Value> = (0..MAX_DELIVERIES + 50)
            .map(|i| json!({"delivery_id": format!("d{i}"), "target": "t", "state": "queued"}))
            .collect();
        c.teammate_waits_receipt(view, &json!({"sender": "default", "deliveries": many}));
        assert_eq!(c.teammate_waits.len(), MAX_DELIVERIES);
        assert_eq!(c.teammate_waits[0].delivery_id, "d0");
        assert_eq!(
            c.teammate_waits[MAX_DELIVERIES - 1].delivery_id,
            format!("d{}", MAX_DELIVERIES - 1)
        );

        // `dismissed_deliveries` is capped at `MAX_DELIVERIES`; empty and overflow are ignored.
        c.dismiss_delivery("");
        assert!(c.dismissed_deliveries.is_empty());
        for i in 0..MAX_DELIVERIES + 25 {
            c.dismiss_delivery(&format!("x{i}"));
        }
        assert_eq!(c.dismissed_deliveries.len(), MAX_DELIVERIES);
        assert!(c.dismissed_deliveries.contains("x0"));
        assert!(
            !c.dismissed_deliveries
                .contains(&format!("x{MAX_DELIVERIES}"))
        );
        c.dismiss_delivery("x0");
        assert_eq!(c.dismissed_deliveries.len(), MAX_DELIVERIES);

        // A secondary slot's unsupported flag is untouched when root reconnects.
        let mut other_tab = Tab::new(view + 1);
        other_tab.slot = 99;
        other_tab.teammate_waits_unsupported = true;
        c.tabs.push(other_tab);

        c.teammate_waits_failed(view, "method not found");
        assert!(c.teammate_waits_unsupported);
        assert!(!c.poll_teammate_waits());

        // Reconnect clears `teammate_waits_unsupported` for the reconnecting slot's tabs only.
        c.phase = Phase::Connecting;
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        assert!(!c.tabs[0].teammate_waits_unsupported);
        assert!(c.tabs[1].teammate_waits_unsupported);
        assert!(c.poll_teammate_waits());
    }
}
