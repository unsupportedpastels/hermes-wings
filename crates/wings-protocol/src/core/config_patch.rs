//! Applies an accepted `PUT /api/config` payload (or response) onto [`Client`] in place
//! without issuing a follow-up `config.get` read.

use serde_json::Value;

use super::Client;
use super::display_state::shows_reasoning;

fn is_truthy(raw: &Value) -> bool {
    *raw == true || *raw == "true" || *raw == 1
}

/// Extracts the config object echoed by a gateway config response (`config`, `value`, or the root
/// object itself when it carries `display`, `terminal`, or `desktop`).
pub fn extract_config_object(v: &Value) -> Option<&Value> {
    v.get("config")
        .filter(|c| c.is_object())
        .or_else(|| v.get("value").filter(|c| c.is_object()))
        .or_else(|| {
            (v.get("display").is_some_and(Value::is_object)
                || v.get("terminal").is_some_and(Value::is_object)
                || v.get("desktop").is_some_and(Value::is_object))
            .then_some(v)
        })
}

impl Client {
    /// Applies every present display/terminal/desktop key from `cfg`, leaving omitted keys
    /// untouched. Returns `true` if at least one tracked field changed.
    pub fn apply_config_save(&mut self, cfg: &Value) -> bool {
        if !cfg.is_object() || !self.in_scope(cfg) {
            return false;
        }
        let mut changed = false;
        if let Some(font) = cfg
            .get("desktop")
            .and_then(|d| d.get("font_family"))
            .and_then(Value::as_str)
        {
            let next = Some(font.trim().to_owned());
            if self.chat_font_family != next {
                self.chat_font_family = next;
                changed = true;
            }
        }
        if let Some(font) = cfg
            .get("terminal")
            .and_then(|t| t.get("font_family"))
            .and_then(Value::as_str)
        {
            let next = font.trim().to_owned();
            if self.terminal_font != next {
                self.terminal_font = next;
                changed = true;
            }
        }
        if let Some(display) = cfg.get("display").filter(|d| d.is_object())
            && self.in_scope(display)
        {
            if let Some(raw) = display.get("message_reactions") {
                let next = is_truthy(raw);
                if self.reactions.enabled != next {
                    self.reactions.set_enabled(display);
                    changed = true;
                }
            }
            if let Some(raw) = display.get("resume_last_session") {
                let next = Some(*raw != false);
                if self.resume_last_session != next {
                    self.resume_last_session = next;
                    changed = true;
                }
            }
            if let Some(stamps) = display.get("timestamps") {
                let next = is_truthy(stamps);
                if self.display_timestamps != next {
                    self.display_timestamps = next;
                    changed = true;
                }
            }
            if let Some(progress) = display.get("tool_progress") {
                let off = |s: &str| s.trim().eq_ignore_ascii_case("off");
                let next = *progress != false && !progress.as_str().is_some_and(off);
                if self.show_tool_activity != next {
                    self.show_tool_activity = next;
                    changed = true;
                }
            }
            let has_reasoning = display.get("show_reasoning").is_some_and(|v| !v.is_null())
                || display
                    .get("platforms")
                    .and_then(|p| p.get("cli"))
                    .and_then(|c| c.get("show_reasoning"))
                    .is_some_and(|v| !v.is_null());
            if has_reasoning {
                let next = shows_reasoning(display);
                if self.show_reasoning != next {
                    self.show_reasoning = next;
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn test_client() -> Client {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        Client::new(tx)
    }

    #[test]
    fn apply_config_save_updates_present_keys_and_preserves_omitted() {
        let mut client = test_client();
        client.display_timestamps = false;
        client.show_tool_activity = true;
        client.show_reasoning = true;
        client.reactions.enabled = false;
        client.resume_last_session = Some(true);
        client.terminal_font = String::new();

        let full = json!({
            "desktop": { "font_family": " Inter " },
            "terminal": { "font_family": " JetBrains Mono " },
            "display": {
                "timestamps": true,
                "tool_progress": "off",
                "show_reasoning": false,
                "message_reactions": true,
                "resume_last_session": false
            }
        });
        assert!(client.apply_config_save(&full));
        assert_eq!(client.chat_font_family.as_deref(), Some("Inter"));
        assert_eq!(client.terminal_font, "JetBrains Mono");
        assert!(client.display_timestamps);
        assert!(!client.show_tool_activity);
        assert!(!client.show_reasoning);
        assert!(client.reactions.enabled);
        assert_eq!(client.resume_last_session, Some(false));

        // Re-applying identical values reports no change.
        assert!(!client.apply_config_save(&full));

        // Partial save leaves omitted fields intact.
        let partial = json!({ "display": { "timestamps": false } });
        assert!(client.apply_config_save(&partial));
        assert!(!client.display_timestamps);
        assert!(!client.show_tool_activity);
        assert!(!client.show_reasoning);
        assert!(client.reactions.enabled);
        assert_eq!(client.resume_last_session, Some(false));
        assert_eq!(client.terminal_font, "JetBrains Mono");
    }

    #[test]
    fn extract_config_object_handles_config_value_and_root_shapes() {
        let a = json!({ "config": { "display": { "timestamps": true } } });
        assert_eq!(extract_config_object(&a), Some(&a["config"]));
        let b = json!({ "value": { "terminal": { "font_family": "Menlo" } } });
        assert_eq!(extract_config_object(&b), Some(&b["value"]));
        let c = json!({ "ok": true, "display": { "timestamps": true } });
        assert_eq!(extract_config_object(&c), Some(&c));
        assert_eq!(extract_config_object(&json!({ "ok": true })), None);
    }
}
