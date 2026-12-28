//! Fixture and live `Needs you` item collection for the Overview panel.
//!
//! Mirrors `apps/desktop/src/app/redesign/overview-pane.tsx:102-153` and
//! `apps/desktop/src/store/prompts.ts:46-57, 273-276` across all four prompt
//! kinds (`approval`, `clarify`, `sudo`, `secret`) and the deduplicated
//! `[runtimeId, focusedId, ""]` key set, taking the head entry per `(key, kind)`
//! and deduplicating emitted rows by `(kind, id)`.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use wings_overview::model::NeedsYouItem;
use wings_protocol::core::{Client, Question, Row};

const NEEDS_YOU_KINDS: [&str; 4] = ["approval", "clarify", "sudo", "secret"];

/// Parses pending prompt tables keyed by session id (or `""` unscoped) matching
/// `519585b:apps/desktop/src/app/redesign/overview-pane.tsx:102-153`.
pub(crate) fn parse_fixture_needs_you(root: &Value) -> HashMap<String, Vec<NeedsYouItem>> {
    let mut out: HashMap<String, Vec<NeedsYouItem>> = HashMap::new();
    let mut add = |key: &str, kind: &str, build: fn(&Value) -> (String, Option<String>)| {
        let Some(map) = root[key].as_object() else {
            return;
        };
        for (sid, val) in map.iter().filter(|(_, v)| v.is_object()) {
            let (id, (title, subtitle)) = (prompt_id(val, &Value::Null, sid), build(val));
            let b = out.entry(sid.to_owned()).or_default();
            if !b.iter().any(|i| i.kind == kind && i.id == id) {
                b.push(NeedsYouItem {
                    id,
                    kind: kind.to_owned(),
                    title,
                    subtitle,
                    session_id: sid.to_owned(),
                });
            }
        }
    };
    add("pending_approvals", "approval", approval_needs_copy);
    add("pending_clarifies", "clarify", clarify_needs_copy);
    add("pending_sudo", "sudo", sudo_needs_copy);
    add("pending_secrets", "secret", secret_needs_copy);
    out
}

/// Resolves `Needs you` items for `session_id` plus unscoped `""` prompts,
/// deduplicated by `(kind, id)` (`519585b:overview-pane.tsx:109-120`).
pub(crate) fn needs_you_for_session(
    by: &HashMap<String, Vec<NeedsYouItem>>,
    sid: Option<&str>,
) -> Vec<NeedsYouItem> {
    let (mut items, mut seen) = (Vec::new(), HashSet::new());
    for key in sid.filter(|s| !s.is_empty()).into_iter().chain([""]) {
        for item in by.get(key).into_iter().flatten() {
            if seen.insert((item.kind.as_str(), item.id.as_str())) {
                items.push(item.clone());
            }
        }
    }
    items
}

/// Collects pending `approval`, `clarify`, `sudo`, and `secret` items for
/// `profile` across `[runtime_id, focused_id, ""]`, keeping the head prompt per
/// `(key, kind)` (matching `store/prompts.ts:274-276` `queue[0]` and
/// `keyedPromptStore`) and deduplicating emitted rows by `(kind, id)`.
pub(crate) fn collect_client_needs_you(client: &Client, profile: &str) -> Vec<NeedsYouItem> {
    let want_profile = normalize_profile(profile);
    let selected = client
        .tabs
        .get(client.selected)
        .filter(|t| normalize_profile(&t.profile) == want_profile);
    let runtime_id = selected.and_then(|t| trimmed_str(Some(&t.chat.id)));
    let focused_id = selected.and_then(|t| trimmed_str(Some(&t.chat.stored)));

    let mut keys = Vec::with_capacity(3);
    for key in [runtime_id, focused_id, Some("")].into_iter().flatten() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }

    let mut tabs = Vec::new();
    if let Some(sel) = selected {
        tabs.push(sel);
    }
    for (idx, tab) in client.tabs.iter().enumerate() {
        if (selected.is_some() && idx == client.selected)
            || normalize_profile(&tab.profile) != want_profile
        {
            continue;
        }
        tabs.push(tab);
    }
    if tabs.is_empty() {
        return Vec::new();
    }

    let mut items = Vec::new();
    let mut seen: HashSet<(&str, String)> = HashSet::new();
    for &key in &keys {
        for &kind in &NEEDS_YOU_KINDS {
            let found = tabs.iter().find_map(|tab| {
                let tab_default = trimmed_str(Some(&tab.chat.stored))
                    .or_else(|| trimmed_str(Some(&tab.chat.id)))
                    .unwrap_or("");
                tab.chat
                    .questions
                    .iter()
                    .find(|q| question_kind(q) == kind && question_scope_key(q, tab_default) == key)
            });
            let Some(q) = found else {
                continue;
            };
            let id = prompt_id(&q.data, &q.id, key);
            if !seen.insert((kind, id.clone())) {
                continue;
            }
            let target_sid = if key.is_empty() {
                ""
            } else if runtime_id == Some(key) {
                focused_id.unwrap_or(key)
            } else {
                key
            };
            let (title, subtitle) = build_needs_you_copy(kind, &q.data);
            items.push(NeedsYouItem {
                id,
                kind: kind.to_owned(),
                title,
                subtitle,
                session_id: target_sid.to_owned(),
            });
        }
    }
    items
}

fn question_kind(q: &Question) -> &'static str {
    let raw = json_str(&q.data["kind"]).or_else(|| json_str(&q.data["type"]));
    if let Some(kind) = raw {
        if kind.eq_ignore_ascii_case("sudo")
            || kind.eq_ignore_ascii_case("sudo.request")
            || kind.eq_ignore_ascii_case("sudo_password")
            || kind.eq_ignore_ascii_case("display.install.sudo")
        {
            return "sudo";
        }
        if kind.eq_ignore_ascii_case("secret") || kind.eq_ignore_ascii_case("secret.request") {
            return "secret";
        }
    }
    if q.approval { "approval" } else { "clarify" }
}

fn question_scope_key<'a>(q: &'a Question, tab_default: &'a str) -> &'a str {
    for field in ["session_id", "sessionId"] {
        if let Some(val) = q.data.get(field) {
            return match val {
                Value::String(s) => trimmed_str(Some(s)).unwrap_or(""),
                Value::Null => "",
                _ => tab_default,
            };
        }
    }
    tab_default
}

fn build_needs_you_copy(kind: &str, v: &Value) -> (String, Option<String>) {
    match kind {
        "approval" => approval_needs_copy(v),
        "sudo" => sudo_needs_copy(v),
        "secret" => secret_needs_copy(v),
        _ => clarify_needs_copy(v),
    }
}

fn approval_needs_copy(v: &Value) -> (String, Option<String>) {
    (approval_needs_label(v), approval_needs_subtitle(v))
}

fn clarify_needs_copy(v: &Value) -> (String, Option<String>) {
    (clarify_needs_title(v), None)
}

fn sudo_needs_copy(v: &Value) -> (String, Option<String>) {
    let (c, d) = (json_str(&v["command"]), json_str(&v["description"]));
    (
        d.or(c).unwrap_or("Administrator password").to_owned(),
        c.map(str::to_owned),
    )
}

fn secret_needs_copy(v: &Value) -> (String, Option<String>) {
    let t = ["prompt", "env_var", "envVar"]
        .into_iter()
        .find_map(|k| json_str(&v[k]));
    (t.unwrap_or_default().to_owned(), None)
}

/// Resolves an approval row's display label matching `approvalLabel`
/// (`519585b:overview-pane.tsx:86-100`) and `approvalKindFields`
/// (`store/prompts.ts:183-199`).
fn approval_needs_label(v: &Value) -> String {
    let tgt = v.get("target").filter(|t| t.is_object());
    let from_t = tgt.and_then(|t| json_str(&t["path"]).or_else(|| json_str(&t["host"])));
    let by_k = match v["kind"].as_str() {
        Some("access") => json_str(&v["path"]),
        Some("network") => json_str(&v["host"]),
        _ => None,
    };
    let fb = ["description", "command", "risk"]
        .into_iter()
        .find_map(|k| json_str(&v[k]));
    from_t
        .or(by_k)
        .or(fb)
        .unwrap_or("Approval needed")
        .to_owned()
}

fn approval_needs_subtitle(v: &Value) -> Option<String> {
    let ks = ["command", "path", "host"];
    let d = ks.into_iter().find_map(|k| json_str(&v[k]));
    let t = || json_str(&v["target"]["path"]).or_else(|| json_str(&v["target"]["host"]));
    d.or_else(t).map(str::to_owned)
}

fn clarify_needs_title(v: &Value) -> String {
    let q0 = v["questions"].get(0).and_then(|q| json_str(&q["question"]));
    q0.or_else(|| json_str(&v["question"]))
        .unwrap_or("A question needs your answer")
        .to_owned()
}

fn prompt_id(v: &Value, fb: &Value, sid: &str) -> String {
    let s = json_str(&v["request_id"])
        .or_else(|| json_str(&v["requestId"]))
        .or_else(|| json_str(&v["prompt_id"]))
        .or_else(|| json_str(&v["promptId"]));
    s.map(str::to_owned)
        .or_else(|| json_id(&v["id"]))
        .or_else(|| json_id(fb))
        .unwrap_or_else(|| sid.into())
}

fn normalize_profile(raw: &str) -> &str {
    trimmed_str(Some(raw)).unwrap_or("default")
}

pub(super) fn json_str(val: &Value) -> Option<&str> {
    trimmed_str(val.as_str())
}

fn trimmed_str(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn json_id(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => trimmed_str(Some(s)).map(str::to_owned),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
std::thread_local! {
    static ITEM_JSON_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn may_be_string_or_multimodal(raw: &str) -> bool {
    raw.starts_with('"')
        || (raw.starts_with('{') && (raw.contains("multimodal") || raw.contains("\\u")))
}

/// Builds the `extract_chat_items` payload from raw tab rows (retaining tool results & media).
pub(crate) fn tab_rows_for_items(rows: &[Row]) -> Vec<Value> {
    use crate::live_project::trimmed_non_empty as trim;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let ts = r
            .completed_at_ms
            .or(r.created_at_ms)
            .or(r.completed_at)
            .or(r.created_at);
        let mk = |role, name: Option<&str>, content: Value| json!({"role": role, "tool_name": name, "timestamp": ts, "content": content});
        let media = |out: &mut Vec<Value>, name: &str, src: &str| {
            if let Some(s) = trim(Some(src)) {
                out.push(mk("tool", Some(name), json!({"artifact_url": s})));
            }
        };
        match r.role {
            "user" | "system" | "status" | "divider" | "reasoning" | "thinking" => {}
            "tool" | "tool_call" | "function" => {
                let t = r.tool.as_ref();
                let nm = trim(t.map(|x| x.name.as_str()))
                    .or_else(|| trim(Some(&r.tool_name)))
                    .unwrap_or("");
                if let Some(raw) = t.and_then(|x| trim(x.result_json.as_deref())) {
                    let c = if may_be_string_or_multimodal(raw) {
                        #[cfg(test)]
                        ITEM_JSON_PARSES.with(|c| c.set(c.get() + 1));
                        serde_json::from_str::<Value>(raw)
                            .ok()
                            .filter(|v| v.is_string() || v["_multimodal"].as_bool() == Some(true))
                    } else {
                        None
                    }
                    .unwrap_or_else(|| Value::String(raw.to_owned()));
                    out.push(mk("tool", Some(nm), c));
                } else if let Some(s) = t
                    .and_then(|x| trim(x.stdout.as_deref()).or_else(|| trim(Some(&x.detail))))
                    .or_else(|| trim(Some(&r.text)))
                {
                    out.push(mk("tool", Some(nm), Value::String(s.to_owned())));
                }
                if let Some(t) = t.filter(|x| !x.is_error && x.result_json.is_none()) {
                    if let Some(u) = t.image_url.as_deref() {
                        media(&mut out, nm, u);
                    }
                    if !r.streaming
                        && let Some(p) = trim(t.file_path.as_deref())
                    {
                        out.push(mk("tool", Some(nm), json!({"path": p})));
                    }
                }
                if t.is_none_or(|x| !x.is_error) {
                    for m in &r.media {
                        media(&mut out, nm, &m.src);
                    }
                }
            }
            _ => {
                if !r.text.is_empty() {
                    out.push(mk("assistant", None, Value::String(r.text.clone())));
                }
                for m in &r.media {
                    media(&mut out, "media", &m.src);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::Tab;

    #[test]
    fn collect_client_needs_you_covers_four_kinds_scopes_and_dedups() {
        crate::install_test_guards();
        let mut client = Client::new(unbounded_channel().0);
        client.tabs.clear();
        let mut active = Tab::new(0);
        active.chat.id = "rt-1".into();
        active.chat.stored = "stored-1".into();
        let ask = |tab: &mut Tab, id: &str, apr: bool, data: Value| {
            tab.chat.ask(json!(id), None, apr, data);
        };
        ask(
            &mut active,
            "a-rt",
            true,
            json!({"session_id": "rt-1", "request_id": "a-rt", "description": "Run runtime cmd"}),
        );
        ask(
            &mut active,
            "c-rt",
            false,
            json!({"session_id": "rt-1", "request_id": "c-rt", "question": "Pick runtime?"}),
        );
        ask(
            &mut active,
            "u-rt",
            false,
            json!({"session_id": "rt-1", "kind": "sudo", "command": "sudo ls"}),
        );
        ask(
            &mut active,
            "k-rt",
            false,
            json!({"session_id": "rt-1", "kind": "secret", "prompt": "Enter key"}),
        );
        ask(
            &mut active,
            "a-st",
            true,
            json!({"request_id": "a-st", "description": "Run stored cmd"}),
        );
        // Second queued approval on the same key stays behind head (`store/prompts.ts:274-276`).
        ask(
            &mut active,
            "a-st-2",
            true,
            json!({"request_id": "a-st-2", "description": "Queued second stored"}),
        );
        ask(
            &mut active,
            "c-st",
            false,
            json!({"request_id": "c-st", "question": "Pick stored?"}),
        );

        let mut unscoped = Tab::new(1);
        ask(
            &mut unscoped,
            "a-rt",
            true,
            json!({"request_id": "a-rt", "description": "Duplicate runtime approval"}),
        );
        ask(&mut unscoped, "u-g", false, json!({"kind": "sudo.request"}));
        ask(
            &mut unscoped,
            "k-g",
            false,
            json!({"kind": "secret", "envVar": "API_TOKEN"}),
        );
        ask(
            &mut unscoped,
            "a-rt",
            false,
            json!({"request_id": "a-rt", "question": "Same id, different kind"}),
        );

        let mut other_sess = Tab::new(2);
        other_sess.chat.stored = "other".into();
        ask(
            &mut other_sess,
            "a-other",
            true,
            json!({"request_id": "a-other", "description": "Must not leak"}),
        );

        let mut other_prof = Tab::new(3);
        other_prof.profile = "ops".into();
        ask(
            &mut other_prof,
            "a-ops",
            true,
            json!({"request_id": "a-ops", "description": "Ops unscoped"}),
        );

        client.tabs = vec![active, unscoped, other_sess, other_prof];
        client.selected = 0;

        let items = collect_client_needs_you(&client, "default");
        let summary: Vec<_> = items
            .iter()
            .map(|i| (&*i.kind, &*i.id, &*i.title, &*i.session_id))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("approval", "a-rt", "Run runtime cmd", "stored-1"),
                ("clarify", "c-rt", "Pick runtime?", "stored-1"),
                ("sudo", "u-rt", "sudo ls", "stored-1"),
                ("secret", "k-rt", "Enter key", "stored-1"),
                ("approval", "a-st", "Run stored cmd", "stored-1"),
                ("clarify", "c-st", "Pick stored?", "stored-1"),
                ("clarify", "a-rt", "Same id, different kind", ""),
                ("sudo", "u-g", "Administrator password", ""),
                ("secret", "k-g", "API_TOKEN", ""),
            ]
        );
        assert_eq!(items[2].subtitle.as_deref(), Some("sudo ls"));

        let ops_items = collect_client_needs_you(&client, "ops");
        assert_eq!(ops_items.len(), 1);
        assert_eq!(
            (&*ops_items[0].id, &*ops_items[0].session_id),
            ("a-ops", "")
        );
    }

    #[test]
    fn tab_rows_for_items_skips_plain_and_non_multimodal_json_parses() {
        use wings_protocol::core::{Chat, ToolData};
        let mut chat = Chat::default();
        for raw in [
            "plain terminal output",
            r#"{"status":"ok","lines":42}"#,
            r#""quoted payload""#,
            r#"{"_multimodal":true,"url":"/tmp/a.png"}"#,
            r#"{"\u005fmultimodal":true}"#,
        ] {
            let idx = chat.push("tool", String::new());
            chat.rows[idx].tool = Some(ToolData {
                name: "terminal".into(),
                result_json: Some(raw.into()),
                ..ToolData::default()
            });
        }
        ITEM_JSON_PARSES.with(|c| c.set(0));
        let got = tab_rows_for_items(&chat.rows);
        assert_eq!(ITEM_JSON_PARSES.with(std::cell::Cell::get), 3);
        assert_eq!(got.len(), 5);
        assert_eq!(got[0]["content"], json!("plain terminal output"));
        assert_eq!(got[1]["content"], json!(r#"{"status":"ok","lines":42}"#));
        assert_eq!(got[2]["content"], json!("quoted payload"));
        assert_eq!(got[3]["content"]["_multimodal"], json!(true));
        assert_eq!(got[4]["content"]["_multimodal"], json!(true));
    }
}
