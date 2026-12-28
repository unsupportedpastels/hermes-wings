//! Retired slash-command notices from `commands.catalog.retired`
//! (`desktop-slash-commands.ts` `desktopRetiredSlashNotice`).

use std::collections::HashMap;

use serde_json::Value;

use super::{MAX_SLASH_RESULTS, Suggestion};

/// Built-in Desktop theme names for `/theme` completion.
pub(super) const DESKTOP_THEMES: &[(&str, &str)] = &[
    ("portal", "Portal Dark"),
    ("classic", "Classic Dark"),
    ("midnight", "Midnight"),
    ("slate", "Slate"),
];

/// Extracts `(command, description)` from a 2-element catalog pair array.
pub(super) fn pair_parts(pair: &Value) -> Option<(&str, &str)> {
    let a = pair.as_array()?;
    Some((
        a.first().and_then(Value::as_str).unwrap_or_default(),
        a.get(1).and_then(Value::as_str).unwrap_or_default(),
    ))
}

/// Per-binding cache of retired `/command -> notice` pairs from the gateway catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RetiredCatalog {
    binding: u64,
    notices: HashMap<String, String>,
}

/// Normalizes a slash command to its lowercase, hyphenated `/name` key
/// (`@hermes/shared/slash` `hyphenatedSlashName` + `normalizeSlashCommand`).
pub(super) fn normalize_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let head = trimmed.split_whitespace().next().unwrap_or_default();
    if head.is_empty() {
        return String::new();
    }
    let body = head.strip_prefix('/').unwrap_or(head);
    let mut out = String::with_capacity(body.len() + 1);
    out.push('/');
    for ch in body.chars() {
        if ch == '_' {
            out.push('-');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// Reads `value["retired"]` when it is a JSON object, skipping empty keys or notices.
pub(super) fn parse(value: &Value) -> Option<HashMap<String, String>> {
    let obj = value.get("retired")?.as_object()?;
    let mut out = HashMap::with_capacity(obj.len().min(MAX_SLASH_RESULTS));
    for (k, v) in obj.iter().take(MAX_SLASH_RESULTS) {
        let key = normalize_key(k);
        let Some(notice) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if key.len() > 1 {
            out.insert(key, notice.to_owned());
        }
    }
    Some(out)
}

/// Removes any suggestion whose normalized key appears in `value["retired"]`.
pub(super) fn drop_from(rows: &mut Vec<Suggestion>, value: &Value) {
    if let Some(map) = parse(value)
        && !map.is_empty()
    {
        rows.retain(|r| !map.contains_key(&normalize_key(&r.insert)));
    }
}

impl RetiredCatalog {
    pub(super) fn record(&mut self, value: &Value, binding: u64, is_catalog: bool) {
        match parse(value) {
            Some(map) => {
                self.binding = binding;
                self.notices = map;
            }
            None if is_catalog => {
                self.binding = binding;
                self.notices.clear();
            }
            None => {}
        }
    }

    pub(super) fn keep_for(&mut self, binding: u64) {
        if self.binding != binding {
            self.binding = 0;
            self.notices.clear();
        }
    }

    pub(super) fn notice(&self, command: &str, binding: u64) -> Option<String> {
        if self.binding != binding || self.notices.is_empty() {
            return None;
        }
        self.notices.get(&normalize_key(command)).cloned()
    }

    pub(super) fn drop_retired_rows(&self, rows: &mut Vec<Suggestion>, binding: u64) {
        if self.binding != binding || self.notices.is_empty() {
            return;
        }
        rows.retain(|r| !self.notices.contains_key(&normalize_key(&r.insert)));
    }
}

impl super::Menu {
    pub(crate) fn record_retired(&mut self, value: &Value, binding: u64, is_catalog: bool) {
        self.retired.record(value, binding, is_catalog);
    }

    pub(crate) fn retired_notice(&self, command: &str, binding: u64) -> Option<String> {
        self.retired.notice(command, binding)
    }

    pub(super) fn reset_keeping_retired(&mut self, binding: u64) {
        let mut kept = std::mem::take(&mut self.retired);
        kept.keep_for(binding);
        *self = Self {
            retired: kept,
            ..Self::default()
        };
    }

    pub(super) fn finish_retired(&mut self, value: Option<&Value>, draft: &str, binding: u64) {
        if let Some(v) = value {
            self.retired.record(v, binding, draft == "/");
        }
        if !draft.contains(' ') {
            self.retired.drop_retired_rows(&mut self.rows, binding);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::api::Command;
    use crate::core::slash::tests::online_client;

    #[test]
    fn retired_commands_are_hidden_from_catalog_and_completion_and_explain_when_run() {
        let (mut c, mut rx) = online_client(true);
        c.binding = 4;
        c.draft = "/".into();
        c.complete_slash();
        assert!(matches!(rx.try_recv(), Ok(Command::Rpc { .. })));

        let catalog = json!({
            "categories": [{"name": "Core", "pairs": [["/help", "Show help"], ["/platform", "Old"]]}],
            "skills": [{"name": "bad_skill", "description": "Revoked"}, {"name": "good", "description": "OK"}],
            "retired": {
                "/platform": "`/platform` is now `/platforms`.",
                "/bad-skill": "This skill was withdrawn by its publisher."
            }
        });
        c.slash_result(Some(&catalog));
        let inserts: Vec<&str> = c.slash.rows.iter().map(|r| r.insert.as_str()).collect();
        assert!(inserts.contains(&"/help") && inserts.contains(&"/good"));
        assert!(!inserts.contains(&"/platform") && !inserts.contains(&"/bad_skill"));

        // Follow-up `complete.slash` keeps the retired map and strips retired rows.
        c.draft = "/bad".into();
        c.complete_slash();
        assert!(matches!(rx.try_recv(), Ok(Command::Rpc { .. })));
        c.slash_result(Some(&json!({
            "replace_from": 1,
            "items": [{"text": "bad_skill", "kind": "skill"}, {"text": "badge", "kind": "command"}]
        })));
        let names: Vec<&str> = c.slash.rows.iter().map(|r| r.insert.as_str()).collect();
        assert_eq!(names, ["/badge"]);

        // Typing a retired command (with underscore or hyphen) renders its notice with 0 RPCs.
        assert!(c.execute_slash("/bad_skill arg".into()));
        assert!(rx.try_recv().is_err());
        let last = &c.chat.rows.last().unwrap().text;
        assert!(
            last.contains("This skill was withdrawn by its publisher."),
            "{last}"
        );

        // A different binding (older/other backend) does not inherit the retired map.
        c.binding = 5;
        assert_eq!(c.slash.retired_notice("/bad-skill", c.binding), None);
        assert!(c.execute_slash("/bad-skill".into()));
        assert!(matches!(rx.try_recv(), Ok(Command::Rpc { .. })));
    }
}
