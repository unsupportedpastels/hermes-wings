//! Ephemeral per-tool-call live progress (`tool.progress`, matching Desktop `store/tool-progress.ts`).
//!
//! Stored on [`super::Chat`] (already scoped per session/tab so reused call IDs such as `call_0`
//! never collide across chats), never persisted, never bumps `timeline_revision`.

use std::collections::HashMap;

use serde_json::Value;

use super::field;

/// Defensive cap so a misbehaving server cannot grow the ephemeral progress map unboundedly.
const MAX_ENTRIES: usize = 256;

/// Latest progress reading for one running tool call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ToolProgress {
    pub percent: Option<u64>,
    pub message: Option<String>,
}

impl ToolProgress {
    /// Formats progress identically to Desktop `formatToolProgress` (`42% · refining mesh`).
    pub fn format(&self) -> String {
        match (self.percent, self.message.as_deref()) {
            (Some(p), Some(m)) if !m.is_empty() => format!("{p}% \u{00b7} {m}"),
            (Some(p), _) => format!("{p}%"),
            (None, Some(m)) if !m.is_empty() => m.to_owned(),
            (None, _) => String::new(),
        }
    }
}

/// Per-chat ephemeral map of active `tool.progress` readings keyed by call identifier.
#[derive(Clone, Debug, Default)]
pub struct ToolProgressMap {
    entries: HashMap<String, ToolProgress>,
    rev: u64,
    /// Set when the user stops the turn so late in-flight `tool.progress` frames are ignored
    /// until a new turn or tool call begins (matching Desktop `deps.sessionInterrupted`).
    blocked: bool,
}

impl ToolProgressMap {
    /// Monotonic revision bumped only when the visible map contents actually change.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Looks up progress for `id`, stripping a trailing `:<digits>` batch suffix when needed
    /// (matching Desktop `toolCallId.replace(/:\d+$/, '')`).
    pub fn get(&self, id: &str) -> Option<&ToolProgress> {
        if id.is_empty() {
            return None;
        }
        if let Some(entry) = self.entries.get(id) {
            return Some(entry);
        }
        let base = strip_batch_index(id)?;
        self.entries.get(base)
    }

    /// Looks up and formats progress for a tool row, checking `item_id` then `tool_call_id`.
    pub fn format_for(&self, item_id: &str, tool_call_id: &str) -> Option<String> {
        let entry = self.get(item_id).or_else(|| self.get(tool_call_id))?;
        let text = entry.format();
        (!text.is_empty()).then_some(text)
    }

    /// Applies one `tool.progress` event payload. Returns `true` if the stored entry changed.
    pub fn apply(&mut self, payload: &Value) -> bool {
        if self.blocked {
            return false;
        }
        let id = call_id_from(payload);
        if id.is_empty() {
            return false;
        }
        let next = ToolProgress {
            percent: parse_percent(&payload["percent"]),
            message: parse_message(payload),
        };
        if next.percent.is_none() && next.message.is_none() {
            return self.remove(id);
        }
        if let Some(prev) = self.entries.get(id) {
            if *prev == next {
                return false;
            }
            self.entries.insert(id.to_owned(), next);
            self.rev = self.rev.wrapping_add(1);
            return true;
        }
        if self.entries.len() >= MAX_ENTRIES {
            return false;
        }
        self.entries.insert(id.to_owned(), next);
        self.rev = self.rev.wrapping_add(1);
        true
    }

    /// Removes progress for a completed tool call (including any matching batch suffix).
    pub fn remove(&mut self, id: &str) -> bool {
        if id.is_empty() || self.entries.is_empty() {
            return false;
        }
        let mut changed = self.entries.remove(id).is_some();
        if let Some(base) = strip_batch_index(id) {
            changed |= self.entries.remove(base).is_some();
        }
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        changed
    }

    /// Removes progress extracted from a `tool.complete` payload.
    pub fn remove_payload(&mut self, payload: &Value) -> bool {
        let id = call_id_from(payload);
        self.remove(id)
    }

    /// Clears all entries and re-enables recording for subsequent turns.
    pub fn clear(&mut self) {
        self.blocked = false;
        if !self.entries.is_empty() {
            self.entries.clear();
            self.rev = self.rev.wrapping_add(1);
        }
    }

    /// Clears all entries and ignores late `tool.progress` events until [`Self::unblock`].
    pub fn interrupt(&mut self) {
        self.clear();
        self.blocked = true;
    }

    /// Re-enables recording when a new turn or tool call starts.
    pub fn unblock(&mut self) {
        self.blocked = false;
    }
}

fn call_id_from(payload: &Value) -> &str {
    ["tool_id", "call_id", "tool_call_id"]
        .into_iter()
        .map(|k| field(payload, k).trim())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn parse_percent(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u.min(100));
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 {
        Some((f.round() as u64).min(100))
    } else {
        None
    }
}

fn parse_message(payload: &Value) -> Option<String> {
    let raw = field(payload, "message").trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

fn strip_batch_index(id: &str) -> Option<&str> {
    let (base, suffix) = id.rsplit_once(':')?;
    (!base.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
        .then_some(base)
}

#[cfg(test)]
#[path = "tool_progress_tests.rs"]
mod tests;
