//! Text sanitization, redaction, dedupe-key, and tag helpers for `native_notify.rs`.
use gpui::SystemNotificationAction as SysAct;
use serde_json::Value;

use super::{
    MAX_ACTIONS, MAX_BODY_CHARS, MAX_SESSION_NAME_CHARS, MAX_TAG_CHARS, MAX_TITLE_CHARS,
    NativeNotifyKind as Kind,
};
use crate::runtime::sanitize_error_message;

const MAX_ACTION_CHARS: usize = 64;
const MAX_SESSION_ID_CHARS: usize = 256;

/// Internal tab owners include fleet keys. Only accept plain names from a guest.
pub(super) fn tab_profile(raw: &str) -> Option<String> {
    if wings_protocol::remote_owner::decode(raw).is_some() {
        Some(raw.to_owned())
    } else {
        clean_sid(raw).map(str::to_owned)
    }
}

pub(super) fn clean_sid(raw: &str) -> Option<&str> {
    let t = raw.trim();
    (!t.is_empty()
        && t.chars().count() <= MAX_SESSION_ID_CHARS
        && !t.chars().any(|c| c.is_control() || is_bidi(c)))
    .then_some(t)
}

pub(crate) fn q_id(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}

pub(super) fn is_bidi(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn strip_clean(raw: &str, sec: &[&str]) -> String {
    sanitize_error_message(&raw.replace(is_bidi, ""), sec)
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi(c))
        .collect()
}

pub(super) fn cap_chars(raw: &str, max: usize) -> String {
    let mut it = raw.chars();
    let head: String = it.by_ref().take(max).collect();
    if it.next().is_some() && max > 0 {
        format!("{}…", head.chars().take(max - 1).collect::<String>())
    } else {
        head
    }
}

pub(super) fn sanitize_actions(acts: Vec<(String, String)>, sec: &[&str]) -> Vec<SysAct> {
    let one = |(id, l): (String, String)| {
        let ci = cap_chars(&sanitize_title(&id, sec), MAX_ACTION_CHARS);
        let cl = cap_chars(&sanitize_title(&l, sec), MAX_ACTION_CHARS);
        (!ci.is_empty() && !cl.is_empty()).then(|| SysAct {
            id: ci.into(),
            label: cl.into(),
        })
    };
    acts.into_iter().filter_map(one).take(MAX_ACTIONS).collect()
}

/// Sanitizes a single-line title: strips controls/bidi, redacts secrets, caps at 120 chars.
pub(crate) fn sanitize_title(raw: &str, sec: &[&str]) -> String {
    let s = strip_clean(&raw.replace(['\r', '\n', '\t'], " "), sec);
    cap_chars(s.trim(), MAX_TITLE_CHARS)
}

/// Truncates a session name for notification headings (capped at 80 chars).
pub(crate) fn truncate_session_name(raw: &str, sec: &[&str]) -> String {
    cap_chars(&sanitize_title(raw, sec), MAX_SESSION_NAME_CHARS)
}

/// Sanitizes a body: keeps single `\n`, strips controls/bidi, redacts secrets, caps at 500 chars.
pub(crate) fn sanitize_body(raw: &str, sec: &[&str]) -> String {
    let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    for line in norm.split('\n') {
        let c = strip_clean(line, sec);
        if !c.trim().is_empty() {
            lines.push(c.trim().to_owned());
        }
    }
    cap_chars(&lines.join("\n"), MAX_BODY_CHARS)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub(super) fn build_dedupe_key(
    k: Kind,
    ck: Option<&str>,
    prof: Option<&str>,
    sid: Option<&str>,
    tag: Option<&str>,
) -> String {
    let raw = match ck.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.to_owned(),
        None => {
            let sfx = sid.or(tag.map(str::trim)).unwrap_or("");
            match prof {
                Some(p) if !p.is_empty() => format!("{}:{p}:{sfx}", k.as_str()),
                _ => format!("{}:{sfx}", k.as_str()),
            }
        }
    };
    if raw.chars().count() <= MAX_TAG_CHARS {
        return raw;
    }
    let (h, p) = (
        fnv1a_64(raw.as_bytes()),
        cap_chars(&raw, MAX_TAG_CHARS - 17),
    );
    format!("{p}-{h:016x}")
}

/// Builds a bounded (`<= 128` char) `wings-<kind>-...` notification tag.
pub(crate) fn build_tag(k: Kind, custom: Option<&str>, seq: u64) -> String {
    let pfx = format!("wings-{}-", k.tag_slug());
    let Some(raw) = custom.map(str::trim).filter(|v| !v.is_empty()) else {
        return cap_chars(&format!("{pfx}{seq}"), MAX_TAG_CHARS);
    };
    let ok = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-');
    let clean: String = raw.chars().filter(ok).collect();
    let max = MAX_TAG_CHARS.saturating_sub(pfx.len());
    if clean == raw && clean.len() <= max {
        return format!("{pfx}{clean}");
    }
    let h = fnv1a_64(raw.as_bytes());
    let head: String = clean.chars().take(max.saturating_sub(17)).collect();
    let sep = ["-", ""][usize::from(head.is_empty())];
    format!("{pfx}{head}{sep}{h:016x}")
}
