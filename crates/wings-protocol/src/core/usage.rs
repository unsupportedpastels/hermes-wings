//! The gateway's own token counts of a chat, kept for plugins.

use serde_json::{Map, Value};

const TOTALS: [&str; 4] = ["calls", "input", "output", "total"];
const KNOWN: [&str; 15] = [
    "avg_tps",
    "cache_hit_pct",
    "cache_miss",
    "cache_warm_until",
    "calls",
    "compressions",
    "context_estimated",
    "context_max",
    "context_percent",
    "context_source",
    "context_used",
    "cost_usd",
    "input",
    "output",
    "total",
];
/// A complete report that leaves one of these out says that it no longer applies.
const CURRENT: [&str; 2] = ["cache_miss", "cache_warm_until"];
/// Names in a live tick, and what the full report calls them.
const TICK: [(&str, &str); 8] = [
    ("api_calls", "calls"),
    ("compression_count", "compressions"),
    ("context_length", "context_max"),
    ("last_prompt_tokens", "context_used"),
    ("prompt_cache_miss", "cache_miss"),
    ("prompt_cache_warm_until", "cache_warm_until"),
    ("tokens_per_s", "avg_tps"),
    ("total_tokens", "total"),
];

#[derive(Clone, Default)]
pub(super) struct Usage(Map<String, Value>);

impl Usage {
    /// Takes over what `v` reports and keeps the rest, as Desktop does.
    pub(super) fn merge(&mut self, v: &Value, tick: bool) {
        if v[if tick { "api_calls" } else { "calls" }].is_number() {
            CURRENT.iter().for_each(|key| drop(self.0.remove(*key)));
        }
        let mut take = |from: &str, to: &str| {
            // Zero means "not measured" in a tick.
            if let Some(value) = v.get(from).filter(|n| !n.is_null() && !(tick && **n == 0)) {
                self.0.insert(to.to_owned(), value.clone());
            }
        };
        if tick {
            TICK.iter().for_each(|(from, to)| take(from, to));
        } else {
            KNOWN.iter().for_each(|key| take(key, key));
        }
    }

    pub(super) fn complete(&self) -> Option<Value> {
        let all = TOTALS
            .iter()
            .all(|key| self.0.get(*key).is_some_and(Value::is_number));
        all.then(|| Value::Object(self.0.clone()))
    }
}

impl crate::core::Client {
    /// Token use of the chat in `view`, in the gateway's own field names. `None` until the
    /// gateway has sent all the totals.
    pub fn usage_for(&self, view: u64) -> Option<Value> {
        let tab = self.tabs.iter().find(|t| t.view_id == view)?;
        tab.chat.metrics.usage.complete()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn usage_is_reported_once_the_totals_are_known() {
        let mut usage = Usage::default();
        usage.merge(&json!({ "api_calls": 2, "last_prompt_tokens": 50 }), true);
        assert_eq!(usage.complete(), None);
        let full = json!({ "calls": 3, "input": 10, "output": 4, "total": 14, "secret": "x" });
        usage.merge(&full, false);
        usage.merge(
            &json!({ "total_tokens": 20, "last_prompt_tokens": 0 }),
            true,
        );
        let known =
            json!({ "calls": 3, "input": 10, "output": 4, "total": 20, "context_used": 50 });
        assert_eq!(usage.complete(), Some(known));
    }

    #[test]
    fn a_complete_report_ends_what_it_leaves_out() {
        let mut usage = Usage::default();
        let miss = json!({ "observed": "miss", "surprises": 1, "later_field": [1] });
        let full = json!({ "calls": 1, "input": 1, "output": 1, "total": 2, "cache_miss": miss });
        usage.merge(&full, false);
        usage.merge(&json!({ "tokens_per_s": 9 }), true);
        // Handed on whole, with the fields this version does not know.
        assert_eq!(usage.complete().unwrap()["cache_miss"], miss);
        usage.merge(&json!({ "api_calls": 2 }), true);
        assert_eq!(usage.complete().unwrap().get("cache_miss"), None);
        let tick = json!({ "prompt_cache_miss": miss, "prompt_cache_warm_until": 7 });
        usage.merge(&tick, true);
        let now = usage.complete().unwrap();
        assert_eq!(
            (&now["cache_miss"], &now["cache_warm_until"]),
            (&miss, &json!(7))
        );
    }
}
