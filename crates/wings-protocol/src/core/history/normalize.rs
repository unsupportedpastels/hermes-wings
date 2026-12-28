//! Assistant reasoning/commentary, metadata, and tool-call normalization for REST history rows
//! (`c78524ca` gateway wire rows and `519585b` Desktop `hydration.ts`, `parts.ts`, `tool-parts.ts`).
use super::media::{
    collapse_ws, extract_content_parts, extract_explicit_media, first_nonempty, lift_media_lines,
    write_attachments,
};
use super::*;
use std::borrow::Cow;

#[cfg(test)]
#[path = "tests_preamble.rs"]
mod preamble_tests;

const ATTACHED_CONTEXT_MARKER: &str = "--- Attached Context ---";
const CONTEXT_WARNINGS_MARKER: &str = "--- Context Warnings ---";
const TRIGGER_PREFIX: &str = "[Triggering message id: `";
const TRIGGER_SUFFIX: &str = "` — use as `message_id` for reply/react/pin via the discord tools.]";
const SKILL_INVOCATION_PREFIX: &str = "[IMPORTANT: The user has invoked the ";
const SKILL_SINGLE_MARKER: &str = "The full skill content is loaded below.]";
const SKILL_SINGLE_INSTRUCTION: &str =
    "The user has provided the following instruction alongside the skill invocation: ";
const SKILL_RUNTIME_NOTE: &str = "\n\n[Runtime note:";
const SKILL_BUNDLE_MARKER: &str = " skill bundle,";
const SKILL_BUNDLE_INSTRUCTION: &str = "\nUser instruction: ";
const SKILL_BUNDLE_BLOCK: &str = "\n\n[Loaded as part of the ";

pub(in crate::core) fn parse_display_metadata(v: &Value) -> Option<Value> {
    let mut cur = v.clone();
    for _ in 0..2 {
        if let Value::String(s) = cur {
            cur = serde_json::from_str(&s).ok()?;
        }
    }
    cur.is_object().then_some(cur)
}

pub(in crate::core) fn is_model_only(raw: &Value) -> bool {
    parse_display_metadata(&raw["display_metadata"])
        .is_some_and(|meta| meta["model_only"] == Value::Bool(true))
}

fn push_unique_prose<'a>(out: &mut Vec<&'a str>, seen: &mut HashSet<&'a str>, val: &'a Value) {
    if let Some(s) = val.as_str() {
        let prose = s.trim();
        if !prose.is_empty() && seen.insert(prose) {
            out.push(prose);
        }
    }
}

fn walk_nested_reasoning<'a>(node: &'a Value, out: &mut Vec<&'a str>, seen: &mut HashSet<&'a str>) {
    match node {
        Value::Array(arr) => arr.iter().for_each(|i| walk_nested_reasoning(i, out, seen)),
        Value::Object(map) => {
            match map.get("type").and_then(Value::as_str).unwrap_or_default() {
                "reasoning.summary" => {
                    if let Some(v) = map.get("summary") {
                        push_unique_prose(out, seen, v);
                    }
                }
                "reasoning.text" => {
                    if let Some(v) = map.get("text") {
                        push_unique_prose(out, seen, v);
                    }
                }
                _ => {
                    if let Some(v) = map.get("thinking")
                        && v.is_string()
                    {
                        push_unique_prose(out, seen, v);
                    }
                }
            }
            for (k, v) in map {
                if !matches!(k.as_str(), "signature" | "projection" | "data" | "type")
                    && (v.is_object() || v.is_array())
                {
                    walk_nested_reasoning(v, out, seen);
                }
            }
        }
        _ => {}
    }
}

fn reasoning_text_from_details(details: &Value) -> String {
    let owned;
    let blocks = if let Some(s) = details.as_str() {
        let trimmed = s.trim();
        if !trimmed.starts_with('[') && !trimmed.starts_with('{') {
            return trimmed.to_owned();
        }
        let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
            return String::new();
        };
        owned = parsed;
        &owned
    } else {
        details
    };
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    let slice: &[Value] = match blocks {
        Value::Array(arr) => arr.as_slice(),
        other => std::slice::from_ref(other),
    };
    for block in slice {
        if block.is_string() {
            push_unique_prose(&mut out, &mut seen, block);
            continue;
        }
        let Some(map) = block.as_object() else {
            continue;
        };
        for key in ["summary", "thinking", "content", "text"] {
            if let Some(v) = map.get(key)
                && v.as_str().is_some_and(|s| !s.trim().is_empty())
            {
                push_unique_prose(&mut out, &mut seen, v);
                break;
            }
        }
        walk_nested_reasoning(block, &mut out, &mut seen);
    }
    out.join("\n\n").trim().to_owned()
}

fn codex_final_reply(items_val: &Value) -> String {
    let owned;
    let items = if let Some(s) = items_val.as_str() {
        let Ok(parsed) = serde_json::from_str::<Value>(s) else {
            return String::new();
        };
        owned = parsed;
        &owned
    } else {
        items_val
    };
    let mut replies = Vec::new();
    for item in array(items) {
        if field(item, "type") != "message" || field(item, "role") != "assistant" {
            continue;
        }
        let phase = field(item, "phase").trim().to_ascii_lowercase();
        if phase == "analysis" || phase == "commentary" {
            continue;
        }
        let mut chunk = String::new();
        for part in array(&item["content"]) {
            if matches!(field(part, "type"), "output_text" | "text")
                && let Some(t) = part["text"].as_str()
            {
                chunk.push_str(t);
            }
        }
        if !chunk.is_empty() {
            replies.push(chunk);
        }
    }
    replies.concat()
}

pub(super) fn normalize_assistant_message(m: &mut Value, had_display_content: bool) -> bool {
    let (mut media, _) = extract_explicit_media(m);
    if let Some((joined, parts)) = extract_content_parts(&m["content"]) {
        for item in parts {
            media.push(item);
        }
        m["content"] = Value::String(joined);
    }
    // `display_reasoning: ""` suppresses flattened public commentary (`history_commentary.py:146`);
    // clear raw fields so `Chat::snapshot` cannot fall through to them.
    let mut suppressed_reasoning = false;
    if let Some(dr) = m.get("display_reasoning")
        && !dr.is_null()
    {
        if dr.as_str().is_none_or(|s| s.trim().is_empty()) {
            suppressed_reasoning = true;
            m["display_reasoning"] = Value::Null;
            m["reasoning"] = Value::Null;
            m["reasoning_content"] = Value::Null;
            m["reasoning_details"] = Value::Null;
        }
    } else if field(m, "reasoning").trim().is_empty()
        && field(m, "reasoning_content").trim().is_empty()
        && !m["reasoning_details"].is_null()
    {
        let extracted = reasoning_text_from_details(&m["reasoning_details"]);
        if !extracted.is_empty() {
            m["display_reasoning"] = Value::String(extracted);
        }
        m["reasoning_details"] = Value::Null;
    }
    let commentary: Vec<String> = array(&m["display_commentary"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let mut reply = m["content"].as_str().unwrap_or_default().to_owned();
    if !had_display_content && reply.is_empty() {
        reply = codex_final_reply(&m["codex_message_items"]);
        if !reply.is_empty() {
            m["content"] = Value::String(reply.clone());
        }
    }
    if !commentary.is_empty() {
        let joined = commentary.join("\n\n");
        let same = !reply.is_empty() && collapse_ws(&joined) == collapse_ws(&reply);
        if !same {
            m["content"] = Value::String(if reply.is_empty() {
                joined
            } else {
                format!("{joined}\n\n{reply}")
            });
        }
    }
    if let Some(content) = m["content"].as_str() {
        let (cleaned, lifted, changed) = lift_media_lines(content);
        if changed {
            for item in lifted {
                media.push(item);
            }
            m["content"] = Value::String(cleaned);
        }
    }
    if !media.is_empty() {
        write_attachments(m, media.into_vec());
    }
    suppressed_reasoning
}

pub(super) fn extract_tool_call(call: &Value) -> Option<(&str, Value, Value)> {
    let id = first_nonempty(&[
        call["id"].as_str(),
        call["call_id"].as_str(),
        call["tool_call_id"].as_str(),
    ]);
    if id.is_empty() {
        return None;
    }
    let f = &call["function"];
    let name_str = first_nonempty(&[
        f["name"].as_str(),
        call["name"].as_str(),
        call["tool_name"].as_str(),
        call["input"]["name"].as_str(),
    ]);
    let name = if name_str.is_empty() {
        Value::Null
    } else {
        Value::String(name_str.to_owned())
    };
    let raw_args = [
        &f["arguments"],
        &call["arguments"],
        &call["args"],
        &call["input"],
    ]
    .into_iter()
    .find(|v| !v.is_null())
    .cloned()
    .unwrap_or(Value::Null);
    let args = raw_args
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(raw_args);
    Some((id, name, args))
}

pub(super) fn normalize_tool_message(m: &mut Value) {
    if field(m, "inline_diff").is_empty()
        && let Some(meta) = parse_display_metadata(&m["display_metadata"])
        && let Some(tool_meta) = parse_display_metadata(&meta["tool_result_metadata"])
        && let Some(diff) = tool_meta["inline_diff"].as_str().filter(|s| !s.is_empty())
    {
        m["inline_diff"] = Value::String(diff.to_owned());
    }
}

pub(super) fn repair_edge_tool_row(row: &mut Row, name: &str, args: &Value) {
    let end = row.text.find('\n').unwrap_or(row.text.len());
    let header = format!("{name}\n{}", chat::pretty(args));
    if let Some(offset) = &mut row.preview {
        *offset = offset.saturating_sub(end).saturating_add(header.len());
    }
    row.text.replace_range(..end, &header);
    row.tool_name = name.to_owned();
    let call_id = row
        .call
        .as_ref()
        .map(|(_, id)| id.as_str())
        .unwrap_or_default();
    let probe = json!({"messages": [{"role": "tool", "name": name, "args": args, "tool_call_id": call_id}]});
    let parsed = Chat::snapshot(&probe)
        .rows
        .into_iter()
        .next()
        .and_then(|r| r.tool.clone());
    if let Some(fresh) = parsed {
        let meta = row.tool.get_or_insert_with(ToolData::default);
        meta.name = fresh.name;
        if meta.tool_call_id.is_empty() {
            meta.tool_call_id = fresh.tool_call_id;
        }
        macro_rules! fill_opt {
            ($field:ident) => {
                if fresh.$field.is_some() {
                    meta.$field = fresh.$field;
                }
            };
        }
        fill_opt!(command);
        fill_opt!(file_path);
        fill_opt!(search_query);
        fill_opt!(code);
        fill_opt!(url);
        fill_opt!(read_offset);
        fill_opt!(read_limit);
        fill_opt!(args_json);
        fill_opt!(delegate_args);
        meta.local_device |= fresh.local_device;
        if !fresh.context.is_empty() && meta.context.is_empty() {
            meta.context = fresh.context;
        }
        if meta.image_url.is_none() && fresh.image_url.is_some() {
            meta.image_url = fresh.image_url;
        }
        if meta.name == "delegate_task" && meta.delegate_rows.is_empty() {
            let raw_res = meta
                .result_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            meta.delegate_rows = subagents::delegate_rows_from_call(
                Some(args),
                raw_res.as_ref(),
                true,
                &meta.tool_call_id,
            );
        }
    }
    row.paired = true;
}

fn between<'a>(text: &'a str, marker: &str, end: &str, from_end: bool) -> &'a str {
    let idx = if from_end {
        text.rfind(marker)
    } else {
        text.find(marker)
    };
    let Some(idx) = idx else {
        return "";
    };
    let tail = &text[idx + marker.len()..];
    tail.find(end).map_or(tail, |stop| &tail[..stop]).trim()
}

/// Mirrors `@hermes/shared` `skill-scaffold.ts:46-69` (`skillInvocationText`).
pub(super) fn skill_invocation_text(text: &str) -> Option<String> {
    let rest = text
        .strip_prefix(SKILL_INVOCATION_PREFIX)?
        .strip_prefix('"')?;
    let close = rest.find('"')?;
    let name = rest[..close].trim();
    if name.is_empty() {
        return None;
    }
    let label = if name.starts_with('/') {
        name.to_owned()
    } else {
        format!("/{name}")
    };
    let instruction = if text.contains(SKILL_BUNDLE_MARKER) {
        between(text, SKILL_BUNDLE_INSTRUCTION, SKILL_BUNDLE_BLOCK, false)
    } else if text.contains(SKILL_SINGLE_MARKER) {
        between(text, SKILL_SINGLE_INSTRUCTION, SKILL_RUNTIME_NOTE, true)
    } else {
        ""
    };
    if instruction.is_empty() {
        Some(label)
    } else {
        Some(format!("{label} {}", collapse_ws(instruction)))
    }
}

/// Mirrors Desktop `hydration.ts:133-134, 211` (`DISCORD_TRIGGERING_NOTE_RE`, first match only).
fn strip_discord_triggering_note(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(rel) = text[search..].find(TRIGGER_PREFIX) {
        let start = search + rel;
        if start == 0 || bytes[start - 1] == b'\n' {
            let after_prefix = &text[start + TRIGGER_PREFIX.len()..];
            if let Some(tick) = after_prefix.find(['`', '\n'])
                && after_prefix.as_bytes()[tick] == b'`'
                && after_prefix[tick..].starts_with(TRIGGER_SUFFIX)
            {
                let mut end = start + TRIGGER_PREFIX.len() + tick + TRIGGER_SUFFIX.len();
                while end < bytes.len() && bytes[end] == b'\n' {
                    end += 1;
                }
                let mut out = String::with_capacity(text.len() - (end - start));
                out.push_str(&text[..start]);
                out.push_str(&text[end..]);
                return Some(out);
            }
        }
        search = start + TRIGGER_PREFIX.len();
    }
    None
}

/// Extract a skill invocation from raw persisted `content`, skipping an optional Discord note.
pub(super) fn raw_skill_invocation(raw: &str) -> Option<String> {
    match strip_discord_triggering_note(raw) {
        Some(stripped) => skill_invocation_text(&stripped),
        None => skill_invocation_text(raw),
    }
}

/// Mirrors Desktop `hydration.ts:41` (`/(?:^|\n)--- Attached Context ---\s*\n/`).
fn find_attached_context_marker(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(rel) = text[search..].find(ATTACHED_CONTEXT_MARKER) {
        let start = search + rel;
        let line_start = if start == 0 {
            0
        } else if bytes[start - 1] == b'\n' {
            start - 1
        } else {
            search = start + ATTACHED_CONTEXT_MARKER.len();
            continue;
        };
        let after = start + ATTACHED_CONTEXT_MARKER.len();
        let tail = &text[after..];
        let ws_len = tail
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(tail.len());
        if let Some(last_nl) = tail[..ws_len].rfind('\n') {
            return Some((line_start, after + last_nl + 1));
        }
        search = after;
    }
    None
}

/// Mirrors Desktop `hydration.ts:46` (`/(?:^|\n)--- Context Warnings ---[\s\S]*$/`).
fn strip_context_warnings(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(rel) = text[search..].find(CONTEXT_WARNINGS_MARKER) {
        let start = search + rel;
        if start == 0 {
            return Some("");
        }
        if bytes[start - 1] == b'\n' {
            return Some(&text[..start - 1]);
        }
        search = start + CONTEXT_WARNINGS_MARKER.len();
    }
    None
}

/// Mirrors Desktop `hydration.ts:47` (`CONTEXT_REF_RE`), deduplicated in first-seen order.
fn extract_context_refs(text: &str) -> Vec<&str> {
    const KINDS: &[&str] = &["file:", "folder:", "url:", "image:", "tool:", "terminal:"];
    let (mut out, mut seen, mut cursor) = (Vec::new(), HashSet::new(), 0);
    while let Some(rel) = text[cursor..].find('@') {
        let start = cursor + rel;
        let after_at = &text[start + 1..];
        let Some(kind) = KINDS.iter().find(|&&k| after_at.starts_with(k)) else {
            cursor = start + 1;
            continue;
        };
        let val_start = start + 1 + kind.len();
        let val = &text[val_start..];
        let val_len = match val.as_bytes().first().copied() {
            Some(q @ (b'"' | b'\'' | b'`')) => {
                let inner = &val[1..];
                match inner.find([q as char, '\n']) {
                    Some(pos) if pos > 0 && inner.as_bytes()[pos] == q => pos + 2,
                    _ => val.find(char::is_whitespace).unwrap_or(val.len()),
                }
            }
            Some(_) => val.find(char::is_whitespace).unwrap_or(val.len()),
            None => 0,
        };
        if val_len > 0 {
            let token = &text[start..val_start + val_len];
            if seen.insert(token) {
                out.push(token);
            }
            cursor = val_start + val_len;
        } else {
            cursor = val_start;
        }
    }
    out
}

/// Mirrors Desktop `hydration.ts:41-47, 133-134, 211, 216-238` for hydrated user messages.
/// Returns `Some(cleaned)` only when a wrapper matched so ordinary prose keeps raw whitespace.
pub(super) fn strip_legacy_user_preamble(text: &str) -> Option<String> {
    let (working, stripped_note) = match strip_discord_triggering_note(text) {
        Some(stripped) => (Cow::Owned(stripped), true),
        None => (Cow::Borrowed(text), false),
    };
    if let Some(invocation) = skill_invocation_text(&working) {
        return Some(invocation);
    }
    if let Some((marker_idx, payload_start)) = find_attached_context_marker(&working) {
        let head = &working[..marker_idx];
        let visible = strip_context_warnings(head).unwrap_or(head).trim();
        let attached = &working[payload_start..];
        let missing: Vec<&str> = extract_context_refs(attached)
            .into_iter()
            .filter(|r| !visible.contains(*r))
            .collect();
        let out = match (missing.is_empty(), visible.is_empty()) {
            (true, _) => visible.to_owned(),
            (false, true) => missing.join("\n"),
            (false, false) => format!("{}\n\n{visible}", missing.join("\n")),
        };
        return Some(out);
    }
    if let Some(stripped) = strip_context_warnings(&working) {
        return Some(stripped.trim().to_owned());
    }
    stripped_note.then(|| working.trim().to_owned())
}

pub(super) fn parse_unix_ms(v: &Value) -> Option<i64> {
    let raw = v
        .as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let ms = if raw > 10_000_000_000.0 {
        raw
    } else {
        raw * 1000.0
    };
    if !ms.is_finite() || ms < 1.0 || ms >= (i64::MAX as f64) {
        return None;
    }
    Some(ms as i64)
}
