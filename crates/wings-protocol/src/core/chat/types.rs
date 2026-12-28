//! Pure transcript row, tool metadata, error card, model, and question types.
use crate::core::error_surface::ErrorSurface;
use crate::core::*;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    cell::OnceCell,
    ops::{Deref, DerefMut},
};

pub(in crate::core) fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
pub(in crate::core) fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub(crate) const MAX_PRETTY_JSON_BYTES: usize = 256 * 1024;

struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl std::io::Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let rem = self.limit.saturating_sub(self.buf.len());
        if data.len() > rem {
            self.buf.extend_from_slice(&data[..rem]);
            self.truncated = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "pretty json limit",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Pretty-prints `v`, stopping once output exceeds `max_bytes` UTF-8 bytes.
/// Returns `(text, truncated)` where `text` is valid UTF-8 and at most `max_bytes`.
pub(crate) fn pretty_json_bounded(v: &Value, max_bytes: usize) -> (String, bool) {
    let mut writer = BoundedWriter {
        buf: Vec::new(),
        limit: max_bytes,
        truncated: false,
    };
    if serde_json::to_writer_pretty(&mut writer, v).is_err() && !writer.truncated {
        return (String::new(), false);
    }
    let out = match String::from_utf8(writer.buf) {
        Ok(s) => s,
        Err(err) => {
            let valid = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).unwrap_or_default()
        }
    };
    (out, writer.truncated)
}

pub(in crate::core) fn pretty(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => {
            let (mut out, truncated) = pretty_json_bounded(v, MAX_PRETTY_JSON_BYTES);
            if truncated {
                out.truncate(out.floor_char_boundary(MAX_PRETTY_JSON_BYTES - '…'.len_utf8()));
                out.push('…');
            }
            out
        }
    }
}
pub(super) fn body(v: &Value) -> String {
    body_and_media(v).0
}
fn first_nonempty<'a>(values: &[Option<&'a str>]) -> &'a str {
    values
        .iter()
        .copied()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
fn classify_media_kind(mime_or_path: &str) -> &'static str {
    let lower = mime_or_path.trim().to_ascii_lowercase();
    if lower == "image" || lower.starts_with("image/") || lower.starts_with("data:image/") {
        return "image";
    }
    if lower == "audio" || lower.starts_with("audio/") || lower.starts_with("data:audio/") {
        return "audio";
    }
    if lower == "video" || lower.starts_with("video/") || lower.starts_with("data:video/") {
        return "video";
    }
    let clean = lower.split(['?', '#']).next().unwrap_or(&lower);
    match clean.rsplit_once('.').map(|(_, e)| e).unwrap_or("") {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => "image",
        "mp3" | "wav" | "m4a" | "ogg" | "oga" | "opus" | "flac" | "aac" | "weba" | "aiff"
        | "aif" | "amr" => "audio",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" | "mpeg" | "mpg" | "3gp" | "wmv" | "flv" => {
            "video"
        }
        _ => "file",
    }
}
fn classify_item_kind(v: &Value, src: &str) -> &'static str {
    let hint = first_nonempty(&[
        v["mime"].as_str(),
        v["mime_type"].as_str(),
        v["kind"].as_str(),
    ]);
    if hint.is_empty() {
        return classify_media_kind(src);
    }
    let kind = classify_media_kind(hint);
    if kind == "file" {
        let explicit = first_nonempty(&[v["kind"].as_str()]);
        if !explicit.is_empty() {
            return classify_media_kind(explicit);
        }
    }
    kind
}
fn push_media_unique(media: &mut Vec<RowMedia>, item: RowMedia) {
    if let Some(prev) = media.iter_mut().find(|m| m.src == item.src) {
        if prev.kind == "file" && item.kind != "file" {
            prev.kind = item.kind;
        }
        if prev.alt.is_empty() && !item.alt.is_empty() {
            prev.alt = item.alt;
        }
        return;
    }
    media.push(item);
}
pub(in crate::core) fn body_and_media(v: &Value) -> (String, Vec<RowMedia>) {
    let mut media = Vec::new();
    for att in array(&v["attachments"]).iter().chain(array(&v["media"])) {
        let src = first_nonempty(&[
            att["url"].as_str(),
            att["path"].as_str(),
            att["data_url"].as_str(),
            att["src"].as_str(),
        ]);
        if !src.is_empty() {
            let kind = classify_item_kind(att, src);
            let alt = first_nonempty(&[
                att["name"].as_str(),
                att["filename"].as_str(),
                att["alt"].as_str(),
                att["metadata"]["filename"].as_str(),
            ]);
            push_media_unique(
                &mut media,
                RowMedia {
                    kind,
                    src: src.to_owned(),
                    alt: alt.to_owned(),
                },
            );
        }
    }
    if let Some(text) = v["text"].as_str() {
        return (text.into(), media);
    }
    if let Some(parts) = v["content"].as_array() {
        let mut texts = Vec::new();
        for part in parts {
            let tag = field(part, "type");
            match tag {
                "image_url" | "input_image" | "image" => {
                    let src = first_nonempty(&[
                        part["image_url"]["url"].as_str(),
                        part["image_url"].as_str(),
                        part["url"].as_str(),
                        part["data_url"].as_str(),
                        part["path"].as_str(),
                        part["src"].as_str(),
                    ]);
                    if !src.is_empty() {
                        let alt = first_nonempty(&[
                            part["alt"].as_str(),
                            part["filename"].as_str(),
                            part["name"].as_str(),
                            part["metadata"]["filename"].as_str(),
                        ]);
                        push_media_unique(
                            &mut media,
                            RowMedia {
                                kind: "image",
                                src: src.to_owned(),
                                alt: alt.to_owned(),
                            },
                        );
                    }
                }
                "audio" | "input_audio" | "video" | "file" => {
                    let src = first_nonempty(&[
                        part["url"].as_str(),
                        part["data_url"].as_str(),
                        part["path"].as_str(),
                        part["src"].as_str(),
                    ]);
                    if !src.is_empty() {
                        let alt = first_nonempty(&[
                            part["name"].as_str(),
                            part["filename"].as_str(),
                            part["alt"].as_str(),
                            part["metadata"]["filename"].as_str(),
                        ]);
                        push_media_unique(
                            &mut media,
                            RowMedia {
                                kind: match tag {
                                    "audio" | "input_audio" => "audio",
                                    "video" => "video",
                                    _ => classify_item_kind(part, src),
                                },
                                src: src.to_owned(),
                                alt: alt.to_owned(),
                            },
                        );
                    }
                }
                _ => {
                    if let Some(t) = part["text"].as_str().or_else(|| part.as_str()) {
                        texts.push(t);
                    }
                }
            }
        }
        return (texts.join("\n"), media);
    }
    (pretty(&v["content"]), media)
}
pub(super) fn generated_image_from_value(v: &Value) -> Option<String> {
    let parsed;
    let obj = if let Some(map) = v.as_object() {
        map
    } else {
        let s = v.as_str()?;
        parsed = serde_json::from_str::<Value>(s.trim()).ok()?;
        parsed.as_object()?
    };
    if obj.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    for key in ["host_image", "image"] {
        if let Some(src) = obj.get(key).and_then(Value::as_str).map(str::trim)
            && !src.is_empty()
        {
            return Some(src.to_owned());
        }
    }
    None
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Model {
    pub provider: String,
    pub model: String,
}
impl Model {
    pub fn read(v: &Value) -> Self {
        Self {
            model: field(v, "model").into(),
            provider: field(v, "provider").into(),
        }
    }
    pub fn label(&self) -> String {
        if self.model.is_empty() {
            "Profile default".to_owned()
        } else if self.provider.is_empty() {
            self.model.clone()
        } else {
            format!("{}  /  {}", self.provider, self.model)
        }
    }
}

#[derive(Clone)]
pub struct Row {
    pub(in crate::core) durable: Option<u64>,
    pub(in crate::core) preview: Option<usize>,
    pub(in crate::core) call: Option<(String, String)>,
    pub(in crate::core) paired: bool,
    /// `submission_id` / `submission_ids` binding an optimistic prompt or mid-turn
    /// correction (`session.steer` / `session.redirect`) to its stored row.
    pub(in crate::core) submission_ids: Vec<String>,
    /// The turn a machine notice opened. Two results can have the same words. Empty when an
    /// older gateway stored the notice.
    pub(in crate::core) turn_uid: String,
    /// Distinct for repeated identical messages. Never use an array offset as widget identity.
    pub key: u64,
    content: Arc<RowContent>,
    revision: OnceCell<u64>,
    pub(super) tool_id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowMedia {
    pub kind: &'static str,
    pub src: String,
    pub alt: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolData {
    pub name: String,
    pub summary: String,
    pub command: Option<String>,
    pub exit_code: Option<i64>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub inline_diff: Option<String>,
    pub file_path: Option<String>,
    pub search_query: Option<String>,
    pub search_hits: Vec<SearchHit>,
    pub detail: String,
    pub is_error: bool,
    pub is_warning: bool,
    pub duration_ms: Option<u64>,
    pub local_device: bool,
    pub clarify_qa: Vec<(String, String, bool)>,
    pub clarify_cancelled: bool,
    pub tool_call_id: String,
    pub delegate_args: Option<String>,
    pub delegate_rows: Vec<subagents::DelegateRow>,
    /// The gateway's argument preview (`context`/`preview`), which Desktop folds into args.
    pub context: String,
    pub code: Option<String>,
    pub url: Option<String>,
    pub read_offset: Option<i64>,
    pub read_limit: Option<i64>,
    pub read_lines: Option<(u64, u64)>,
    pub count_label: Option<String>,
    /// The call's raw args and result as JSON text, for Desktop's expanded body
    /// (detail text, image target, technical payload).
    pub args_json: Option<String>,
    pub result_json: Option<String>,
    /// toolImageUrl (fallback-model/index.ts:806-826).
    pub image_url: Option<String>,
    /// Row tone of the settled call, and whether an app call may have run unanswered.
    pub outcome: tool_title::ToolOutcome,
    pub outcome_unknown: bool,
    /// The turn ended before a result came back; `interrupted` when the user stopped it.
    pub unanswered: bool,
    pub interrupted: bool,
    /// When a call still running was first seen, for its clock.
    pub started_at: Option<std::time::Instant>,
    /// The reader asked for the whole output and this is it.
    pub full_output: bool,
    /// The gateway's own words for each inner call.
    pub labels: Vec<super::ToolLabel>,
    /// Underlying tool name for a single row split out of a `tool_call` label batch.
    pub inner_name: Option<String>,
}
/// A failed turn: what went wrong in Hermes's terms, and the provider's raw words for the details.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorCardData {
    pub surface: Option<ErrorSurface>,
    /// Raw error text. Shown only inside the expanded details.
    pub error: String,
    /// The chat's model and provider when it failed, for a descriptor that names neither.
    pub model: String,
    pub provider: String,
    pub failed_at_ms: Option<i64>,
    /// The refused prompt went back to the composer, so Retry sends it from there.
    pub draft_restored: bool,
}
/// Immutable while displayed. Reducer edits detach only the changed row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowContent {
    pub role: &'static str,
    pub text: String,
    pub streaming: bool,
    pub history_tool: Option<u64>,
    pub durable_id: Option<u64>,
    pub media: Vec<RowMedia>,
    pub tool_name: String,
    pub tool: Option<ToolData>,
    pub error_card: Option<ErrorCardData>,
    pub reply_to: Option<ReplyTo>,
    pub created_at: Option<i64>,
    pub created_at_ms: Option<i64>,
    pub completed_at: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    /// True when this row opens a turn whose prompt was not rendered (woken or hidden prompt).
    pub after_hidden_prompt: bool,
    /// Optional machine-notice presentation kind (for example `async_delegation_complete`).
    pub display_kind: Option<String>,
    /// Optional extracted or raw report detail retained for folded machine notices.
    pub notice_detail: Option<String>,
    /// True for an undeclared (older-gateway) plain user row matching the legacy process-notice shape.
    pub legacy_process_notice: bool,
    /// The turn was stopped here (`display_metadata.interrupted`).
    pub interrupted: bool,
    /// Compaction took the row out of the conversation: still shown, but no rewind may target it.
    pub archived: bool,
    /// Hash of the stored session that holds the row. A compressed chat has several.
    pub segment: Option<u64>,
}
impl Deref for Row {
    type Target = RowContent;
    fn deref(&self) -> &Self::Target {
        &self.content
    }
}
impl DerefMut for Row {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.revision.take();
        Arc::make_mut(&mut self.content)
    }
}
impl Row {
    #[cfg(test)]
    pub fn test(role: &'static str, text: &str) -> Self {
        Self::new(role, text.into())
    }
    pub(super) fn new(role: &'static str, text: String) -> Self {
        Self {
            key: {
                static NEXT_ROW: AtomicU64 = AtomicU64::new(1);
                NEXT_ROW.fetch_add(1, Ordering::Relaxed)
            },
            content: Arc::new(RowContent {
                role,
                text,
                ..RowContent::default()
            }),
            revision: OnceCell::new(),
            tool_id: String::new(),
            durable: None,
            preview: None,
            call: None,
            paired: false,
            submission_ids: Vec::new(),
            turn_uid: String::new(),
        }
    }
    /// Whether both rows name their turn, and not the same one.
    pub(in crate::core) fn is_other_turn(&self, other: &Row) -> bool {
        !self.turn_uid.is_empty() && !other.turn_uid.is_empty() && self.turn_uid != other.turn_uid
    }
    pub(in crate::core) fn bind_submission_id(&mut self, id: &str) {
        if !id.is_empty() && !self.submission_ids.iter().any(|s| s == id) {
            self.submission_ids.push(id.to_owned());
        }
    }
    pub(in crate::core) fn shares_submission(&self, other: &Row) -> bool {
        self.submission_ids
            .iter()
            .any(|id| other.submission_ids.iter().any(|o| o == id))
    }
    // Equal rows must still match across rebuilt snapshots and prepends.
    // Hash once after edits, not once per frame or once per token in a batch.
    pub fn revision(&self) -> u64 {
        *self.revision.get_or_init(|| {
            let mut hasher = DefaultHasher::new();
            (
                self.role,
                &self.text,
                self.streaming,
                self.after_hidden_prompt,
                &self.display_kind,
                &self.notice_detail,
                self.legacy_process_notice,
                (self.interrupted, self.archived, self.segment),
                self.error_card
                    .as_ref()
                    .map(|c| (&c.surface, &c.error, c.draft_restored)),
            )
                .hash(&mut hasher);
            hasher.finish()
        })
    }
    pub fn snapshot(&self) -> &Arc<RowContent> {
        &self.content
    }
    // The first delta after a paint must preserve the previous snapshot.
    // Size that copy for both parts instead of cloning and then reallocating.
    pub(super) fn append_stream(&mut self, delta: &str) {
        self.revision.take();
        if let Some(content) = Arc::get_mut(&mut self.content) {
            content.streaming = true;
            content.text.push_str(delta);
        } else {
            let mut text = String::with_capacity(self.text.len() + delta.len());
            text.push_str(&self.text);
            text.push_str(delta);
            self.content = Arc::new(RowContent {
                role: self.role,
                text,
                streaming: true,
                history_tool: None,
                durable_id: self.durable_id,
                media: self.media.clone(),
                tool_name: self.tool_name.clone(),
                tool: self.tool.clone(),
                error_card: self.error_card.clone(),
                reply_to: self.reply_to.clone(),
                created_at: self.created_at,
                created_at_ms: self.created_at_ms,
                completed_at: self.completed_at,
                completed_at_ms: self.completed_at_ms,
                duration_ms: self.duration_ms,
                after_hidden_prompt: self.after_hidden_prompt,
                display_kind: self.display_kind.clone(),
                notice_detail: self.notice_detail.clone(),
                legacy_process_notice: self.legacy_process_notice,
                interrupted: self.interrupted,
                archived: self.archived,
                segment: self.segment,
            });
        }
    }
    pub(super) fn apply_message_metadata(
        &mut self,
        m: &Value,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        is_user: bool,
    ) {
        self.created_at_ms = start_ms;
        self.created_at = start_ms.map(|t| t / 1000);
        self.completed_at_ms = end_ms;
        self.completed_at = end_ms.map(|t| t / 1000);
        self.duration_ms = m["duration_ms"].as_u64().or_else(|| {
            let s = start_ms?;
            let e = end_ms?;
            (e > s).then_some((e - s) as u64)
        });
        let flag = |key: &str| m[key] == true || m[key] == 1;
        self.archived = flag("archived") || (flag("compacted") && !flag("active"));
        let segment = field(m, "session_id");
        self.segment = (!segment.is_empty()).then(|| {
            let mut hasher = DefaultHasher::new();
            segment.hash(&mut hasher);
            hasher.finish()
        });
        if is_user {
            if let Some(meta) = history::normalize::parse_display_metadata(&m["display_metadata"]) {
                self.reply_to = ReplyTo::parse(&meta["reply_to"]);
                for id in array(&meta["submission_ids"])
                    .iter()
                    .chain(std::iter::once(&meta["submission_id"]))
                    .filter_map(Value::as_str)
                {
                    self.bind_submission_id(id);
                }
            } else {
                self.reply_to = None;
            }
        }
    }
    pub fn into_text(self) -> String {
        Arc::unwrap_or_clone(self.content).text
    }
}

pub struct Question {
    pub id: Value,
    pub generation: Option<u64>,
    pub approval: bool,
    pub data: Value,
    pub answer: String,
    pub answers: Value,
    pub waiting: bool,
}
impl Question {
    pub fn allows(&self, choice: &str) -> bool {
        if !self.approval {
            return false;
        }
        if choice == "deny" {
            return true;
        }
        if !array(&self.data["choices"]).iter().any(|x| x == choice) {
            return false;
        }
        let Some(subject) = super::super::approval::subject(&self.data) else {
            return false;
        };
        if subject.trim().is_empty() && self.data["edit"].as_object().is_none_or(|v| v.is_empty()) {
            return false;
        }
        match choice {
            "once" => true,
            "session" => {
                self.data["allow_session"] != false
                    && self.data["smart_denied"] != true
                    && self.data["edit"].is_null()
            }
            "always" => {
                self.data["allow_permanent"] != false
                    && self.data["smart_denied"] != true
                    && self.data["edit"].is_null()
            }
            _ => false,
        }
    }
}

/// Metadata linking a branched chat back to its parent conversation.
#[derive(Clone, Debug, PartialEq)]
pub struct BranchForkInfo {
    pub parent_id: String,
    pub parent_title: String,
    pub fork_after_row_id: Option<u64>,
    /// When the branch was made, in seconds.
    pub started_at: f64,
}

#[cfg(test)]
#[path = "types_tests.rs"]
mod tests;
