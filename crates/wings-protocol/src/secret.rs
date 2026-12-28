//! Memory for a value the user types into a password, secret or vault prompt.
//!
//! The bytes never reach `Debug` output. Every buffer this module owns is overwritten
//! before it is freed, including the old one when an edit replaces it.

use std::ops::Range;

use serde_json::Value;

/// Paths a key or a sign-in code is sent to.
pub const SECRET_PATHS: [&str; 2] = ["/api/env", "/api/providers/"];

/// Wipes the `body` of a request to `path` when that is one of [`SECRET_PATHS`].
pub fn wipe_body(path: &str, body: &mut [u8]) {
    if SECRET_PATHS.iter().any(|p| path.starts_with(p)) {
        wipe(body);
    }
}

/// Overwrites `bytes`. `black_box` keeps the write from being optimized away.
pub fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes);
}

pub fn wipe_string(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    wipe(&mut bytes);
}

/// Overwrites every string value inside `value`.
pub fn wipe_value(value: &mut Value) {
    match value {
        Value::String(text) => wipe_string(text),
        Value::Array(items) => items.iter_mut().for_each(wipe_value),
        Value::Object(map) => map.values_mut().for_each(wipe_value),
        _ => {}
    }
}

/// A typed secret, wiped on drop and on every edit.
#[derive(Default)]
pub struct SecretText(String);

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText([redacted])")
    }
}

impl Drop for SecretText {
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

impl From<String> for SecretText {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl SecretText {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The typed text. Callers must not store, log or display it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Replaces the byte `range` with `text`. The previous buffer is wiped rather than
    /// grown in place, because a reallocation would leave a copy behind.
    pub fn splice(&mut self, range: Range<usize>, text: &str) {
        let (Some(head), Some(tail)) = (self.0.get(..range.start), self.0.get(range.end..)) else {
            return;
        };
        let mut next = String::with_capacity(head.len() + text.len() + tail.len());
        next.push_str(head);
        next.push_str(text);
        next.push_str(tail);
        wipe_string(&mut self.0);
        self.0 = next;
    }

    pub fn clear(&mut self) {
        wipe_string(&mut self.0);
    }

    /// `vault.save_login`'s answer, Desktop's `JSON.stringify({ identifier, password })`.
    pub fn login(identifier: &str, password: &Self) -> Self {
        // Both strings are escaped into one buffer sized for the worst case (six bytes for
        // one), so it never grows and leaves a copy behind.
        let room = 64 + 6 * (identifier.len() + password.0.len());
        let mut out = Vec::with_capacity(room);
        out.extend_from_slice(b"{\"identifier\":");
        let first = serde_json::to_writer(&mut out, identifier);
        out.extend_from_slice(b",\"password\":");
        let second = serde_json::to_writer(&mut out, &password.0);
        out.push(b'}');
        if first.is_err() || second.is_err() {
            wipe(&mut out);
            return Self::default();
        }
        String::from_utf8(out).map_or_else(|_| Self::default(), Self)
    }

    /// Moves the text out without copying it.
    pub(crate) fn into_value(mut self) -> Value {
        Value::String(std::mem::take(&mut self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn debug_never_shows_the_text_and_edits_keep_it_exact() {
        let mut secret = SecretText::from("synthetic".to_owned());
        assert_eq!(format!("{secret:?}"), "SecretText([redacted])");
        secret.splice(0..3, "é");
        assert_eq!(secret.expose(), "éthetic");
        secret.splice(1..2, "x");
        assert_eq!(
            secret.expose(),
            "éthetic",
            "a range inside a character is ignored"
        );
        secret.clear();
        assert!(secret.is_empty());
    }

    #[test]
    fn login_matches_json_stringify_and_wipe_reaches_nested_strings() {
        let login = SecretText::login("a@b.c", &SecretText::from("p\"\\\n1".to_owned()));
        assert_eq!(
            login.expose(),
            "{\"identifier\":\"a@b.c\",\"password\":\"p\\\"\\\\\\n1\"}"
        );
        let mut frame = json!({"id": "srq-1", "result": {"value": ["synthetic"], "n": 1}});
        wipe_value(&mut frame);
        assert_eq!(frame, json!({"id": "", "result": {"value": [""], "n": 1}}));
    }
}
