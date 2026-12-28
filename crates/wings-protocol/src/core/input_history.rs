//! Bounded per-chat sent-message record.
//!
//! Interactive Up/Down recall was superseded by `wings_composer::PromptHistory`
//! and `wings_protocol::prompt_history`; this minimal buffer stays wired to
//! `Tab::input_history` and `commands_send`.
use std::collections::VecDeque;

/// Maximum locally retained fallback entries (matches Desktop `prompt-history.ts` `MAX_ENTRIES`).
pub const MAX_ENTRIES: usize = 1_000;

#[derive(Default)]
pub struct InputHistory {
    extra: VecDeque<String>,
}

impl InputHistory {
    pub fn record_sent(&mut self, text: &str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && self.extra.back().map(String::as_str) != Some(trimmed) {
            while self.extra.len() >= MAX_ENTRIES {
                self.extra.pop_front();
            }
            self.extra.push_back(trimmed.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_sent_trims_dedups_and_bounds_entries() {
        let mut h = InputHistory::default();
        h.record_sent("   ");
        assert!(h.extra.is_empty());

        h.record_sent(" first ");
        h.record_sent("first");
        h.record_sent("second");
        h.record_sent("first");
        assert_eq!(
            h.extra.iter().map(String::as_str).collect::<Vec<_>>(),
            ["first", "second", "first"]
        );

        let mut capped = InputHistory::default();
        for i in 0..(MAX_ENTRIES + 25) {
            capped.record_sent(&format!("msg-{i}"));
        }
        // Consecutive duplicate at cap must not evict an older retained entry.
        capped.record_sent(&format!("msg-{}", MAX_ENTRIES + 24));
        capped.record_sent("   ");
        assert_eq!(capped.extra.len(), MAX_ENTRIES);
        assert_eq!(capped.extra.front().map(String::as_str), Some("msg-25"));
        assert_eq!(
            capped.extra.back().map(String::as_str),
            Some(format!("msg-{}", MAX_ENTRIES + 24).as_str())
        );
    }
}
