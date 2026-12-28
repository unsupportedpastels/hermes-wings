//! Safe JavaScript string and JSON escaping helpers for [`super::script`].

use serde::Serialize;

/// Serializes `value` as valid RFC 8259 JSON escaped for safe embedding inside
/// JavaScript source and inline `<script>` elements (escaping `<`, `>`, `&`,
/// `U+2028`, and `U+2029` in addition to `serde_json`'s string escapes).
pub fn escape_js_json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let raw = serde_json::to_string(value)?;
    Ok(escape_json_for_script(&raw))
}

/// Encodes `input` as a double-quoted JavaScript string literal with no raw
/// newlines, `</script>`, HTML comment sequences, `U+2028`, or `U+2029`.
pub fn escape_js_string(input: &str) -> String {
    match escape_js_json(&input) {
        Ok(encoded) => encoded,
        Err(_) => "\"\"".to_string(),
    }
}

fn escape_json_for_script(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}
