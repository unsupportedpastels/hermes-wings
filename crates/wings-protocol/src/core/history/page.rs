//! Turns one history reply into the rows of a page.
use super::http::{INVALID, LEGACY};
use super::*;
use projection::decode;

mod projection;
#[cfg(test)]
mod tests;

fn message_row_id(raw: &Value) -> Option<u64> {
    raw["row_id"]
        .as_u64()
        .or_else(|| raw["id"].as_u64())
        .filter(|x| *x > 0)
}

fn call_key(m: &Value, id: &str, sid: &str) -> Option<(String, String)> {
    let owner = m.get("session_id").map_or(Some(sid), Value::as_str)?;
    if owner.trim().is_empty() || id.trim().is_empty() {
        return None;
    }
    Some((owner.to_owned(), id.to_owned()))
}

fn profile_matches(val: &Value, expected: &str) -> bool {
    val.as_str()
        .is_some_and(|p| p.eq_ignore_ascii_case(expected))
}

fn owner_matches(v: &Value, profile: &str, sid: &str, allowed: &[String]) -> bool {
    if !profile_matches(&v["profile"], profile) {
        return false;
    }
    let resp_sid = field(v, "session_id");
    !resp_sid.is_empty()
        && (resp_sid == sid
            || allowed.iter().any(|s| s == resp_sid)
            || v["message"]["session_id"].as_str() == Some(sid)
            || v["messages"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|m| m["session_id"].as_str() == Some(sid))))
}

/// Reads the rows of one reply.
pub(super) fn parse(
    a: &Connection,
    sid: &str,
    allowed_sids: &[String],
    kind: &Kind,
    limit: usize,
    edge: Vec<Row>,
    bytes: &[u8],
) -> Result<Page, &'static str> {
    let mut v = decode(bytes).map_err(|_| INVALID)?;
    if v.get("profile").is_none() && v.get("session_id").is_none() {
        return Err(INVALID);
    }
    if !owner_matches(&v, &a.profile, sid, allowed_sids) {
        return Err("History belongs to another profile or session");
    }
    if let Kind::Detail(id) = kind {
        let m = v["message"].take();
        if m.get("profile")
            .filter(|p| !p.is_null())
            .is_some_and(|p| !profile_matches(p, &a.profile))
        {
            return Err("History belongs to another profile or session");
        }
        if m["id"] != *id
            || m["role"] != "tool"
            || m["content_truncated"] == true
            || !m["content"].is_string()
        {
            return Err(INVALID);
        }
        return Ok(Page {
            detail: Some(m["content"].as_str().unwrap().to_owned()),
            ..Default::default()
        });
    }
    let p = &v["pagination"];
    let rows = v["messages"].as_array().ok_or(INVALID)?;
    if rows.len() > limit {
        return Err(INVALID);
    }
    let (cursor, has_older, has_newer, end_offset) = match kind {
        Kind::Around(_) => {
            let offset = p["offset"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            let returned = p["returned"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(rows.len())
                .max(rows.len());
            let has_older = p["has_older"].as_bool().unwrap_or(false);
            let has_newer = p["has_newer"].as_bool().unwrap_or(false);
            let cur = p["next_cursor"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 2048)
                .map(str::to_owned);
            (cur, has_older, has_newer, offset.saturating_add(returned))
        }
        Kind::Newer {
            offset,
            boundary_row_id: prev_boundary,
        } => {
            let base_offset = p["offset"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(*offset);
            let returned = p["returned"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(rows.len())
                .max(rows.len());
            let next_end = base_offset.saturating_add(returned);
            let last_id = rows.last().and_then(message_row_id);
            let advanced = !rows.is_empty()
                && next_end > offset.saturating_add(1)
                && prev_boundary.is_none_or(|prev| last_id.is_some_and(|id| id != prev));
            let has_newer = advanced
                && p["has_more"]
                    .as_bool()
                    .or_else(|| p["has_newer"].as_bool())
                    .unwrap_or(rows.len() > 1 && rows.len() >= limit);
            (None, false, has_newer, next_end)
        }
        _ => {
            if p["order"] != "latest" {
                return Err(LEGACY);
            }
            let paged = p["limit"].as_u64().is_some_and(|n| n >= rows.len() as u64);
            if p["returned"] != rows.len() || !paged {
                return Err(INVALID);
            }
            let cur = if p["has_more"].as_bool().ok_or(INVALID)? {
                let s = p["next_cursor"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 2048)
                    .ok_or(LEGACY)?;
                if rows.is_empty() || matches!(kind, Kind::Older(prev) if prev == s) {
                    return Err("History cursor did not advance");
                }
                Some(s.to_string())
            } else {
                None
            };
            (cur, false, false, 0)
        }
    };
    let boundary_row_id = rows.last().and_then(message_row_id);
    let mut page = Page {
        cursor,
        has_older,
        has_newer,
        end_offset,
        boundary_row_id,
        ..Default::default()
    };
    let mut calls = HashMap::new();
    let mut leading = true;
    let mut hidden = chat::hidden_turn::HiddenTurnTracker::default();
    for raw in v["messages"].as_array_mut().unwrap() {
        let id = message_row_id(raw).ok_or(INVALID)?;
        if !page.ids.insert(id) {
            continue;
        }
        if raw
            .get("profile")
            .filter(|p| !p.is_null())
            .is_some_and(|p| !profile_matches(p, &a.profile))
        {
            return Err("History belongs to another profile or session");
        }
        if normalize::is_model_only(raw) {
            continue;
        }
        if let Some(work) = chat::hidden_turn::work_of(raw) {
            *raw = work;
        }
        if raw["display_kind"] == "hidden" {
            hidden.observe_hidden(raw, &mut page.rows);
            continue;
        }
        let is_notice = machine_notice::is_notice_message(field(raw, "role"), raw);
        let mut m = raw.take();
        let had_display_content = !m["display_content"].is_null();
        let raw_user_skill = (had_display_content && m["role"] == "user" && !is_notice)
            .then(|| {
                m["content"]
                    .as_str()
                    .and_then(normalize::raw_skill_invocation)
            })
            .flatten();
        let raw_notice_content = (had_display_content && is_notice)
            .then(|| {
                m["content"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .flatten();
        if had_display_content
            && !(is_notice
                && field(&m, "display_kind").trim().is_empty()
                && raw_notice_content.is_some())
        {
            m["content"] = m["display_content"].take();
        }
        if chat::plugin_card::is_stored(&m) {
            // Posted by a plugin during a turn: no prompt, so it ends nothing.
            m["role"] = "system".into();
        }
        if m["role"] != "tool" {
            leading = false;
        }
        if m["role"] == "user" {
            calls.clear();
            page.suppressed_reasoning = false;
            if !is_notice {
                media::normalize_user_message(&mut m);
                if m["content"].as_str().is_some_and(|s| s.trim().is_empty())
                    && let Some(invocation) = raw_user_skill
                {
                    m["content"] = Value::String(invocation);
                }
            }
        }
        if m["role"] == "assistant" && !is_notice {
            let mut tools = m["tool_calls"].take();
            if let Some(text) = tools.as_str() {
                tools = serde_json::from_str(text).unwrap_or_default();
            }
            for call in array(&tools) {
                if let Some((cid, name, args)) = normalize::extract_tool_call(call)
                    && let Some(key) = call_key(&m, cid, sid)
                {
                    calls.insert(key, (name, args));
                }
            }
            if normalize::normalize_assistant_message(&mut m, had_display_content) {
                page.suppressed_reasoning = true;
            }
        }
        let key = call_key(&m, field(&m, "tool_call_id"), sid);
        let mut paired = false;
        if m["role"] == "tool" {
            if let Some((name, args)) = key.as_ref().and_then(|k| calls.remove(k)) {
                paired = true;
                m["name"] = name;
                m["args"] = args;
            } else if m["name"].is_null() {
                m["name"] = m["tool_name"].take();
            }
            normalize::normalize_tool_message(&mut m);
        }
        let preview = m["content_truncated"] == true;
        let tool_ts_ms = normalize::parse_unix_ms(&m["timestamp"]);
        let mut one = Value::Object(Default::default());
        one["messages"] = Value::Array(vec![m]);
        let mut emitted = Chat::snapshot(&one).rows;
        let msg = &one["messages"][0];
        let obs_role = if is_notice {
            "system"
        } else {
            field(msg, "role")
        };
        hidden.observe_message(obs_role, msg, &mut emitted);
        super::super::queue::delivery::stored_ids(msg, &mut page.sends);
        if !emitted.is_empty() {
            push_page_reaction(&mut page.reactions, id, &msg["display_metadata"]);
        }
        for mut row in emitted {
            row.durable = Some(id);
            row.durable_id.get_or_insert(id);
            if let Some(ref raw_text) = raw_notice_content
                && matches!(
                    row.display_kind.as_deref(),
                    Some("async_delegation_complete" | "process_complete")
                )
            {
                row.notice_detail = machine_notice::notice_detail_for(raw_text);
            }
            if row.role == "tool" {
                row.history_tool = Some(id);
                row.call = key.clone();
                row.paired = paired;
                if row.created_at_ms.is_none()
                    && let Some(ms) = tool_ts_ms
                {
                    row.created_at_ms = Some(ms);
                    row.created_at = Some(ms / 1000);
                }
                if leading && row.call.is_some() && !paired {
                    page.edge.insert(id);
                }
                if preview {
                    let clen = field(msg, "content").len();
                    let diff = crate::ansi::clean_diff(field(msg, "inline_diff"));
                    let diff_len = if diff.is_empty() { 0 } else { diff.len() + 1 };
                    row.preview = Some(row.text.len().saturating_sub(clen + diff_len));
                    row.text.push_str(PREVIEW_SUFFIX);
                }
            }
            page.rows.push(row);
        }
    }
    // Older results precede the retained page in transcript order. Pair
    // each remaining call at most once, on the worker, retaining the output
    // (possibly already expanded) as well as the original widget key.
    for mut row in edge {
        if row.paired {
            continue;
        }
        let Some((name, args)) = row.call.as_ref().and_then(|k| calls.remove(k)) else {
            continue;
        };
        let Some(name) = name.as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        normalize::repair_edge_tool_row(&mut row, name, &args);
        page.repaired.push(row);
    }
    Ok(page)
}
