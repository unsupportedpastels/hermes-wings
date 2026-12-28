//! Parsing and validation for `skin.changed` gateway events.
//!
//! Mirrors `wings_ui::custom_skin::validate_skin_name` locally so
//! `wings-protocol` stays independent of `wings-ui`.

use std::collections::BTreeMap;

use serde_json::Value;

const MAX_SKIN_NAME_BYTES: usize = 128;

/// Pending skin update received via a scoped `skin.changed` gateway event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingSkinChange {
    /// Canonical built-in skin slug (`portal`, `noir`, or `mono`).
    Builtin(&'static str),
    /// Validated custom skin name paired with its raw string color map.
    Custom {
        /// Trimmed custom skin identifier (`1..=128` UTF-8 bytes, no control chars).
        name: String,
        /// String color entries extracted from the event payload's `colors` object.
        colors: BTreeMap<String, String>,
    },
}

/// Validates and trims a skin name from a `skin.changed` payload, rejecting
/// empty strings, names over 128 UTF-8 bytes, and control characters.
pub(super) fn validate_skin_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= MAX_SKIN_NAME_BYTES
        && !trimmed.chars().any(char::is_control);
    valid.then_some(trimmed)
}

/// Parses a `skin.changed` payload body into a [`PendingSkinChange`].
///
/// Retired aliases (`default`, `nous-light`, `gold`) normalize to `"portal"`.
/// Non-builtin names require a JSON object under `colors`.
pub(super) fn parse_skin_change(body: &Value) -> Option<PendingSkinChange> {
    let raw_name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let name = validate_skin_name(raw_name)?;
    match name.to_ascii_lowercase().as_str() {
        "portal" | "default" | "nous-light" | "gold" => Some(PendingSkinChange::Builtin("portal")),
        "noir" => Some(PendingSkinChange::Builtin("noir")),
        "mono" => Some(PendingSkinChange::Builtin("mono")),
        _ => {
            let obj = body.get("colors").and_then(Value::as_object)?;
            let colors = obj
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect();
            Some(PendingSkinChange::Custom {
                name: name.to_owned(),
                colors,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Event;
    use crate::core::{Client, Phase};
    use serde_json::json;

    #[test]
    fn custom_skin_retired_aliases_and_name_validation() {
        for retired in ["default", "DEFAULT", "nous-light", "Nous-Light", "gold"] {
            assert_eq!(
                parse_skin_change(&json!({"name": retired})),
                Some(PendingSkinChange::Builtin("portal")),
                "retired={retired}"
            );
        }
        assert_eq!(
            parse_skin_change(
                &json!({"name": "  SynthWave  ", "colors": {"background": "#707070", "n": 42}})
            ),
            Some(PendingSkinChange::Custom {
                name: "SynthWave".to_owned(),
                colors: BTreeMap::from([("background".to_owned(), "#707070".to_owned())]),
            })
        );
        let max_ok = "a".repeat(MAX_SKIN_NAME_BYTES);
        assert!(matches!(
            parse_skin_change(&json!({"name": max_ok, "colors": {}})),
            Some(PendingSkinChange::Custom { .. })
        ));
        let too_long = "a".repeat(MAX_SKIN_NAME_BYTES + 1);
        for bad in [
            json!({}),
            json!({"name": "   ", "colors": {}}),
            json!({"name": "bad\0name", "colors": {}}),
            json!({"name": "bad\nname", "colors": {}}),
            json!({"name": too_long, "colors": {}}),
            json!({"name": "synthwave"}),
            json!({"name": "synthwave", "colors": null}),
            json!({"name": "synthwave", "colors": []}),
        ] {
            assert_eq!(parse_skin_change(&bad), None, "bad={bad}");
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        let ev = |payload: Value| Event::Notification {
            method: "event".into(),
            params: json!({"type": "skin.changed", "payload": payload}),
        };
        c.event(ev(
            json!({"name": "custom-1", "colors": {"background": "#101010"}}),
        ));
        c.mail.reset_transport();
        assert_eq!(c.take_pending_skin_change(), None);
        c.event(ev(
            json!({"name": "custom-2", "profile": "other", "colors": {}}),
        ));
        assert_eq!(c.take_pending_skin_change(), None);
        c.event(ev(
            json!({"name": "custom-2", "colors": {"ui_text": "#eeeeee"}}),
        ));
        assert_eq!(
            c.take_pending_skin_change(),
            Some(PendingSkinChange::Custom {
                name: "custom-2".to_owned(),
                colors: BTreeMap::from([("ui_text".to_owned(), "#eeeeee".to_owned())]),
            })
        );
    }
}
