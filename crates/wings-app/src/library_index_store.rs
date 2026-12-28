//! Persisted data model, `v: 2` snapshot wire projection, and `SavedChats` reuse for the native
//! Library item indexer. Keeps only extracted artifact records and resume cursors (never raw
//! transcripts), strictly matching Hermes Desktop `584faaea`'s `item-index-snapshot.ts` schema
//! and limits (`MAX_INDEXED_CHATS = 60`, `MAX_ITEMS_PER_CHAT = 400`,
//! `MAX_STORED_VALUE_CHARS = 2048`, `MAX_SNAPSHOT_CHARS = 1_000_000`, `REMOVAL_MEMORY_MS = 24h`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use wings_protocol::api::Connection;
use wings_protocol::chat_items::{ArtifactKind, ChatItem, extract_chat_items};
use wings_protocol::core::load_saved_chat_body;

pub(super) const ITEM_INDEX_VERSION: u64 = 2;
pub(super) const DISK_VERSION: u64 = 1;
pub(super) const MAX_INDEXED_CHATS: usize = 60;
pub(super) const MAX_ITEMS_PER_CHAT: usize = 400;
pub(super) const MAX_STORED_VALUE_CHARS: usize = 2048;
pub(super) const MAX_SNAPSHOT_CHARS: usize = 1_000_000;
pub(super) const REMOVAL_MEMORY_MS: i64 = 24 * 60 * 60 * 1000;
pub(super) const LIBRARY_SLOT: &str = "default";
const MAX_UNIX_SECONDS: f64 = 10_000_000_000.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoredItem {
    pub(super) id: String,
    pub(super) kind: &'static str,
    pub(super) value: String,
    pub(super) href: String,
    pub(super) label: String,
    pub(super) timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WalkCheckpoint {
    pub(super) source_marker: String,
    pub(super) next_offset: u64,
    pub(super) last_row_id: i64,
    pub(super) items: Vec<StoredItem>,
}

#[derive(Clone, Debug)]
pub(super) struct ChatEntry {
    pub(super) session_id: String,
    pub(super) profile: String,
    /// Present only when the session list row itself stamped `connection_id`.
    pub(super) row_connection_id: Option<String>,
    pub(super) title: String,
    pub(super) last_active_ms: i64,
    pub(super) marker: Option<String>,
    pub(super) indexed_count: Option<u64>,
    pub(super) last_row_id: Option<i64>,
    pub(super) updated_at: i64,
    pub(super) items: Vec<StoredItem>,
    pub(super) checkpoint: Option<WalkCheckpoint>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct IndexData {
    pub(super) checked_at: Option<i64>,
    /// Keyed by `internal_key(row_connection_id, profile, session_id)`.
    pub(super) chats: HashMap<String, ChatEntry>,
    pub(super) removed: HashMap<String, i64>,
}

#[derive(Clone, Debug)]
pub(super) struct SessionRow {
    pub(super) id: String,
    pub(super) profile: String,
    pub(super) row_connection_id: Option<String>,
    pub(super) title: String,
    pub(super) last_active_ms: i64,
    pub(super) message_count: u64,
    pub(super) marker: String,
    pub(super) fallback_ts_ms: i64,
}

impl SessionRow {
    pub(super) fn parse(raw: &Value, now: i64) -> Option<Self> {
        let obj = raw.as_object()?;
        let id = obj.get("id")?.as_str()?.trim();
        if id.is_empty() {
            return None;
        }
        let profile = obj
            .get("profile")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_owned();
        let row_connection_id = obj
            .get("connection_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let title = session_title(obj);
        let last_active_ms = obj
            .get("last_active")
            .and_then(normalize_timestamp)
            .unwrap_or(0);
        let started_ms = obj.get("started_at").and_then(normalize_timestamp);
        let message_count = obj
            .get("message_count")
            .and_then(Value::as_u64)
            .or_else(|| {
                obj.get("message_count")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v as u64)
            })
            .unwrap_or(0);
        let marker = session_marker(obj);
        let fallback_ts_ms = if last_active_ms > 0 {
            last_active_ms
        } else {
            started_ms.unwrap_or(now)
        };
        Some(Self {
            id: id.to_owned(),
            profile,
            row_connection_id,
            title,
            last_active_ms,
            message_count,
            marker,
            fallback_ts_ms,
        })
    }

    pub(super) fn key(&self) -> String {
        internal_key(self.row_connection_id.as_deref(), &self.profile, &self.id)
    }
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(super) fn internal_key(row_conn: Option<&str>, profile: &str, sid: &str) -> String {
    let p = if profile.is_empty() {
        "default"
    } else {
        profile
    };
    format!("{}\0{p}\0{sid}", row_conn.unwrap_or(""))
}

fn wire_key(internal: &str, owner: &str) -> String {
    let mut parts = internal.splitn(3, '\0');
    let conn = parts.next().unwrap_or("");
    let profile = parts.next().unwrap_or("default");
    let sid = parts.next().unwrap_or("");
    let effective = if conn.is_empty() { owner } else { conn };
    format!("{effective}\0{profile}\0{sid}")
}

fn format_js_number(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return "0".to_owned();
    };
    if let Some(u) = v.as_u64() {
        return u.to_string();
    }
    if let Some(i) = v.as_i64() {
        return i.to_string();
    }
    if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
        if f.fract() == 0.0 && f.abs() < 1e15 {
            return (f as i64).to_string();
        }
        return f.to_string();
    }
    "0".to_owned()
}

pub(super) fn session_marker(obj: &Map<String, Value>) -> String {
    format!(
        "{}:{}",
        format_js_number(obj.get("last_active")),
        format_js_number(obj.get("message_count"))
    )
}

fn session_title(obj: &Map<String, Value>) -> String {
    obj.get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("preview")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("Untitled session")
        .to_owned()
}

fn normalize_timestamp(val: &Value) -> Option<i64> {
    let f = val.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    Some((if f < MAX_UNIX_SECONDS { f * 1000.0 } else { f }) as i64)
}

fn kind_str(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::Image => "image",
        ArtifactKind::File => "file",
        ArtifactKind::Link => "link",
    }
}

fn parse_kind(raw: &str) -> Option<&'static str> {
    match raw {
        "image" => Some("image"),
        "file" => Some("file"),
        "link" => Some("link"),
        _ => None,
    }
}

fn escape_file_url_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for b in path.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b'#' => out.push_str("%23"),
            b'?' => out.push_str("%3F"),
            _ => out.push(b as char),
        }
    }
    out
}

pub(super) fn artifact_href_for(value: &str) -> String {
    if value.starts_with("http://")
        || value.starts_with("https://")
        || value.starts_with("data:")
        || value.starts_with("file://")
    {
        return value.to_owned();
    }
    if value.starts_with('/') {
        return format!("file://{}", escape_file_url_path(value));
    }
    let b = value.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        let norm = value.replace('\\', "/");
        return format!("file:///{}", escape_file_url_path(&norm));
    }
    if let Some(rest) = value.strip_prefix("\\\\") {
        let norm = rest.replace('\\', "/");
        return format!("file://{}", escape_file_url_path(&norm));
    }
    value.to_owned()
}

pub(super) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub(super) fn from_chat_items(items: Vec<ChatItem>, fallback_ts_ms: i64) -> Vec<StoredItem> {
    items
        .into_iter()
        .map(|item| StoredItem {
            href: artifact_href_for(&item.value),
            id: item.id,
            kind: kind_str(item.kind),
            label: item.label,
            value: item.value,
            timestamp: if item.timestamp_ms > 0 {
                item.timestamp_ms
            } else {
                fallback_ts_ms
            },
        })
        .collect()
}

pub(super) fn cap_items(mut items: Vec<StoredItem>) -> Vec<StoredItem> {
    let mut seen = HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert(item.id.clone()));
    items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
    items.truncate(MAX_ITEMS_PER_CHAT);
    items
}

pub(super) fn merge_items(base: &[StoredItem], added: Vec<StoredItem>) -> Vec<StoredItem> {
    if added.is_empty() {
        return base.to_vec();
    }
    let mut seen: HashSet<String> = base.iter().map(|i| i.id.clone()).collect();
    let mut out = base.to_vec();
    let mut changed = false;
    for item in added {
        if seen.insert(item.id.clone()) {
            out.push(item);
            changed = true;
        }
    }
    if changed { cap_items(out) } else { out }
}

pub(super) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn encode_items_json(items: &[StoredItem], drop_oversize: bool) -> (Vec<Value>, bool) {
    let mut out = Vec::with_capacity(items.len());
    let mut lossless = true;
    for item in items {
        if drop_oversize && utf16_len(&item.value) > MAX_STORED_VALUE_CHARS {
            lossless = false;
            continue;
        }
        out.push(json!({
            "h": item.href,
            "k": item.kind,
            "l": item.label,
            "t": item.timestamp,
            "v": item.value,
        }));
    }
    (out, lossless)
}

fn decode_items_json(raw: Option<&Value>, session_id: &str) -> Vec<StoredItem> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(o) = entry.as_object() else {
            continue;
        };
        let (Some(v), Some(h), Some(l), Some(k), Some(t)) = (
            o.get("v").and_then(Value::as_str).filter(|s| !s.is_empty()),
            o.get("h").and_then(Value::as_str),
            o.get("l").and_then(Value::as_str),
            o.get("k").and_then(Value::as_str).and_then(parse_kind),
            o.get("t").and_then(Value::as_i64),
        ) else {
            continue;
        };
        let id = o
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("{session_id}:{v}"), str::to_owned);
        out.push(StoredItem {
            id,
            kind: k,
            value: v.to_owned(),
            href: h.to_owned(),
            label: l.to_owned(),
            timestamp: t,
        });
    }
    out
}

impl IndexData {
    pub(super) fn prune_removed(&mut self, now: i64) {
        self.removed.retain(|_, at| now - *at < REMOVAL_MEMORY_MS);
    }

    pub(super) fn encode_wire_snapshot(&self, owner: &str) -> Value {
        let mut sorted: Vec<&ChatEntry> = self.chats.values().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.last_active_ms));
        sorted.truncate(MAX_INDEXED_CHATS);

        let mut encoded_chats: Vec<Value> = sorted
            .into_iter()
            .map(|chat| {
                let (items, _) = encode_items_json(&chat.items, true);
                let conn = chat.row_connection_id.as_deref().unwrap_or(owner);
                let mut m = Map::new();
                m.insert("a".into(), json!(chat.last_active_ms));
                m.insert("c".into(), json!(conn));
                m.insert("i".into(), Value::Array(items));
                // Keep marker in the active wire snapshot so item-index.ts does not fall back to
                // a slow 100-message re-walk for a chat the host already finished indexing.
                m.insert(
                    "m".into(),
                    chat.marker.as_deref().map_or(Value::Null, Into::into),
                );
                if let Some(n) = chat.indexed_count {
                    m.insert("n".into(), json!(n));
                }
                m.insert("p".into(), json!(chat.profile));
                if let Some(r) = chat.last_row_id {
                    m.insert("r".into(), json!(r));
                }
                m.insert("s".into(), json!(chat.session_id));
                m.insert("ti".into(), json!(chat.title));
                m.insert("u".into(), json!(chat.updated_at));
                Value::Object(m)
            })
            .collect();

        let mut removed = Map::new();
        for (k, at) in &self.removed {
            removed.insert(wire_key(k, owner), json!(at));
        }
        let build = |chats: &[Value]| {
            json!({
                "v": ITEM_INDEX_VERSION,
                "checkedAt": self.checked_at,
                "removed": removed,
                "chats": chats,
            })
        };
        let mut snap = build(&encoded_chats);
        while encoded_chats.len() > 1 && utf16_len(&snap.to_string()) > MAX_SNAPSHOT_CHARS {
            let next_len = (encoded_chats.len() * 3 / 4).max(1);
            encoded_chats.truncate(next_len);
            snap = build(&encoded_chats);
        }
        snap
    }

    pub(super) fn to_disk_bytes(&self) -> Vec<u8> {
        let mut sorted: Vec<&ChatEntry> = self.chats.values().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.last_active_ms));
        sorted.truncate(MAX_INDEXED_CHATS);

        let mut chats: Vec<Value> = sorted
            .into_iter()
            .map(|chat| {
                let (items, lossless) = encode_items_json(&chat.items, true);
                let mut m = Map::new();
                m.insert("a".into(), json!(chat.last_active_ms));
                if let Some(c) = &chat.row_connection_id {
                    m.insert("c".into(), json!(c));
                }
                m.insert("i".into(), Value::Array(items));
                m.insert(
                    "m".into(),
                    if lossless {
                        chat.marker.as_deref().map_or(Value::Null, Into::into)
                    } else {
                        Value::Null
                    },
                );
                if lossless && let Some(n) = chat.indexed_count {
                    m.insert("n".into(), json!(n));
                }
                m.insert("p".into(), json!(chat.profile));
                if lossless && let Some(r) = chat.last_row_id {
                    m.insert("r".into(), json!(r));
                }
                m.insert("s".into(), json!(chat.session_id));
                m.insert("ti".into(), json!(chat.title));
                m.insert("u".into(), json!(chat.updated_at));
                if let Some(cp) = &chat.checkpoint {
                    let (cp_items, _) = encode_items_json(&cp.items, true);
                    m.insert(
                        "w".into(),
                        json!({
                            "m": cp.source_marker,
                            "n": cp.next_offset,
                            "r": cp.last_row_id,
                            "i": cp_items,
                        }),
                    );
                }
                Value::Object(m)
            })
            .collect();

        let build = |list: &[Value]| {
            json!({
                "v": DISK_VERSION,
                "checkedAt": self.checked_at,
                "removed": self.removed,
                "chats": list,
            })
            .to_string()
        };
        let mut text = build(&chats);
        while chats.len() > 1 && text.len() > MAX_SNAPSHOT_CHARS {
            chats.truncate((chats.len() * 3 / 4).max(1));
            text = build(&chats);
        }
        text.into_bytes()
    }

    pub(super) fn from_disk_bytes(bytes: &[u8]) -> Option<Self> {
        let parsed: Value = serde_json::from_slice(bytes).ok()?;
        let obj = parsed.as_object()?;
        if obj.get("v").and_then(Value::as_u64) != Some(DISK_VERSION) {
            return None;
        }
        let mut out = Self {
            checked_at: obj.get("checkedAt").and_then(Value::as_i64),
            chats: HashMap::new(),
            removed: HashMap::new(),
        };
        if let Some(rem) = obj.get("removed").and_then(Value::as_object) {
            for (k, v) in rem {
                if let Some(at) = v.as_i64() {
                    out.removed.insert(k.clone(), at);
                }
            }
        }
        let arr = obj.get("chats")?.as_array()?;
        for raw in arr.iter().take(MAX_INDEXED_CHATS) {
            let Some(c) = raw.as_object() else { continue };
            let (Some(s), Some(p), Some(ti), Some(a), Some(u)) = (
                c.get("s").and_then(Value::as_str).filter(|s| !s.is_empty()),
                c.get("p").and_then(Value::as_str),
                c.get("ti").and_then(Value::as_str),
                c.get("a").and_then(Value::as_i64),
                c.get("u").and_then(Value::as_i64),
            ) else {
                continue;
            };
            let row_connection_id = c
                .get("c")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
            let checkpoint = c.get("w").and_then(Value::as_object).and_then(|w| {
                Some(WalkCheckpoint {
                    source_marker: w.get("m")?.as_str()?.to_owned(),
                    next_offset: w.get("n")?.as_u64()?,
                    last_row_id: w.get("r")?.as_i64()?,
                    items: decode_items_json(w.get("i"), s),
                })
            });
            let key = internal_key(row_connection_id.as_deref(), p, s);
            out.chats.insert(
                key,
                ChatEntry {
                    session_id: s.to_owned(),
                    profile: if p.is_empty() {
                        "default".to_owned()
                    } else {
                        p.to_owned()
                    },
                    row_connection_id,
                    title: ti.to_owned(),
                    last_active_ms: a,
                    marker: c.get("m").and_then(Value::as_str).map(str::to_owned),
                    indexed_count: c.get("n").and_then(Value::as_u64),
                    last_row_id: c.get("r").and_then(Value::as_i64),
                    updated_at: u,
                    items: decode_items_json(c.get("i"), s),
                    checkpoint,
                },
            );
        }
        Some(out)
    }
}

pub(super) struct SavedChatSeed {
    pub(super) items: Vec<StoredItem>,
    pub(super) complete: bool,
    pub(super) indexed_count: Option<u64>,
    pub(super) last_row_id: Option<i64>,
}

/// Reuses Wings' already-saved newest page of `row` when intact. Returns `complete = true` only
/// when the saved reply proves it holds the entire chat from offset 0 (`has_more == false` and
/// row count matches `row.message_count`); otherwise returns provisional items for fast display.
pub(super) fn extract_saved_chat_items(
    conn: &Connection,
    row: &SessionRow,
    dir: Option<&Path>,
) -> Option<SavedChatSeed> {
    let mut scoped = conn.clone();
    scoped.profile = row.profile.clone();
    let body = load_saved_chat_body(&scoped, &row.id, dir)?;
    let parsed: Value = serde_json::from_slice(&body).ok()?;
    let msgs = parsed.get("messages")?.as_array()?;
    let summary = extract_chat_items(&row.id, msgs);
    let items = cap_items(from_chat_items(summary.items, row.fallback_ts_ms));
    let pag = parsed.get("pagination").and_then(Value::as_object);
    let has_more = pag.and_then(|p| p.get("has_more")).and_then(Value::as_bool);
    let offset = pag.and_then(|p| p.get("offset")).and_then(Value::as_u64);
    let last_ts_ms = msgs
        .last()
        .and_then(|m| m.get("timestamp"))
        .and_then(normalize_timestamp);
    let fresh = last_ts_ms.is_none_or(|ts| ts + 5_000 >= row.last_active_ms);
    let complete = has_more == Some(false)
        && offset == Some(0)
        && !msgs.is_empty()
        && msgs.len() as u64 == row.message_count
        && fresh;
    let last_row_id = msgs
        .last()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_i64);
    Some(SavedChatSeed {
        items,
        complete,
        indexed_count: complete.then_some(msgs.len() as u64),
        last_row_id: complete.then_some(last_row_id).flatten(),
    })
}
