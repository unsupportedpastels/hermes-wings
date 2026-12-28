//! The chat list as it was last seen, so that a start shows it at once.
//!
//! The rules are those of Hermes Desktop's `sidebar-snapshot.ts`: at most 200 rows, never the
//! text of a message, nothing about work in progress, only written from a list the gateway has
//! confirmed, not again while nothing changed, and gone when the list is empty. It is kept with
//! the saved chats (`saved.rs`), whose rules for accounts, sign-out and age apply.
use super::saved::{Place, SavedChats};
use crate::api::Connection;
use crate::core::types::is_placeholder_title;
use crate::core::{Client, Phase, field};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const VERSION: u64 = 1;
const MAX_ROWS: usize = 200;
const MAX_AGENTS: usize = 256;
/// What the agent cards show. Everything else in the reply stays out.
const AGENT_FIELDS: &[&str] = &[
    "avatar",
    "avatar_mask",
    "avatar_url",
    "bot_title",
    "color",
    "description",
    "display_name",
    "display_name_from_machine",
    "emoji",
    "handle",
    "has_avatar",
    "icon",
    "image",
    "is_default",
    "mask",
    "name",
    "previous_names",
    "shape",
    "title",
];
/// An agent has these when its chats can be opened.
const REACHABLE: &[&str] = &["canonical_session", "worker_session", "last_session"];

/// Which file has which chat list.
pub type Written = (std::path::PathBuf, Option<String>);

/// A chat list ready to be written.
pub struct ListImage {
    saved: Arc<SavedChats>,
    place: Place,
    account: Connection,
    text: Option<String>,
}

impl ListImage {
    /// Writes it, unless it is what was written `last`. Returns what is on disk now.
    pub fn write(self, last: Option<Written>) -> Written {
        let now = (self.place.path(), self.text);
        if last.as_ref() != Some(&now) {
            match &now.1 {
                Some(text) => {
                    let body = text.as_bytes();
                    self.saved.save(&self.place, None, body, &self.account);
                }
                None => self.saved.forget(&self.place),
            }
        }
        now
    }
}

fn small(v: &Value) -> bool {
    v.as_str().is_none_or(|s| s.len() <= 2_048)
}

fn agent_row(row: &Value) -> Value {
    let pick = |from: &Value| -> Map<String, Value> {
        let kept = AGENT_FIELDS.iter().filter_map(|k| Some((*k, from.get(k)?)));
        kept.filter(|(_, v)| !v.is_null() && small(v))
            .map(|(k, v)| (k.to_owned(), v.clone()))
            .collect()
    };
    let mut out = pick(row);
    for key in REACHABLE.iter().filter(|k| row.get(**k).is_some()) {
        out.insert((*key).to_owned(), Value::Null);
    }
    let mut look = pick(&row["ui_meta"]["hermes-bots"]);
    for key in ["imageKind", "image_kind"] {
        if let Some(v) = row["ui_meta"]["hermes-bots"].get(key) {
            look.insert(key.to_owned(), v.clone());
        }
    }
    out.insert("ui_meta".to_owned(), json!({"hermes-bots": look}));
    Value::Object(out)
}

impl Client {
    /// Whether anything is kept for the next start.
    pub fn keeps_chats(&self) -> bool {
        self.reader.saved_chats().is_some()
    }

    /// Keeps the chats of this client under `dir`, for tests of the app.
    #[doc(hidden)]
    pub fn keep_chats_in(&mut self, dir: std::path::PathBuf) {
        self.reader.saved = Some(Arc::new(SavedChats::new(dir)));
    }

    fn list_rows(&self) -> Vec<Value> {
        let rows = self.sessions.iter().take(MAX_ROWS);
        rows.map(|s| {
            let x = self.session_extras.get(&s.id).cloned().unwrap_or_default();
            // An untitled chat is called by its first message.
            let title = Some(&s.title).filter(|t| x.titled && !is_placeholder_title(t));
            json!({
                "id": s.id,
                "title": title,
                "detail": s.detail,
                "last_active": s.active_at,
                "started_at": x.created_at,
                "source": x.source,
                "unread": x.unread,
                "archived": x.archived,
                "total_tokens": x.tokens,
                "cost_usd": x.cost_usd,
                "project_id": x.project_id,
                "parent_session_id": x.parent_session_id,
                "_reset_from": x.reset_from,
                "_lineage_root_id": x.durable_id,
                "_lineage_ids": x.lineage_ids,
            })
        })
        .collect()
    }

    /// The chat list to keep for the next start, together with `app`, the app's own part of the
    /// sidebar. `None` while the list on screen is not confirmed.
    pub fn list_image(&self, app: Value) -> Option<ListImage> {
        let settled = self.phase == Phase::Online && self.list_settled && !self.list_failed;
        let plain = self.query.is_empty() && self.search.trim().is_empty();
        if self.slot != 0 || !settled || !plain || self.list_unconfirmed() || self.listing() {
            return None;
        }
        let account = self.connection.clone()?;
        let saved = self.reader.saved_chats()?;
        let place = saved.list_place(&account)?;
        let text = (!self.sessions.is_empty()).then(|| {
            let agents = self.roster_reply.as_ref().map(|(_, v)| v);
            let agents = agents.and_then(|v| v["profiles"].as_array());
            let agents = agents.map(|all| all.iter().take(MAX_AGENTS).map(agent_row).collect());
            let agents: Vec<Value> = agents.unwrap_or_default();
            json!({
                "v": VERSION,
                "rows": self.list_rows(),
                "whole": self.sessions.len() <= MAX_ROWS,
                "cursor": self.cursor,
                "agents": agents,
                "app": app,
            })
            .to_string()
        });
        Some(ListImage {
            saved,
            place,
            account,
            text,
        })
    }

    /// While the first connection is made: shows the list as it was last seen. Returns the app's
    /// part of it. The rows count as unconfirmed until the gateway has been asked.
    pub fn show_saved_list(&mut self) -> Option<Value> {
        let blank = self.slot == 0 && self.sessions.is_empty() && self.agents.is_empty();
        if self.phase != Phase::Connecting || !blank || self.one_use {
            return None;
        }
        let saved = self.reader.saved_chats()?;
        let place = saved.list_place(self.connection.as_ref()?)?;
        let found = saved.load(&place)?;
        let mut v: Value = serde_json::from_slice(&found.body).ok()?;
        let mut rows = v["rows"].take();
        if v["v"] != VERSION || rows.as_array().is_none_or(Vec::is_empty) {
            saved.forget(&place);
            return None;
        }
        rows.as_array_mut()?.truncate(MAX_ROWS);
        self.apply_session_list(
            0,
            false,
            &json!({"sessions": rows, "next_cursor": v["cursor"]}),
        );
        for s in &mut self.sessions {
            if let Some(row) = rows.as_array()?.iter().find(|r| field(r, "id") == s.id) {
                field(row, "detail").clone_into(&mut s.detail);
            }
        }
        self.list_check.shown_from_disk(v["whole"] == true);
        self.list_settled = false;
        self.show_saved_agents(&json!({"profiles": v["agents"].take()}));
        Some(v["app"].take())
    }
}

#[cfg(test)]
#[path = "saved_list_tests.rs"]
mod tests;
