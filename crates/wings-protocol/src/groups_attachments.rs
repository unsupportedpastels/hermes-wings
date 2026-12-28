//! Pure-Rust wire types, builders, parsers, and strict validation for canonical group chat
//! attachments (`groups.attachment.upload` and `groups.attachment.download`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{GroupRpcError, invalid, require_non_empty, rpc_req, unwrap_rpc_result};
use crate::groups_room::{
    CanonicalRoomEvent, GROUP_ROOM_MAX_USER_TEXT_BYTES, build_room_send_params,
};

/// JSON-RPC method storing one attachment for a later `groups.send` manifest.
pub const METHOD_GROUPS_ATTACHMENT_UPLOAD: &str = "groups.attachment.upload";
/// JSON-RPC method reading one committed attachment for a live room viewer.
pub const METHOD_GROUPS_ATTACHMENT_DOWNLOAD: &str = "groups.attachment.download";

/// Maximum attachments permitted on one canonical group chat message.
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 8;
/// Maximum raw byte size of a single hosted-room attachment (15,000,000 bytes).
pub const MAX_ATTACHMENT_BYTES: usize = 15_000_000;
/// Maximum combined raw byte size of all attachments in one message (25,000,000 bytes).
pub const MAX_MESSAGE_ATTACHMENT_BYTES: usize = 25_000_000;
/// Maximum standard base64 character length for a single [`MAX_ATTACHMENT_BYTES`] payload.
pub const MAX_ATTACHMENT_BASE64_BYTES: usize = MAX_ATTACHMENT_BYTES.div_ceil(3) * 4;
/// Maximum trimmed Unicode scalar length of an attachment filename.
pub const MAX_ATTACHMENT_NAME_CHARS: usize = 255;
/// Maximum trimmed length of a normalized attachment MIME type.
pub const MAX_ATTACHMENT_MIME_CHARS: usize = 127;
/// Maximum length of an attachment-related identifier (`room_id`, `upload_id`, `event_id`).
pub const MAX_ATTACHMENT_IDENTIFIER_CHARS: usize = 128;

const ATTACHMENT_ID_PREFIX: &str = "att_";
const ATTACHMENT_ID_HEX_LEN: usize = 32;
const SHA256_HEX_LEN: usize = 64;

/// Returns `true` when an advertised `groups.capabilities.methods` list permits `method`.
///
/// `None` (methods omitted) offers all controls; `Some(list)` requires an exact match.
pub fn offers_group_method(methods: Option<&[String]>, method: &str) -> bool {
    methods.is_none_or(|list| list.iter().any(|entry| entry == method))
}

/// Canonical attachment kind (`image`, `pdf`, or `file`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
    /// Raster image payload matching its declared `image/*` magic bytes.
    Image,
    /// PDF document payload starting with `%PDF-`.
    Pdf,
    /// Generic non-image, non-PDF file payload.
    File,
}

impl AttachmentKind {
    /// Returns the wire string expected by `groups.attachment.upload`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::File => "file",
        }
    }

    /// Parses a wire attachment kind string.
    pub fn parse(raw: &str) -> Result<Self, GroupRpcError> {
        match raw {
            "image" => Ok(Self::Image),
            "pdf" => Ok(Self::Pdf),
            "file" => Ok(Self::File),
            _ => Err(invalid("kind", "must be image, pdf, or file")),
        }
    }

    /// Derives the canonical attachment kind from a normalized MIME type.
    pub fn from_mime(mime: &str) -> Self {
        let lower = mime.trim().to_ascii_lowercase();
        if lower.starts_with("image/") {
            Self::Image
        } else if lower == "application/pdf" {
            Self::Pdf
        } else {
            Self::File
        }
    }
}

/// Exact five-field attachment manifest accepted inside `groups.send` `payload.attachments`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomAttachmentManifest {
    /// Server-minted attachment identifier (`att_<32 lowercase hex>`).
    pub attachment_id: String,
    /// Canonical attachment kind.
    pub kind: AttachmentKind,
    /// Bounded basename (no path separators or control characters).
    pub name: String,
    /// Normalized lowercase MIME type (`type/subtype`).
    pub mime: String,
    /// Raw payload length in bytes (`1..=MAX_ATTACHMENT_BYTES`).
    pub size: u64,
}

/// Parsed receipt returned by `groups.attachment.upload`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomAttachment {
    /// Server-minted attachment identifier.
    pub attachment_id: String,
    /// Canonical attachment kind.
    pub kind: AttachmentKind,
    /// Bounded basename.
    pub name: String,
    /// Raw payload length in bytes.
    pub size: u64,
    /// Normalized lowercase MIME type.
    pub mime: String,
    /// Lowercase hex SHA-256 digest of the stored bytes.
    pub sha256: String,
    /// Storage lifecycle state (e.g. `"uploaded"` or `"committed"`).
    pub state: String,
    /// Finite Unix creation timestamp in seconds.
    pub created_at: f64,
    /// Whether this upload replayed an existing `upload_id`.
    pub idempotent: bool,
    /// Committed room `event_id`, once attached to a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
}

impl RoomAttachment {
    /// Strips storage-only receipt fields down to the five-field `groups.send` manifest entry.
    pub fn to_manifest(&self) -> RoomAttachmentManifest {
        RoomAttachmentManifest {
            attachment_id: self.attachment_id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            mime: self.mime.clone(),
            size: self.size,
        }
    }
}

/// Verified payload returned by `groups.attachment.download`.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomAttachmentBytes {
    /// Verified attachment metadata.
    pub attachment: RoomAttachment,
    /// Decoded raw bytes matching `attachment.size`, `attachment.sha256`, and magic bytes.
    pub bytes: Vec<u8>,
}

fn is_lower_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')
}

fn is_mime_token(part: &str) -> bool {
    let bytes = part.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && rest.iter().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                )
        })
}

/// Validates a bounded identifier (`^[A-Za-z0-9][A-Za-z0-9._:-]*$`, `1..=128` chars).
pub fn validate_identifier<'a>(
    field: &'static str,
    raw: &'a str,
) -> Result<&'a str, GroupRpcError> {
    if raw.chars().any(char::is_control) {
        return Err(GroupRpcError::InvalidParam(field));
    }
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = !bytes.is_empty()
        && trimmed.chars().count() <= MAX_ATTACHMENT_IDENTIFIER_CHARS
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..].iter().copied().all(is_ident_byte);
    if valid {
        Ok(trimmed)
    } else {
        Err(GroupRpcError::InvalidParam(field))
    }
}

/// Validates a server-minted attachment identifier (`^att_[0-9a-f]{32}$`).
pub fn validate_attachment_id(raw: &str) -> Result<&str, GroupRpcError> {
    match raw.strip_prefix(ATTACHMENT_ID_PREFIX) {
        Some(hex) if is_lower_hex(hex, ATTACHMENT_ID_HEX_LEN) => Ok(raw),
        _ => Err(invalid(
            "attachment_id",
            "must match att_<32 lowercase hex>",
        )),
    }
}

/// Validates and trims an attachment basename (`1..=255` chars, no separators or control chars).
pub fn validate_attachment_name(raw: &str) -> Result<String, GroupRpcError> {
    let trimmed = raw.trim();
    let bad = trimmed.is_empty()
        || trimmed.chars().count() > MAX_ATTACHMENT_NAME_CHARS
        || matches!(trimmed, "." | "..")
        || trimmed.contains(['/', '\\', '\u{202e}'])
        || trimmed.chars().any(char::is_control);
    if bad {
        Err(invalid("name", "must be a bounded safe basename"))
    } else {
        Ok(trimmed.to_owned())
    }
}

/// Validates and lowercases an RFC-style MIME type (`type/subtype`, `1..=127` chars).
pub fn validate_attachment_mime(raw: &str) -> Result<String, GroupRpcError> {
    let normalized = raw.trim().to_ascii_lowercase();
    let Some((ty, sub)) = normalized.split_once('/') else {
        return Err(invalid("mime", "must be type/subtype"));
    };
    if normalized.len() > MAX_ATTACHMENT_MIME_CHARS
        || !is_mime_token(ty)
        || !is_mime_token(sub)
        || sub.contains('/')
    {
        return Err(invalid("mime", "invalid MIME token"));
    }
    Ok(normalized)
}

/// Computes the lowercase hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Sniffs known magic-byte MIME types, mirroring `gateway/hosted_room_attachments.py`.
pub fn sniff_known_mime(data: &[u8]) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if data.starts_with(b"BM") {
        "image/bmp"
    } else if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        "image/webp"
    } else if data.starts_with(b"%PDF-") {
        "application/pdf"
    } else if data.starts_with(b"PK\x03\x04") {
        "application/zip"
    } else if data.starts_with(b"\x1f\x8b") {
        "application/gzip"
    } else if !data.contains(&0) && std::str::from_utf8(data).is_ok() {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

/// Verifies that `data` magic bytes match the declared `kind` and normalized `mime`.
pub fn validate_mime_and_kind(
    data: &[u8],
    kind: AttachmentKind,
    mime: &str,
) -> Result<(), GroupRpcError> {
    let sniffed = sniff_known_mime(data);
    match kind {
        AttachmentKind::Image => {
            if !mime.starts_with("image/") || sniffed != mime {
                return Err(invalid(
                    "mime",
                    "image bytes do not match declared MIME type",
                ));
            }
        }
        AttachmentKind::Pdf => {
            if mime != "application/pdf" || sniffed != "application/pdf" {
                return Err(invalid("mime", "PDF bytes do not match application/pdf"));
            }
        }
        AttachmentKind::File => {
            if mime.starts_with("image/") || mime == "application/pdf" {
                return Err(invalid(
                    "kind",
                    "image and PDF MIME types require their matching kind",
                ));
            }
            if mime.starts_with("text/") && sniffed != "text/plain" {
                return Err(invalid("mime", "text bytes must be valid NUL-free UTF-8"));
            }
        }
    }
    Ok(())
}

fn validate_kind_mime_pair(kind: AttachmentKind, mime: &str) -> Result<(), GroupRpcError> {
    match kind {
        AttachmentKind::Image if !mime.starts_with("image/") => {
            Err(invalid("mime", "image attachments require image/*"))
        }
        AttachmentKind::Pdf if mime != "application/pdf" => {
            Err(invalid("mime", "PDF attachments require application/pdf"))
        }
        _ => Ok(()),
    }
}

fn validate_size(size: u64) -> Result<usize, GroupRpcError> {
    let len = usize::try_from(size)
        .map_err(|_| invalid("size", "attachment exceeds per-file size limit"))?;
    if len == 0 || len > MAX_ATTACHMENT_BYTES {
        return Err(invalid("size", "attachment size outside per-file limit"));
    }
    Ok(len)
}

/// Strictly decodes one bounded base64 attachment payload, rejecting data URLs and oversize input.
pub fn decode_attachment_base64(raw: &str) -> Result<Vec<u8>, GroupRpcError> {
    if raw.is_empty() {
        return Err(invalid("data_base64", "must not be empty"));
    }
    if raw
        .trim_start()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return Err(invalid("data_base64", "data URLs are not accepted"));
    }
    if raw.len() > MAX_ATTACHMENT_BASE64_BYTES {
        return Err(invalid(
            "data_base64",
            "attachment exceeds per-file size limit",
        ));
    }
    let decoded = BASE64
        .decode(raw)
        .map_err(|_| invalid("data_base64", "invalid base64 payload"))?;
    let _ = validate_size(decoded.len() as u64)?;
    Ok(decoded)
}

/// Validates and normalizes a message attachment manifest (`<= 8` unique entries, `<= 25 MB`).
pub fn validate_attachment_manifest(
    items: &[RoomAttachmentManifest],
) -> Result<Vec<RoomAttachmentManifest>, GroupRpcError> {
    if items.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(invalid(
            "attachments",
            "too many attachments in one message",
        ));
    }
    let mut seen = HashSet::with_capacity(items.len());
    let mut total: usize = 0;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = validate_attachment_id(&item.attachment_id)?;
        if !seen.insert(id) {
            return Err(invalid("attachments", "duplicate attachment_id"));
        }
        let size = validate_size(item.size)?;
        total = total
            .checked_add(size)
            .filter(|&sum| sum <= MAX_MESSAGE_ATTACHMENT_BYTES)
            .ok_or_else(|| invalid("attachments", "exceeds per-message total size limit"))?;
        let name = validate_attachment_name(&item.name)?;
        let mime = validate_attachment_mime(&item.mime)?;
        validate_kind_mime_pair(item.kind, &mime)?;
        out.push(RoomAttachmentManifest {
            attachment_id: id.to_owned(),
            kind: item.kind,
            name,
            mime,
            size: item.size,
        });
    }
    Ok(out)
}

fn insert_opt_profile(
    map: &mut Map<String, Value>,
    profile: Option<&str>,
) -> Result<(), GroupRpcError> {
    if let Some(p) = profile {
        map.insert(
            "profile".into(),
            Value::String(require_non_empty("profile", p)?.to_owned()),
        );
    }
    Ok(())
}

/// Validated upload input passed to [`build_attachment_upload_params`].
#[derive(Clone, Copy, Debug)]
pub struct AttachmentUpload<'a> {
    /// Target canonical room identifier.
    pub room_id: &'a str,
    /// Client-generated idempotent upload identifier.
    pub upload_id: &'a str,
    /// Canonical attachment kind (`image`, `pdf`, or `file`).
    pub kind: AttachmentKind,
    /// Bounded attachment filename.
    pub name: &'a str,
    /// Declared MIME type (validated against magic bytes).
    pub mime: &'a str,
    /// Raw file bytes (`1..=MAX_ATTACHMENT_BYTES`).
    pub data: &'a [u8],
}

/// Builds validated `params` for `groups.attachment.upload` (`additionalProperties: false`).
pub fn build_attachment_upload_params(
    profile: Option<&str>,
    upload: &AttachmentUpload<'_>,
) -> Result<Value, GroupRpcError> {
    let room_id = validate_identifier("room_id", upload.room_id)?;
    let upload_id = validate_identifier("upload_id", upload.upload_id)?;
    let name = validate_attachment_name(upload.name)?;
    let mime = validate_attachment_mime(upload.mime)?;
    let _ = validate_size(upload.data.len() as u64)?;
    validate_mime_and_kind(upload.data, upload.kind, &mime)?;
    let encoded = BASE64.encode(upload.data);
    let mut map = Map::new();
    insert_opt_profile(&mut map, profile)?;
    map.insert("room_id".into(), Value::String(room_id.to_owned()));
    map.insert("upload_id".into(), Value::String(upload_id.to_owned()));
    map.insert(
        "kind".into(),
        Value::String(upload.kind.as_str().to_owned()),
    );
    map.insert("name".into(), Value::String(name));
    map.insert("mime".into(), Value::String(mime));
    map.insert("data_base64".into(), Value::String(encoded));
    Ok(Value::Object(map))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.attachment.upload`.
pub fn build_attachment_upload_request(
    id: u64,
    profile: Option<&str>,
    upload: &AttachmentUpload<'_>,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_ATTACHMENT_UPLOAD,
        build_attachment_upload_params(profile, upload),
    )
}

/// Builds validated `params` for `groups.attachment.download` (`additionalProperties: false`).
pub fn build_attachment_download_params(
    profile: Option<&str>,
    room_id: &str,
    event_id: &str,
    attachment_id: &str,
) -> Result<Value, GroupRpcError> {
    let room_id = validate_identifier("room_id", room_id)?;
    let event_id = validate_identifier("event_id", event_id)?;
    let attachment_id = validate_attachment_id(attachment_id)?;
    let mut map = Map::new();
    insert_opt_profile(&mut map, profile)?;
    map.insert("room_id".into(), Value::String(room_id.to_owned()));
    map.insert("event_id".into(), Value::String(event_id.to_owned()));
    map.insert(
        "attachment_id".into(),
        Value::String(attachment_id.to_owned()),
    );
    Ok(Value::Object(map))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.attachment.download`.
pub fn build_attachment_download_request(
    id: u64,
    profile: Option<&str>,
    room_id: &str,
    event_id: &str,
    attachment_id: &str,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_ATTACHMENT_DOWNLOAD,
        build_attachment_download_params(profile, room_id, event_id, attachment_id),
    )
}

/// Builds `params` for `groups.send`, including `payload.attachments` when `attachments` is non-empty.
///
/// Allows blank `text` when at least one attachment is present (`validate_user_payload`).
pub fn build_room_send_params_with_attachments(
    profile: &str,
    room_id: &str,
    event_id: &str,
    text: &str,
    thread_id: Option<&str>,
    attachments: &[RoomAttachmentManifest],
) -> Result<Value, GroupRpcError> {
    if attachments.is_empty() {
        return build_room_send_params(profile, room_id, event_id, text, thread_id);
    }
    let profile = require_non_empty("profile", profile)?;
    let room_id = require_non_empty("room_id", room_id)?;
    let event_id = require_non_empty("event_id", event_id)?;
    if text.len() > GROUP_ROOM_MAX_USER_TEXT_BYTES || text.contains('\0') {
        return Err(GroupRpcError::InvalidParam("text"));
    }
    let thread = thread_id.map_or(Ok(event_id), |t| require_non_empty("thread_id", t))?;
    let manifest = validate_attachment_manifest(attachments)?;
    Ok(json!({
        "profile": profile,
        "room_id": room_id,
        "event_id": event_id,
        "payload": {
            "text": text.trim(),
            "thread_id": thread,
            "attachments": manifest,
        },
    }))
}

fn req_str<'a>(obj: &'a Map<String, Value>, field: &'static str) -> Result<&'a str, GroupRpcError> {
    obj.get(field)
        .ok_or(GroupRpcError::MissingField(field))?
        .as_str()
        .ok_or_else(|| invalid(field, "expected string"))
}

/// Parses and validates a `groups.attachment.upload` `result` object (`RoomAttachment`).
pub fn parse_attachment_upload_result(result: &Value) -> Result<RoomAttachment, GroupRpcError> {
    let obj = result
        .as_object()
        .ok_or_else(|| invalid("attachment", "expected JSON object"))?;
    let attachment_id = validate_attachment_id(req_str(obj, "attachment_id")?)?.to_owned();
    let kind = AttachmentKind::parse(req_str(obj, "kind")?)?;
    let name = validate_attachment_name(req_str(obj, "name")?)?;
    let mime = validate_attachment_mime(req_str(obj, "mime")?)?;
    validate_kind_mime_pair(kind, &mime)?;
    let size = obj
        .get("size")
        .ok_or(GroupRpcError::MissingField("size"))?
        .as_u64()
        .ok_or_else(|| invalid("size", "expected non-negative integer"))?;
    let _ = validate_size(size)?;
    let sha256 = req_str(obj, "sha256")?;
    if !is_lower_hex(sha256, SHA256_HEX_LEN) {
        return Err(invalid("sha256", "expected 64 lowercase hex characters"));
    }
    let state = require_non_empty("state", req_str(obj, "state")?)
        .map_err(|_| invalid("state", "must be non-empty"))?
        .to_owned();
    let created_at = obj
        .get("created_at")
        .ok_or(GroupRpcError::MissingField("created_at"))?
        .as_f64()
        .filter(|t| t.is_finite())
        .ok_or_else(|| invalid("created_at", "expected finite number"))?;
    let idempotent = obj
        .get("idempotent")
        .ok_or(GroupRpcError::MissingField("idempotent"))?
        .as_bool()
        .ok_or_else(|| invalid("idempotent", "expected boolean"))?;
    let event_id = match obj.get("event_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| invalid("event_id", "expected string"))?;
            Some(
                validate_identifier("event_id", s)
                    .map_err(|_| invalid("event_id", "invalid identifier"))?
                    .to_owned(),
            )
        }
    };
    Ok(RoomAttachment {
        attachment_id,
        kind,
        name,
        size,
        mime,
        sha256: sha256.to_owned(),
        state,
        created_at,
        idempotent,
        event_id,
    })
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.attachment.upload`.
pub fn parse_attachment_upload_response(envelope: &Value) -> Result<RoomAttachment, GroupRpcError> {
    parse_attachment_upload_result(unwrap_rpc_result(envelope)?)
}

/// Parses and verifies a `groups.attachment.download` `result` object (`RoomAttachmentBytes`).
///
/// Checks base64 bounds, exact byte length, lowercase SHA-256 integrity, and magic-byte MIME match.
pub fn parse_attachment_download_result(
    result: &Value,
) -> Result<RoomAttachmentBytes, GroupRpcError> {
    let attachment = parse_attachment_upload_result(result)?;
    let obj = result
        .as_object()
        .ok_or_else(|| invalid("attachment", "expected JSON object"))?;
    let encoded = req_str(obj, "data_base64")?;
    let bytes = decode_attachment_base64(encoded)?;
    if bytes.len() as u64 != attachment.size {
        return Err(invalid("size", "decoded byte length does not match size"));
    }
    if sha256_hex(&bytes) != attachment.sha256 {
        return Err(invalid(
            "sha256",
            "decoded bytes do not match sha256 digest",
        ));
    }
    validate_mime_and_kind(&bytes, attachment.kind, &attachment.mime)?;
    Ok(RoomAttachmentBytes { attachment, bytes })
}

/// Parses a download result and ensures it matches the requested `event_id` and `attachment_id`.
pub fn parse_attachment_download_result_for(
    result: &Value,
    expected_event_id: &str,
    expected_attachment_id: &str,
) -> Result<RoomAttachmentBytes, GroupRpcError> {
    let parsed = parse_attachment_download_result(result)?;
    if parsed.attachment.attachment_id != expected_attachment_id {
        return Err(invalid(
            "attachment_id",
            "response attachment_id does not match request",
        ));
    }
    if parsed.attachment.event_id.as_deref() != Some(expected_event_id) {
        return Err(invalid(
            "event_id",
            "response event_id does not match request",
        ));
    }
    Ok(parsed)
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.attachment.download`.
pub fn parse_attachment_download_response(
    envelope: &Value,
) -> Result<RoomAttachmentBytes, GroupRpcError> {
    parse_attachment_download_result(unwrap_rpc_result(envelope)?)
}

/// Extracts valid, bounded attachment manifest entries from a room message event payload.
pub fn parse_event_attachments(event: &CanonicalRoomEvent) -> Vec<RoomAttachmentManifest> {
    let Some(arr) = event.payload.get("attachments").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in arr.iter().take(MAX_ATTACHMENTS_PER_MESSAGE) {
        let Ok(manifest) = serde_json::from_value::<RoomAttachmentManifest>(entry.clone()) else {
            continue;
        };
        if validate_attachment_id(&manifest.attachment_id).is_err()
            || !seen.insert(manifest.attachment_id.clone())
            || validate_size(manifest.size).is_err()
        {
            continue;
        }
        let Ok(name) = validate_attachment_name(&manifest.name) else {
            continue;
        };
        let Ok(mime) = validate_attachment_mime(&manifest.mime) else {
            continue;
        };
        if validate_kind_mime_pair(manifest.kind, &mime).is_err() {
            continue;
        }
        out.push(RoomAttachmentManifest {
            attachment_id: manifest.attachment_id,
            kind: manifest.kind,
            name,
            mime,
            size: manifest.size,
        });
    }
    out
}

#[cfg(unix)]
fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}

#[cfg(unix)]
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    true
}

fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if before.len() == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "file is empty"));
    }
    if before.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file exceeds per-file size limit",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, open_nofollow_nonblock());
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() || !same_inode(&before, &opened) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file changed while opening",
        ));
    }
    if opened.len() == 0 || opened.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file size outside per-file limit",
        ));
    }
    Ok(file)
}

fn open_checked(path: &Path) -> Result<(String, File), GroupRpcError> {
    let raw = path.file_name().and_then(|s| s.to_str());
    let name = validate_attachment_name(
        raw.ok_or_else(|| invalid("name", "filename must be valid UTF-8"))?,
    )?;
    Ok((
        name,
        open_regular_nofollow(path).map_err(|e| invalid("file", e.to_string()))?,
    ))
}

/// Validates name, regular-file type, readability, and size without following symlinks or reading.
pub fn probe_attachment_file_nofollow(path: &Path) -> Result<u64, GroupRpcError> {
    let (_, file) = open_checked(path)?;
    file.metadata()
        .map(|m| m.len())
        .map_err(|e| invalid("file", e.to_string()))
}

/// Reads a user-selected regular file without following symlinks, enforcing [`MAX_ATTACHMENT_BYTES`].
pub fn read_attachment_file_nofollow(path: &Path) -> Result<(String, Vec<u8>), GroupRpcError> {
    let (name, file) = open_checked(path)?;
    let mut buf = Vec::new();
    let cap = (MAX_ATTACHMENT_BYTES + 1) as u64;
    file.take(cap)
        .read_to_end(&mut buf)
        .map_err(|e| invalid("file", e.to_string()))?;
    if buf.is_empty() || buf.len() > MAX_ATTACHMENT_BYTES {
        return Err(invalid("size", "file size outside per-file limit"));
    }
    Ok((name, buf))
}

#[cfg(test)]
#[path = "groups_attachments_tests.rs"]
mod tests;
