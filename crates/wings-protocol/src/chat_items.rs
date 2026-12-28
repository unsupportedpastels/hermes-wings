//! Pure-Rust chat-scoped Overview item extraction and visibility gates matching
//! Hermes Desktop (`519585b`) `artifact-utils.ts`, `use-chat-items.ts`,
//! `overview-pane.tsx`, `portal-agent-screen.tsx`, and `screen-portal.tsx`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::HashSet;
use url::Url;

const MAX_UNIX_SECONDS: f64 = 10_000_000_000.0;

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp"];
const FILE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "pdf", "txt", "json", "md", "csv", "xls",
    "xlsx", "doc", "docx", "ppt", "pptx", "html", "zip", "tar", "gz", "avi", "flac", "m4a", "mkv",
    "mp3", "ogg", "opus", "wav", "webm", "mp4", "mov",
];
const CREATION_CUES: &str = "create created creates creating wrote written save saved saves \
    saving generate generated generates generating export exported exports exporting render \
    rendered renders rendering produce produced produces producing";
const PRODUCER_TOOLS: &str =
    "create creation download export generate generation render save speech tts write";
const STRONG_KEYS: &str = "artifact_file artifact_image artifact_path artifact_url file_created \
    file_modified file_written files_created files_modified files_written generated_file \
    generated_image generated_path generated_url media_tag output_file output_path output_url \
    result_file result_path result_url saved_to screenshot_path";
const PRODUCER_KEYS: &str = "artifact artifacts attachment attachments attachment_file \
    attachment_image attachment_path attachment_url download downloads download_file \
    download_image download_path download_url audio audio_file audio_path audio_url image \
    image_file image_path image_url video video_file video_path video_url file_path local_path \
    media media_file media_path media_url path";

fn has_word(list: &str, needle: &str) -> bool {
    list.split(' ').any(|w| needle.eq_ignore_ascii_case(w))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactKind {
    Image,
    File,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatItem {
    pub id: String,
    pub kind: ArtifactKind,
    pub value: String,
    pub href: String,
    pub label: String,
    pub badge: String,
    pub session_id: String,
    pub timestamp_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatItemsSummary {
    pub items: Vec<ChatItem>,
    pub file_count: usize,
    pub web_count: usize,
}

impl ChatItemsSummary {
    pub fn total(&self) -> usize {
        self.items.len()
    }
    pub fn item_kinds_len(&self) -> usize {
        usize::from(self.file_count > 0) + usize::from(self.web_count > 0)
    }
    /// Filter pills render only when `item_kinds_len > 1` (`overview-pane.tsx:599`).
    pub fn show_filter_pills(&self) -> bool {
        self.item_kinds_len() > 1
    }
}

/// Full portal screen tone union (`plugins/hermes-bots/screen-portal.tsx:46`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenTone {
    Live,
    Human,
    Other,
    Off,
    Missing,
    Unsupported,
    Unavailable,
    Unknown,
}

impl From<crate::core::ScreenTone> for ScreenTone {
    fn from(tone: crate::core::ScreenTone) -> Self {
        match tone {
            crate::core::ScreenTone::Live => Self::Live,
            crate::core::ScreenTone::Human => Self::Human,
            crate::core::ScreenTone::Other => Self::Other,
        }
    }
}

impl ScreenTone {
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Live | Self::Human | Self::Other)
    }
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Live => "Watching",
            Self::Human => "You are in control",
            Self::Other => "Someone else is in control",
            Self::Off => "Screen is off",
            Self::Missing => "Screen not installed",
            Self::Unsupported => "Screen unsupported",
            Self::Unavailable => "Screen unavailable",
            Self::Unknown => "Connecting…",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayLease {
    pub holder: String,
    pub viewer_id: Option<String>,
    pub viewer_hash: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayStatus {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub lease: Option<DisplayLease>,
}

/// Map `display.status` + optional lease into `ScreenTone` (`screen-portal.tsx:49-80`).
pub fn portal_tone(
    status: Option<&DisplayStatus>,
    lease_override: Option<&DisplayLease>,
    viewer_id: Option<&str>,
    unavailable: bool,
) -> ScreenTone {
    if unavailable {
        return ScreenTone::Unavailable;
    }
    let Some(status) = status else {
        return ScreenTone::Unknown;
    };
    if !status.supported {
        return ScreenTone::Unsupported;
    }
    if !status.installed {
        return ScreenTone::Missing;
    }
    if !status.running {
        return ScreenTone::Off;
    }
    if let Some(lease) = lease_override.or(status.lease.as_ref())
        && lease.holder == "human"
    {
        let owned = viewer_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .is_some_and(|v| lease.viewer_id.as_deref() == Some(v));
        return if owned {
            ScreenTone::Human
        } else {
            ScreenTone::Other
        };
    }
    ScreenTone::Live
}

/// Overview Screen section visibility gate (`portal-agent-screen.tsx:255,267`).
pub fn overview_screen_visible(bot_mode_loaded: bool, screen_tone: Option<ScreenTone>) -> bool {
    bot_mode_loaded
        && !matches!(
            screen_tone,
            None | Some(ScreenTone::Unknown | ScreenTone::Unsupported | ScreenTone::Unavailable)
        )
}

/// Overview `+` New Routine button visibility gate (`overview-pane.tsx:396-402,481`).
pub fn overview_show_add_routine(
    owner_conn_id: Option<&str>,
    active_conn_id: Option<&str>,
    show_failure: bool,
) -> bool {
    if show_failure {
        return false;
    }
    let active = active_conn_id.map(str::trim).filter(|s| !s.is_empty());
    let owner = owner_conn_id.map(str::trim).filter(|s| !s.is_empty());
    owner.or(active) == active
}

fn is_windows_path(v: &str) -> bool {
    let b = v.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || v.starts_with("\\\\")
}

fn is_artifact_file_path(v: &str) -> bool {
    v.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
        || v.starts_with('/')
        || matches!(v.get(..2), Some("~/" | "~\\" | "./" | ".\\"))
        || matches!(v.get(..3), Some("../" | "..\\"))
        || is_windows_path(v)
}

fn has_http_scheme(v: &str) -> bool {
    v.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || v.get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn extract_extension(v: &str) -> Option<String> {
    let clean = v.split(['?', '#']).next().unwrap_or(v);
    let last = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    let (_, ext) = last.rsplit_once('.')?;
    let valid = (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    valid.then(|| ext.to_ascii_lowercase())
}

fn is_python_package_download(v: &str) -> bool {
    let is_http = has_http_scheme(v);
    let is_file = v
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"));
    let path = if is_http || is_file {
        Url::parse(v)
            .map(|u| u.path().to_ascii_lowercase())
            .unwrap_or_else(|_| v.replace('\\', "/").to_ascii_lowercase())
    } else {
        v.replace('\\', "/").to_ascii_lowercase()
    };
    if path.contains("/.cache/pip/")
        || path.contains("/library/caches/pip/")
        || path.contains("/appdata/local/pip/cache/")
        || path.ends_with(".whl")
        || path.ends_with(".whl.metadata")
    {
        return true;
    }
    let s = path.strip_suffix(".metadata").unwrap_or(&path);
    is_http
        && path.contains("/packages/")
        && (s.ends_with(".tar.gz")
            || s.ends_with(".tar.bz2")
            || s.ends_with(".zip")
            || s.ends_with(".egg"))
}

fn looks_like_artifact(v: &str, explicit: bool) -> bool {
    if !explicit && is_python_package_download(v) {
        return false;
    }
    if has_http_scheme(v) || v.starts_with("data:image/") {
        return true;
    }
    is_artifact_file_path(v)
        && (explicit || extract_extension(v).is_some_and(|e| FILE_EXTS.contains(&e.as_str())))
}

fn normalize_value(raw: &str) -> String {
    let mut s = raw.trim();
    for _ in 0..3 {
        let b = s.as_bytes();
        if b.len() >= 2 && b[0] == b[b.len() - 1] && matches!(b[0], b'"' | b'\'' | b'`') {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    s.trim_end_matches(['`', '*'])
        .trim_end_matches([')', ',', '.', ';'])
        .to_owned()
}

fn decode_media_href(v: &str) -> String {
    let Some(enc) = v.strip_prefix("#media:") else {
        return v.to_owned();
    };
    let hex = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let (bytes, mut out, mut i) = (enc.as_bytes(), Vec::with_capacity(enc.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| enc.to_owned())
}

fn artifact_kind(v: &str) -> ArtifactKind {
    if v.starts_with("data:image/")
        || extract_extension(v).is_some_and(|e| IMAGE_EXTS.contains(&e.as_str()))
    {
        ArtifactKind::Image
    } else if is_artifact_file_path(v) {
        ArtifactKind::File
    } else {
        ArtifactKind::Link
    }
}

fn artifact_label(v: &str) -> String {
    if let Ok(url) = Url::parse(v)
        && let Some(item) = url.path().split('/').rfind(|s| !s.is_empty())
    {
        return item.to_owned();
    }
    v.split(['/', '\\'])
        .rfind(|s| !s.is_empty())
        .unwrap_or(v)
        .to_owned()
}

fn item_badge(kind: ArtifactKind, v: &str) -> String {
    if kind == ArtifactKind::Link {
        return "LINK".to_owned();
    }
    if let Some(ext) = extract_extension(v).filter(|e| e.len() <= 5) {
        return ext.to_ascii_uppercase();
    }
    if kind == ArtifactKind::Image {
        "IMAGE"
    } else {
        "FILE"
    }
    .to_owned()
}

fn artifact_identity(v: &str) -> String {
    let raw = if v
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        Url::parse(v)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or_else(|| v.to_owned())
    } else {
        v.to_owned()
    };
    let win = is_windows_path(&raw);
    if !win && !raw.starts_with('/') {
        return raw;
    }
    let norm = if win {
        raw.replace('\\', "/")
    } else {
        raw.clone()
    };
    let mut iter = norm.split('/');
    let root = iter.next().unwrap_or("");
    let mut parts = Vec::new();
    for p in iter {
        if p == ".." {
            parts.pop();
        } else if !p.is_empty() && p != "." {
            parts.push(p);
        }
    }
    let unc = if raw.starts_with("\\\\") { "/" } else { "" };
    let resolved = format!("{unc}{root}/{}", parts.join("/"));
    if win {
        resolved.to_ascii_lowercase()
    } else {
        resolved
    }
}

#[derive(Default)]
struct LineCue {
    pos: usize,
    found: bool,
}

impl LineCue {
    // Callers only query at ASCII-alphanumeric word boundaries (`[` or after delimiter).
    fn has_cue(&mut self, text: &str, index: usize) -> bool {
        if index < self.pos {
            (self.pos, self.found) = (0, false);
        }
        let start = if let Some(nl) = text[self.pos..index].rfind('\n') {
            self.found = false;
            self.pos + nl + 1
        } else {
            self.pos
        };
        if !self.found {
            self.found = text[start..index]
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| has_word(CREATION_CUES, w));
        }
        self.pos = index;
        self.found
    }
}

fn collect_media_tags(text: &str, push: &mut dyn FnMut(&str, bool)) {
    for line in text.lines() {
        if let Some(after) = line.trim_start().strip_prefix("MEDIA:") {
            let t = after.trim_start();
            let raw = t
                .strip_prefix('"')
                .map(|q| q.split('"').next().unwrap_or(""))
                .or_else(|| {
                    t.strip_prefix('\'')
                        .map(|q| q.split('\'').next().unwrap_or(""))
                })
                .unwrap_or_else(|| t.split_whitespace().next().unwrap_or(""));
            let cleaned = raw.trim_end_matches(['`', '"', '\'', '*', '_']);
            if !cleaned.is_empty() && (is_artifact_file_path(cleaned) || has_http_scheme(cleaned)) {
                push(cleaned, true);
            }
        }
    }
}

fn collect_markdown_refs(text: &str, produced: bool, push: &mut dyn FnMut(&str, bool)) {
    let b = text.as_bytes();
    let mut cue = LineCue::default();
    let mut no_close_paren_until = 0usize;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'[' {
            i += 1;
            continue;
        }
        let Some(rel) = text[i + 1..].find(']') else {
            break;
        };
        let close = i + 1 + rel;
        if b.get(close + 1) == Some(&b'(') && close + 2 > no_close_paren_until {
            let mut end = close + 2;
            while end < b.len() && !b[end].is_ascii_whitespace() && b[end] != b')' {
                end += 1;
            }
            if b.get(end) == Some(&b')') {
                let href = &text[close + 2..end];
                let decoded = decode_media_href(href);
                if i > 0 && b[i - 1] == b'!' {
                    push(&decoded, false);
                } else if close > i + 1 {
                    let delivered = decoded != href || has_http_scheme(&decoded);
                    if looks_like_artifact(&decoded, false)
                        && (delivered || produced || cue.has_cue(text, i))
                    {
                        push(&decoded, false);
                    }
                }
                i = end + 1;
                continue;
            }
            no_close_paren_until = end;
        }
        i = close + 1;
    }
}

fn collect_artifacts_from_text(text: &str, produced: bool, push: &mut dyn FnMut(&str, bool)) {
    collect_media_tags(text, push);
    collect_markdown_refs(text, produced, push);
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"https://") || b[i..].starts_with(b"http://") {
            let mut end = i + 7;
            while end < b.len()
                && !b[end].is_ascii_whitespace()
                && !matches!(b[end], b'<' | b'>' | b'"' | b'\'' | b')' | b'`')
            {
                end += 1;
            }
            if looks_like_artifact(&text[i..end], false) {
                push(&text[i..end], false);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    let mut cue = LineCue::default();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0
            || b[i - 1].is_ascii_whitespace()
            || matches!(b[i - 1], b'(' | b'"' | b'\'' | b'`');
        if boundary && b[i].is_ascii() && is_artifact_file_path(&text[i..]) {
            let s = &text[i..];
            if !s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
                let mut end = i;
                while end < b.len()
                    && !b[end].is_ascii_whitespace()
                    && !matches!(b[end], b'"' | b'\'' | b'`' | b'<' | b'>')
                {
                    end += 1;
                }
                if produced || cue.has_cue(text, i) {
                    push(&text[i..end], false);
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn collect_json_strings(v: &Value, path: &mut Vec<String>, f: &mut dyn FnMut(&str, &[String])) {
    match v {
        Value::String(s) => f(s, path),
        Value::Array(arr) => arr.iter().for_each(|x| collect_json_strings(x, path, f)),
        Value::Object(map) => {
            for (k, val) in map {
                let numeric = k.bytes().all(|b| b.is_ascii_digit());
                if !numeric {
                    path.push(k.clone());
                }
                collect_json_strings(val, path, f);
                if !numeric {
                    path.pop();
                }
            }
        }
        _ => {}
    }
}

fn message_text(msg: &Value) -> &str {
    ["content", "text", "context"]
        .into_iter()
        .filter_map(|k| msg.get(k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
}

fn untrusted_tool_payload(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("<untrusted_tool_result")?;
    let next = rest.as_bytes().first().copied()?;
    if !next.is_ascii_whitespace() && next != b'>' {
        return None;
    }
    let open_end = rest.find('>')? + 1;
    let close = trimmed.rfind("</untrusted_tool_result>")?;
    let body_start = "<untrusted_tool_result".len() + open_end;
    if close <= body_start {
        return None;
    }
    let wrapped = trimmed[body_start..close].trim();
    let inner = wrapped
        .find("\n\n")
        .map_or(wrapped, |idx| &wrapped[idx + 2..]);
    let inner = inner.trim();
    (!inner.is_empty()).then_some(inner)
}

fn collect_from_message(msg: &Value, push: &mut dyn FnMut(&str, bool)) {
    let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
    let text = message_text(msg);
    if role == "assistant" {
        if !text.is_empty() {
            collect_artifacts_from_text(text, false, push);
        }
        return;
    }
    if role != "tool" {
        return;
    }
    let name = msg
        .get("tool_name")
        .or_else(|| msg.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let producer =
        name.starts_with("bfl_flux3_") || name.split('_').any(|t| has_word(PRODUCER_TOOLS, t));
    let terminal = name == "terminal";
    let mut payloads = Vec::new();
    for candidate in [Some(text), untrusted_tool_payload(text)]
        .into_iter()
        .flatten()
    {
        if !candidate.trim().is_empty()
            && let Ok(parsed) = serde_json::from_str::<Value>(candidate)
        {
            payloads.push(parsed);
        }
    }
    if !text.is_empty() && (producer || (terminal && payloads.is_empty())) {
        collect_artifacts_from_text(text, producer, push);
    }
    if name == "browser_vision" {
        for line in text.lines() {
            if let Some(idx) = line.to_ascii_lowercase().find("screenshot path:") {
                let p = line[idx + 16..].trim();
                if !p.is_empty() {
                    push(p, false);
                }
            }
        }
    }
    if let Some(c) = msg.get("content").filter(|c| c.is_object() || c.is_array()) {
        if c.get("_multimodal").and_then(Value::as_bool) == Some(true) {
            if let Some(meta) = c.get("meta") {
                payloads.push(meta.clone());
            }
        } else {
            payloads.push(c.clone());
        }
    }
    for payload in &payloads {
        let mut path = Vec::new();
        collect_json_strings(payload, &mut path, &mut |val, segs| {
            let lower: Vec<_> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
            let shell = terminal
                && lower
                    .iter()
                    .any(|s| matches!(s.as_str(), "output" | "stdout" | "path"));
            let explicit_key = lower
                .iter()
                .any(|s| has_word(STRONG_KEYS, s) || (producer && has_word(PRODUCER_KEYS, s)));
            if !shell && !explicit_key {
                return;
            }
            if shell {
                let single = normalize_value(val);
                if lower.last().map(String::as_str) == Some("path")
                    && is_artifact_file_path(&single)
                {
                    push(&single, false);
                } else if !val.is_empty() {
                    collect_artifacts_from_text(val, false, push);
                }
            } else {
                collect_media_tags(val, push);
                let norm = normalize_value(&decode_media_href(val));
                if !norm.is_empty() && looks_like_artifact(&norm, false) {
                    push(&norm, false);
                }
            }
        });
    }
}

/// Extract deduplicated chat-scoped file/image and web link items from one chat's messages,
/// partitioned files-before-links and stably sorted newest-first (`28e866ada7`
/// `artifact-utils.ts:574-611`, `item-index-snapshot.ts:267-269`, `use-chat-items.ts:64-65`,
/// `overview-pane.tsx:507-522`).
pub fn extract_chat_items(session_id: &str, messages: &[Value]) -> ChatItemsSummary {
    let mut out = ChatItemsSummary::default();
    extend_chat_items(&mut out, session_id, messages);
    out
}

/// Adds what the chat's next `messages` hold to `summary`, as if all had been read at once.
pub fn extend_chat_items(summary: &mut ChatItemsSummary, session_id: &str, messages: &[Value]) {
    let ChatItemsSummary {
        items,
        file_count,
        web_count,
    } = summary;
    let mut seen: HashSet<String> = items.iter().map(|item| item.id.clone()).collect();
    let before = items.len();
    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        if role != "assistant" && role != "tool" {
            continue;
        }
        let ts = msg
            .get("timestamp")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0, |v| {
                (if v < MAX_UNIX_SECONDS { v * 1000.0 } else { v }) as i64
            });
        collect_from_message(msg, &mut |cand, explicit| {
            let value = normalize_value(&decode_media_href(cand));
            if value.is_empty() || !looks_like_artifact(&value, explicit) {
                return;
            }
            let id = format!("{session_id}:{}", artifact_identity(&value));
            if !seen.insert(id.clone()) {
                return;
            }
            let kind = artifact_kind(&value);
            if kind == ArtifactKind::Link {
                *web_count += 1;
            } else {
                *file_count += 1;
            }
            items.push(ChatItem {
                id,
                kind,
                label: artifact_label(&value),
                badge: item_badge(kind, &value),
                href: value.clone(),
                value,
                session_id: session_id.to_owned(),
                timestamp_ms: ts,
            });
        });
    }
    if items.len() > before {
        items.sort_by_key(|item| (item.kind == ArtifactKind::Link, Reverse(item.timestamp_ms)));
    }
}

#[cfg(test)]
#[path = "chat_items_tests.rs"]
mod tests;
