//! Woken and hidden-prompt turn boundary tracking for stored and live `Chat` timelines.
use super::{Chat, Row, field};
use serde_json::Value;

#[cfg(test)]
#[path = "hidden_turn_tests.rs"]
mod tests;

fn display_metadata_flag(msg: &Value, key: &str) -> bool {
    fn check(v: &Value, key: &str, depth: u8) -> bool {
        match v {
            Value::Object(map) => map.get(key) == Some(&Value::Bool(true)),
            Value::String(s) if depth > 0 => {
                serde_json::from_str::<Value>(s).is_ok_and(|p| check(&p, key, depth - 1))
            }
            _ => false,
        }
    }
    check(&msg["display_metadata"], key, 2)
}

fn hidden_content(msg: &Value) -> &Value {
    ["display_content", "content", "text", "context", "name"]
        .iter()
        .find_map(|key| {
            let v = msg.get(*key)?;
            match v {
                Value::Null => None,
                Value::String(s) if s.is_empty() && *key != "display_content" => None,
                _ => Some(v),
            }
        })
        .unwrap_or(&Value::Null)
}

/// What a hidden stored row still shows, without its words. The gateway hides what the agent says
/// in a turn it started itself until that turn has ended, not what the agent does: Hermes Desktop
/// draws the calls, results and thoughts of such rows (`chat-messages/hydration.ts`).
pub(in crate::core) fn work_of(msg: &Value) -> Option<Value> {
    const WORK: [&str; 6] = [
        "tool_calls",
        "display_reasoning",
        "reasoning",
        "reasoning_content",
        "reasoning_details",
        "tool_call_id",
    ];
    const KEPT: [&str; 9] = [
        "id",
        "row_id",
        "session_id",
        "profile",
        "role",
        "timestamp",
        "display_metadata",
        "tool_call_labels",
        "finish_reason",
    ];
    let role = field(msg, "role");
    if msg["display_kind"] != "hidden"
        || !matches!(role, "assistant" | "tool" | "function")
        || display_metadata_flag(msg, "model_only")
    {
        return None;
    }
    if role != "assistant" {
        let mut shown = msg.clone();
        shown["display_kind"] = Value::Null;
        return Some(shown);
    }
    let some = |v: &Value| !v.is_null() && v != "" && v.as_array().is_none_or(|a| !a.is_empty());
    let row = msg.as_object()?;
    WORK.iter().any(|k| some(&msg[*k])).then(|| {
        row.iter()
            .filter(|(k, _)| WORK.contains(&k.as_str()) || KEPT.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

/// Whether a hidden stored row starts a new turn rather than continuing the previous one.
///
/// Matches Hermes Desktop's `startsHiddenTurn`: a `[System:` recovery nudge or a hidden prompt
/// following an interrupted assistant row stays in the current turn, while preserving any
/// `pending` hidden-turn boundary already opened before visible output.
pub(in crate::core) fn starts_hidden_turn(
    display_kind: &str,
    content: &Value,
    stopped: bool,
    pending: bool,
) -> bool {
    let text = content.as_str().unwrap_or_default();
    pending || (display_kind == "hidden" && !stopped && !text.trim_start().starts_with("[System:"))
}

/// Marks the newest row as the place its turn was stopped. False when that row is no part of a reply.
pub(super) fn mark_stopped(rows: &mut [Row]) -> bool {
    let reply = |r: &&mut Row| matches!(r.role, "assistant" | "model" | "tool" | "reasoning");
    match rows.last_mut().filter(reply) {
        Some(row) => {
            row.interrupted = true;
            true
        }
        None => false,
    }
}

/// Tracks hidden-prompt boundaries across sequential stored history rows.
#[derive(Default)]
pub(in crate::core) struct HiddenTurnTracker {
    pending: bool,
    stopped: bool,
}

impl HiddenTurnTracker {
    /// Record a row without [`work_of`] whose `display_kind` is `"hidden"`. `shown` are the rows
    /// drawn so far: a stop without text is stored as a hidden row behind them.
    pub(in crate::core) fn observe_hidden(&mut self, msg: &Value, shown: &mut [Row]) {
        if display_metadata_flag(msg, "model_only") {
            return;
        }
        let role = field(msg, "role");
        if matches!(role, "assistant" | "tool" | "function") {
            if role == "assistant" && display_metadata_flag(msg, "interrupted") {
                self.stopped = true;
                mark_stopped(shown);
            }
            return;
        }
        self.pending =
            starts_hidden_turn("hidden", hidden_content(msg), self.stopped, self.pending);
    }

    /// Update boundary state for a non-hidden message and stamp its first emitted row if pending.
    pub(in crate::core) fn observe_message(
        &mut self,
        role: &str,
        msg: &Value,
        emitted: &mut [Row],
    ) {
        if matches!(role, "assistant" | "tool" | "function") {
            if let Some(first) = emitted.first_mut() {
                if self.pending {
                    first.after_hidden_prompt = true;
                    self.pending = false;
                }
                self.stopped = role == "assistant" && display_metadata_flag(msg, "interrupted");
                if self.stopped {
                    mark_stopped(emitted);
                }
            } else if role == "assistant" && display_metadata_flag(msg, "interrupted") {
                self.stopped = true;
            }
        } else {
            if !emitted.is_empty() {
                self.pending = false;
            }
            self.stopped = false;
        }
    }
}

/// Live-stream anchor detecting a turn started without its own visible prompt row.
#[derive(Default)]
pub(super) struct TurnBoundary {
    live: bool,
    anchor_key: Option<u64>,
}

impl TurnBoundary {
    /// Anchor at a turn start or the preceding turn's completion receipt.
    pub(super) fn arm(&mut self, rows: &[Row]) {
        self.live = true;
        self.anchor_key = rows.last().map(|r| r.key);
    }

    /// Disarm the boundary when a turn finishes or fails.
    pub(super) fn clear(&mut self) {
        self.live = false;
        self.anchor_key = None;
    }

    /// True when the next emitted row will be the first output of a woken live turn.
    ///
    /// Tool calls, reasoning and the error card of a failed reply are sibling rows
    /// of the assistant bubble. Any of them can be the last row at completion.
    pub(super) fn opens(&self, rows: &[Row]) -> bool {
        self.live
            && self.anchor_key.is_some_and(|key| {
                rows.last().is_some_and(|r| {
                    r.key == key
                        && (matches!(r.role, "assistant" | "tool" | "reasoning")
                            || r.error_card.is_some())
                })
            })
    }
}

/// Index of the newest assistant row in the current turn, stopping at a user or woken-turn boundary.
pub(super) fn last_turn_assistant_idx(
    rows: &[Row],
    boundary: &TurnBoundary,
    include_model: bool,
) -> Option<usize> {
    if boundary.opens(rows) {
        return None;
    }
    for (i, row) in rows.iter().enumerate().rev() {
        if row.role == "user" || row.display_kind.is_some() {
            break;
        }
        if row.role == "assistant" || (include_model && row.role == "model") {
            return Some(i);
        }
        if row.after_hidden_prompt {
            break;
        }
    }
    None
}

impl Chat {
    /// Push a live assistant/reasoning row and mark it if it opens a woken turn.
    pub(super) fn push_turn_row(&mut self, role: &'static str, text: String) -> usize {
        let mark = self.boundary.opens(&self.rows);
        let idx = self.push(role, text);
        self.rows[idx].after_hidden_prompt = mark;
        idx
    }
}
