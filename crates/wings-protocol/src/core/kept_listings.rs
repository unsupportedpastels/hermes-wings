//! File listings of the `@` menu, kept for a moment: typing a path walks in and out of the same
//! folders, and each step used to list them again. Files change without an event, so not longer.
use super::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const HOLDS: Duration = Duration::from_secs(15);
const MAX: usize = 64;

/// By connection and everything that was asked with (word, chat, folder).
#[derive(Default)]
pub(super) struct KeptListings(HashMap<(u64, String), (Value, Instant)>);

impl Client {
    pub(super) fn kept_listing(&self, asked: &str) -> Option<Value> {
        let (v, at) = self.kept_listings.0.get(&(self.slot, asked.to_owned()))?;
        (at.elapsed() < HOLDS).then(|| v.clone())
    }

    pub(super) fn keep_listing(&mut self, asked: String, v: &Value) {
        let kept = &mut self.kept_listings.0;
        kept.retain(|_, (_, at)| at.elapsed() < HOLDS);
        if kept.len() < MAX {
            kept.insert((self.slot, asked), (v.clone(), Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Command;
    use crate::core::Phase;
    use serde_json::json;

    #[test]
    fn walking_back_up_a_path_lists_it_once() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.tools_test_owner(0, "default");
        (c.phase, c.chat.id) = (Phase::Online, "s1".into());
        let mut walk = |c: &mut Client, draft: &str| {
            c.draft = draft.into();
            c.complete_at(draft.len());
            let mut asked = 0;
            while let Ok(sent) = rx.try_recv() {
                asked += usize::from(
                    matches!(sent, Command::Rpc { method, .. } if method == "complete.path"),
                );
                let text = format!("{draft}file.rs");
                c.at_result(Some(&json!({"items": [{"text": text}]})));
            }
            assert!(!c.mentions.loading);
            assert!(
                c.mentions
                    .rows
                    .iter()
                    .any(|r| r.insert == format!("{draft}file.rs"))
            );
            asked
        };
        let steps = ["@src/", "@src/core/", "@src/", "@src/core/"];
        assert_eq!(steps.map(|s| walk(&mut c, s)), [1, 1, 0, 0]);

        c.chat.cwd = Some("/elsewhere".into());
        assert_eq!(walk(&mut c, "@src/"), 1, "another folder");
        for (_, at) in c.kept_listings.0.values_mut() {
            *at = Instant::now().checked_sub(HOLDS).unwrap();
        }
        assert_eq!(walk(&mut c, "@src/"), 1, "files may have changed");
    }
}
