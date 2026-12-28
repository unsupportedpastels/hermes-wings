//! Count badges, reasoning snippets, image URL extraction, and tool-detail text.
use super::{capitalize, compact_preview};
use serde_json::Value;

const COUNT_FIELD_KEYS: &[(&str, &str)] = &[
    ("count", ""),
    ("total", ""),
    ("result_count", "result"),
    ("results_count", "result"),
    ("num_results", "result"),
    ("match_count", "match"),
    ("matches_count", "match"),
    ("file_count", "file"),
    ("files_count", "file"),
    ("item_count", "item"),
    ("items_count", "item"),
    ("search_count", "search"),
    ("searches_count", "search"),
    ("source_count", "source"),
    ("sources_count", "source"),
    ("document_count", "document"),
    ("documents_count", "document"),
    ("updated", "item"),
    ("added", "item"),
    ("removed", "item"),
    ("deleted", "item"),
    ("created", "item"),
    ("changed", "item"),
    ("processed", "item"),
    ("steps", "step"),
];
const COUNT_ARRAY_KEYS: &[(&str, &str)] = &[
    ("results", "result"),
    ("items", "item"),
    ("matches", "match"),
    ("files", "file"),
    ("documents", "document"),
    ("sources", "source"),
    ("rows", "row"),
];
pub(super) const WRAPPER_KEYS: &[&str] = &["data", "result", "output", "response", "payload"];
const COUNT_TEXT_UNITS: &str = "result results item items file files match matches document \
    documents source sources search searches step steps row rows";
const COUNT_TEXT_VERBS: &str =
    "did found returned listed searched matched updated created deleted processed";

fn singularize(noun: &str) -> String {
    let n = noun.trim().to_lowercase();
    if n.is_empty() {
        return n;
    }
    if n.ends_with("ies") && n.len() > 3 {
        return format!("{}y", &n[..n.len() - 3]);
    }
    if ["xes", "zes", "ches", "shes", "sses"]
        .iter()
        .any(|s| n.ends_with(s))
        && n.len() > 3
    {
        return n[..n.len() - 2].to_owned();
    }
    if n.ends_with('s') && n.len() > 2 && !n.ends_with("ss") {
        return n[..n.len() - 1].to_owned();
    }
    n
}

fn pluralize(noun: &str, count: u64) -> String {
    if count == 1 {
        return noun.to_owned();
    }
    if noun == "search" {
        return "searches".into();
    }
    let lower = noun.to_lowercase();
    if let Some(stem) = noun.strip_suffix(['y', 'Y'])
        && !stem.is_empty()
        && !["ay", "ey", "iy", "oy", "uy"]
            .iter()
            .any(|s| lower.ends_with(s))
    {
        return format!("{stem}ies");
    }
    if ["s", "x", "z", "ch", "sh"]
        .iter()
        .any(|s| lower.ends_with(s))
    {
        return format!("{noun}es");
    }
    format!("{noun}s")
}

fn count_from_unknown(v: &Value) -> Option<u64> {
    if let Some(a) = v.as_array() {
        return (!a.is_empty()).then_some(a.len() as u64);
    }
    let n = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    (n.is_finite() && n > 0.).then(|| n.round() as u64)
}

fn metric(count: u64, noun: &str) -> (u64, String) {
    let n = singularize(noun);
    (count, if n.is_empty() { "item".into() } else { n })
}

fn count_from_record(
    record: &serde_json::Map<String, Value>,
    fallback: &str,
) -> Option<(u64, String)> {
    for (key, noun) in COUNT_FIELD_KEYS {
        if let Some(c) = record.get(*key).and_then(count_from_unknown) {
            return Some(metric(c, if noun.is_empty() { fallback } else { noun }));
        }
    }
    for (key, noun) in COUNT_ARRAY_KEYS {
        if let Some(c) = record.get(*key).and_then(count_from_unknown) {
            return Some(metric(c, noun));
        }
    }
    for (key, value) in record {
        if matches!(key.as_str(), "duration_s" | "exit_code" | "status_code") {
            continue;
        }
        let lower = key.to_lowercase();
        if !(lower.ends_with("_count") || lower.ends_with("_total")) {
            continue;
        }
        if let Some(c) = count_from_unknown(value) {
            let noun = if lower == "count" || lower == "total" {
                fallback.to_owned()
            } else {
                let stripped = lower
                    .strip_suffix("_count")
                    .or_else(|| lower.strip_suffix("_total"))
                    .unwrap_or(&lower);
                let stripped = stripped.strip_prefix("num_").unwrap_or(stripped);
                let s = singularize(stripped);
                if s.is_empty() { fallback.to_owned() } else { s }
            };
            return Some(metric(c, &noun));
        }
    }
    None
}

fn is_js_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `countFromText` (fallback-model/index.ts:489-508): unit match wins over verb match.
fn count_from_text(value: &str, fallback: &str) -> Option<(u64, String)> {
    let text = value.trim();
    let (bytes, mut i, mut prev, mut verb) = (text.as_bytes(), 0, None, None);
    let parse_pos = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u64>().ok().filter(|&n| n > 0))
    };
    while i < bytes.len() {
        if !is_js_word_byte(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_js_word_byte(bytes[i]) {
            i += 1;
        }
        if let Some((ps, pe)) = prev
            && text[pe..start].chars().all(char::is_whitespace)
        {
            let (a, b) = (&text[ps..pe], &text[start..i]);
            if bytes[ps].is_ascii_digit()
                && bytes[start].is_ascii_alphabetic()
                && COUNT_TEXT_UNITS
                    .split(' ')
                    .any(|u| b.eq_ignore_ascii_case(u))
                && let Some(n) = parse_pos(a)
            {
                return n.map(|n| metric(n, b));
            }
            if verb.is_none()
                && bytes[ps].is_ascii_alphabetic()
                && bytes[start].is_ascii_digit()
                && COUNT_TEXT_VERBS
                    .split(' ')
                    .any(|v| a.eq_ignore_ascii_case(v))
                && let Some(n) = parse_pos(b)
            {
                verb = Some(n);
            }
        }
        prev = Some((start, i));
    }
    verb.flatten().map(|n| metric(n, fallback))
}

/// `unwrapToolPayload` (fallback-model/format.ts:139-151).
fn unwrap_tool_payload(record: &serde_json::Map<String, Value>) -> Option<&Value> {
    WRAPPER_KEYS
        .iter()
        .find_map(|k| record.get(*k).filter(|v| !v.is_null()))
}

/// `countLabel` for a settled, non-error call (toolResultCount + formatCountLabel).
pub fn count_label(name: &str, result: &Value) -> Option<String> {
    let fallback = match name {
        "browser_snapshot" => "item",
        "list_files" => "file",
        "search_files" | "session_search_recall" | "web_search" => "result",
        "todo" | "todo_list" => "todo",
        _ => "item",
    };
    let parsed;
    let (record_val, record) = match result {
        Value::Object(map) => (result, map),
        _ => {
            parsed = result_record(result);
            (&parsed, parsed.as_object()?)
        }
    };
    if record.is_empty() {
        return None;
    }
    let mut found = None;
    if name == "memory"
        && let Some(c) = record.get("entry_count").and_then(count_from_unknown)
    {
        found = Some(metric(c, "entry"));
    }
    let found = found
        .or_else(|| count_from_record(record, fallback))
        .or_else(|| {
            unwrap_tool_payload(record)
                .and_then(Value::as_object)
                .and_then(|payload| count_from_record(payload, fallback))
        })
        .or_else(|| {
            match first_str(record_val, &["summary", "message", "detail"])
                .or_else(|| first_str(record_val, &["context", "preview"]))
            {
                Some(s) => count_from_text(s, fallback),
                None => count_from_text(&result_summary(record_val), fallback),
            }
        })?;
    let (count, noun) = if name == "web_search" {
        metric(found.0, "result")
    } else {
        found
    };
    Some(format!("{count} {}", pluralize(&noun, count)))
}

/// First/last `N|` line numbers in a read_file result (fallback-model/index.ts:104-117).
pub fn read_result_lines(content: &str) -> Option<(u64, u64)> {
    let nums: Vec<u64> = content
        .lines()
        .filter_map(|l| {
            let (n, _) = l.split_once('|')?;
            (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| n.parse().ok())?
        })
        .collect();
    Some((*nums.first()?, *nums.last()?))
}

// ---- reasoning snippet (message-parts.tsx:533-562) ----

const SNIPPET_MAX_CHARS: usize = 160;

fn readable(line: &str) -> bool {
    line.chars()
        .any(|c| !c.is_whitespace() && !matches!(c, '\u{200b}'..='\u{200d}' | '\u{feff}'))
}

pub fn reasoning_snippet(text: &str, live: bool) -> String {
    // From the end that is shown, so a long thought is not read as a whole.
    let mut all = text
        .split('\n')
        .map(|line| {
            let l = line.trim_start_matches(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '#' | '>' | '*' | '-' | '•' | '\u{200b}'..='\u{200d}' | '\u{feff}'
                    )
            });
            l.chars()
                .filter(|c| !matches!(c, '*' | '_' | '`'))
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .filter(|l| readable(l));
    let line = if live { all.next_back() } else { all.next() };
    let line = line.unwrap_or_default();
    let count = line.chars().count();
    if count <= SNIPPET_MAX_CHARS {
        return line;
    }
    if !live {
        let head: String = line.chars().take(SNIPPET_MAX_CHARS).collect();
        return format!("{head}…");
    }
    let tail: String = line.chars().skip(count - SNIPPET_MAX_CHARS).collect();
    let chars: Vec<char> = tail.chars().collect();
    let boundary = (0..chars.len().saturating_sub(1))
        .find(|&i| chars[i].is_whitespace() && !chars[i + 1].is_whitespace());
    match boundary {
        Some(b) if b < 24 => format!("…{}", chars[b + 1..].iter().collect::<String>()),
        _ => format!("…{tail}"),
    }
}

// ---- expanded-body data (fallback-model/index.ts:806-826, :871-905, :1129-1238;
// fallback.tsx:192-225; lib/tool-result-summary.ts) ----

pub(super) fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| v.get(*k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
}

/// The result as a record: objects as is, JSON-object strings parsed
/// (lib/tool-result-metadata.ts toolResultRecord).
pub fn result_record(result: &Value) -> Value {
    match result {
        Value::Object(_) => result.clone(),
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('{')
                && let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(t)
            {
                v
            } else {
                Value::Object(Default::default())
            }
        }
        _ => Value::Object(Default::default()),
    }
}

/// lib/media.ts:127-160 — an absolute POSIX path, `~/…`, a Windows drive path, or a
/// `file:///` URL (never UNC or remote-host `file://`).
fn is_local_filesystem_target(target: &str) -> bool {
    let t = target.trim();
    if t.starts_with("file:") {
        return t.starts_with("file:///") && !t["file:///".len()..].starts_with('/');
    }
    if t.starts_with("//") || t.starts_with("\\\\") {
        return false;
    }
    let b = t.as_bytes();
    t.starts_with('/')
        || t.starts_with("~/")
        || (b.len() > 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

fn has_image_ext(s: &str) -> bool {
    let lower = s.to_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"]
        .iter()
        .any(|e| path.ends_with(&format!(".{e}")))
}

/// toolImageUrl (fallback-model/index.ts:806-826): result `image_url`, `screenshot_path`,
/// `url`, `path`, `image_path`, then args `image_url`, `url`, `path`; kept only when it is
/// a data:image URL, an http(s) image URL, or a filesystem image path.
pub fn tool_image_url(args: &Value, result: &Value) -> Option<String> {
    let record = result_record(result);
    let candidate = first_str(
        &record,
        &["image_url", "screenshot_path", "url", "path", "image_path"],
    )
    .or_else(|| first_str(args, &["image_url", "url", "path"]))?;
    let lower = candidate.to_lowercase();
    let data = lower.starts_with("data:image/");
    let remote =
        (lower.starts_with("http://") || lower.starts_with("https://")) && has_image_ext(candidate);
    let local = is_local_filesystem_target(candidate) && has_image_ext(candidate);
    (data || remote || local).then(|| candidate.to_owned())
}

/// Replace every `data:<mime>;base64,<payload>` run with a short placeholder so a data URL
/// is never drawn as text in the transcript (the image itself renders above).
pub fn elide_data_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(4096));
    let (mut pos, mut marker) = (0, 0);
    while let Some(rel) = text[pos..].find("data:") {
        let at = pos + rel;
        if marker < at + 5 {
            let Some(c) = text[at + 5..].find(";base64,") else {
                break;
            };
            marker = at + 5 + c;
        }
        if marker - at >= 80 {
            out.push_str(&text[pos..at + 5]);
            pos = at + 5;
            continue;
        }
        out.push_str(&text[pos..at]);
        let (mime, body) = (&text[at + 5..marker], &text[marker + 8..]);
        let len = body
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')))
            .unwrap_or(body.len());
        out.push_str(&format!("[{mime} data, {len} chars]"));
        pos = marker + 8 + len;
    }
    out.push_str(&text[pos..]);
    out
}

fn title_case(k: &str) -> String {
    k.split(['_', '-', '.'])
        .filter(|s| !s.is_empty())
        .map(capitalize)
        .collect::<Vec<_>>()
        .join(" ")
}

fn clip_inline(v: &str, max: usize) -> String {
    compact_preview(v, max)
}

fn clip_block(v: &str) -> String {
    let t = v.trim();
    let lines: Vec<&str> = t.lines().collect();
    let mut text = lines
        .iter()
        .take(18)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let clipped = lines.len() > 18 || text.chars().count() > 1800;
    if text.chars().count() > 1800 {
        text = text
            .chars()
            .take(1799)
            .collect::<String>()
            .trim_end()
            .to_owned();
    }
    if clipped && !text.ends_with('…') {
        text.push('…');
    }
    text
}

/// A multimodal result's readable part: its text items (the image items render as the image).
fn multimodal_text(record: &Value) -> Option<String> {
    let parts = record.get("content")?.as_array()?;
    let texts: Vec<&str> = parts
        .iter()
        .filter(|p| p["type"] == "text")
        .filter_map(|p| p["text"].as_str())
        .filter(|s| !s.trim().is_empty())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(clip_inline(s, 180)),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `formatFieldValue` (lib/tool-result-summary.ts:183-210) for scalars and non-empty arrays.
fn format_field_value(value: &Value) -> Option<String> {
    let owned;
    let v = match value {
        Value::String(s)
            if matches!(s.trim_start().as_bytes().first(), Some(b'{' | b'[' | b'"')) =>
        {
            match serde_json::from_str::<Value>(s.trim()) {
                Ok(parsed) => {
                    owned = parsed;
                    &owned
                }
                Err(_) => value,
            }
        }
        _ => value,
    };
    if let Some(sv) = scalar(v) {
        return Some(sv);
    }
    let Value::Array(items) = v else {
        return None;
    };
    if items.is_empty() {
        return None;
    }
    if items.len() <= 4
        && let Some(scalars) = items.iter().map(scalar).collect::<Option<Vec<_>>>()
    {
        return Some(clip_inline(&scalars.join(", "), 180));
    }
    let n = items.len() as u64;
    let label = format!("{n} {}", pluralize("item", n));
    let first = scalar(&items[0]).or_else(|| match &items[0] {
        Value::Array(inner) => {
            let m = inner.len() as u64;
            Some(format!("{m} {}", pluralize("item", m)))
        }
        Value::Object(map) => {
            let m = map.len() as u64;
            Some(format!("{m} {}", pluralize("field", m)))
        }
        _ => None,
    });
    Some(match first {
        Some(f) => format!("{label} ({f})"),
        None => label,
    })
}

fn format_summary_value(v: &Value) -> String {
    match v {
        Value::String(s) => clip_block(s),
        Value::Number(_) | Value::Bool(_) => scalar(v).unwrap_or_default(),
        Value::Object(map) => {
            if let Some(text) = multimodal_text(v) {
                return clip_block(&text);
            }
            if let Some(d) = first_str(
                v,
                &[
                    "message",
                    "summary",
                    "description",
                    "preview",
                    "text",
                    "content",
                ],
            ) && map.values().filter(|x| !x.is_null()).take(2).count() <= 1
            {
                return clip_block(d);
            }
            let mut lines = Vec::new();
            for (k, x) in map {
                if WRAPPER_KEYS.contains(&k.as_str())
                    || (matches!(k.as_str(), "success" | "ok") && *x == Value::Bool(true))
                {
                    continue;
                }
                if let Some(sv) = format_field_value(x) {
                    lines.push(format!("- {}: {sv}", title_case(k)));
                }
                if lines.len() >= 8 {
                    break;
                }
            }
            lines.join("\n")
        }
        Value::Array(items) => items
            .iter()
            .take(6)
            .filter_map(scalar)
            .map(|l| format!("- {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
    }
}

/// formatToolResultSummary, reduced (lib/tool-result-summary.ts:243-320, :472-474): a lone
/// readable field, else up to eight `- Key: value` lines of scalar and array fields.
fn result_summary(value: &Value) -> String {
    let parsed = value
        .as_str()
        .map(str::trim)
        .filter(|t| matches!(t.as_bytes().first(), Some(b'{' | b'[')))
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .filter(|p| p.is_object() || p.is_array());
    let root = parsed.as_ref().unwrap_or(value);
    let mut v = root;
    for _ in 0..4 {
        let Some(next) = v.as_object().and_then(unwrap_tool_payload) else {
            break;
        };
        v = next;
    }
    let summary = format_summary_value(v);
    if summary.is_empty() && !std::ptr::eq(v, root) {
        format_summary_value(root)
    } else {
        summary
    }
}

/// toolDetailText (fallback-model/index.ts:1129-1238) for the kinds Wings draws as text.
/// Data URLs are always elided.
pub fn tool_detail_text(name: &str, args: &Value, result: Option<&Value>) -> String {
    let empty = Value::Null;
    let raw = result.unwrap_or(&empty);
    let record = result_record(raw);
    let arg_ctx = first_str(args, &["context", "preview"]).unwrap_or("");
    let fallback_detail = || {
        // fallbackDetailText (:887-905).
        let res_ctx = first_str(&record, &["context", "preview"]).unwrap_or("");
        if !res_ctx.is_empty() && res_ctx != arg_ctx {
            res_ctx.to_owned()
        } else if !arg_ctx.is_empty() {
            arg_ctx.to_owned()
        } else if result.is_some() {
            result_summary(raw)
        } else {
            result_summary(args)
        }
    };
    let text = match name {
        "terminal" | "execute_code" => {
            let out = first_str(&record, &["output", "stdout", "stderr"]).unwrap_or("");
            let lines = record
                .get("lines")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if !out.is_empty() || !lines.is_empty() {
                [out, lines.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else if name == "terminal" {
                String::new()
            } else {
                fallback_detail()
            }
        }
        "web_extract" => first_str(
            &record,
            &["content", "text", "markdown", "body", "summary", "message"],
        )
        .map(str::to_owned)
        .or_else(|| {
            let joined = record["results"]
                .as_array()?
                .iter()
                .filter_map(|r| first_str(r, &["content", "text", "markdown", "body"]))
                .collect::<Vec<_>>()
                .join("\n\n---\n\n");
            (!joined.is_empty()).then_some(joined)
        })
        .unwrap_or_default(),
        "read_file" if result.is_some() => first_str(&record, &["content", "text", "data", "body"])
            .map(str::to_owned)
            .or_else(|| {
                raw.as_str()
                    .filter(|s| !s.trim_start().starts_with('{'))
                    .map(str::to_owned)
            })
            .unwrap_or_default(),
        "memory" => first_str(&record, &["message", "error"])
            .unwrap_or("")
            .to_owned(),
        "edit_file" | "patch" | "write_file" => first_str(&record, &["message", "summary"])
            .unwrap_or("")
            .to_owned(),
        _ => fallback_detail(),
    };
    elide_data_urls(&text)
}

fn pretty_technical(v: &Value, max: usize) -> (String, bool) {
    if let Value::String(s) = v {
        let t = s.trim();
        if t.starts_with(['{', '['])
            && let Ok(p) = serde_json::from_str::<Value>(t)
            && (p.is_object() || p.is_array())
        {
            return crate::core::chat::types::pretty_json_bounded(&p, max);
        }
        return (s.clone(), false);
    }
    crate::core::chat::types::pretty_json_bounded(v, max)
}
/// technicalTrace (fallback.tsx:192-225): "Arguments:" and "Result:" blocks, clamped to
/// MAX_TOOL_RENDER_CHARS (format.ts:72-85), with data URLs elided.
pub fn technical_trace(args: Option<&Value>, result: Option<&Value>) -> String {
    const MAX: usize = 20_000;
    let (mut cut, mut parts) = (false, Vec::new());
    for (label, v) in [("Arguments", args), ("Result", result)] {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            let (b, c) = pretty_technical(v, MAX * 4);
            cut |= c;
            parts.push(format!("{label}:\n{b}"));
        }
    }
    let joined = elide_data_urls(&parts.join("\n\n"));
    let n = joined.chars().count();
    if n <= MAX && !cut {
        return joined;
    }
    let head: String = joined.chars().take(MAX).collect();
    let tail = "more characters truncated — use Copy for the full output.";
    if cut {
        return format!("{head}\n\n… {tail}");
    }
    format!("{head}\n\n… {} {tail}", n - MAX)
}
#[cfg(test)]
mod tests {
    use super::{count_from_text, count_label, format_field_value, result_record, result_summary};
    use serde_json::{Map, Value, json};
    #[test]
    fn count_label_clarify_answers_and_fallback_summary() {
        let raw = r#"{"answers":[{"question":"Apply filter?","answer":"Yes"}]}"#;
        let read = r#"{"path":"/srv/workspaces/alpha-core/src/filter.rs","total_lines":42,"content":"1|pub fn ok() -> bool { true }\n"}"#;
        let c = |t, v: &Value, w| assert_eq!(count_label(t, v).as_deref(), w);
        let q = |s, w| c("clarify", &serde_json::from_str(s).unwrap(), w);
        q(r#"{"answers":[{"id":"q1"}]}"#, Some("1 item"));
        q(r#"{"answers":[{"id":"q1"},{"id":"q2"}]}"#, Some("2 items"));
        q(r#"{"answers":[]}"#, None);
        c("clarify", &Value::String(raw.into()), Some("1 item"));
        q(r#"{"data":{"results":[1,2]}}"#, Some("2 results"));
        q(r#"{"data":{},"answers":[{"id":"q1"}]}"#, Some("1 item"));
        q(r#"{"tags":["a","b"]}"#, None);
        q(r#"{"tags":["a","b","c","d","e"]}"#, Some("5 items"));
        q(r#"{"message":"Found 3"}"#, Some("3 items"));
        let (sf, ws) = (json!({"message":"Found 3"}), json!({"summary":"2 items"}));
        c("search_files", &sf, Some("3 results"));
        c("web_search", &ws, Some("2 results"));
        q(r#"{"summary":"0 items found 3"}"#, None);
        q(r#"{"summary":"v1 item"}"#, None);
        q(r#""Found 3 items""#, None);
        c("clarify", &Value::Null, None);
        c("read_file", &serde_json::from_str(read).unwrap(), None);
    }
    #[test]
    fn detail_adversarial_depth_overflow_utf8_and_scale() {
        for key in ["n", "data"] {
            let b = std::thread::Builder::new().stack_size(512 * 1024);
            let h = b.spawn(move || {
                let mut v = json!({"leaf": 1});
                for _ in 0..8_000 {
                    v = Value::Object(Map::from_iter([(key.into(), v)]));
                }
                assert!(count_label("clarify", &v).is_none() && result_summary(&v).is_empty());
                while let Value::Object(mut m) = v {
                    v = m.remove(key).unwrap_or(Value::Null);
                }
            });
            h.unwrap().join().unwrap();
        }
        let (f, r, s) = (format_field_value, result_summary, Value::String);
        let obj = format!("{}1{}", r#"{"data":"#.repeat(300), "}".repeat(300));
        let arr_s = format!("{}{}", "[".repeat(300), "]".repeat(300));
        assert!(count_label("clarify", &s(obj)).is_none() && f(&s(arr_s)).is_some());
        assert_eq!(result_record(&s("[1,2]".into())), json!({}));
        assert_eq!(r(&s("\"hi\"".into())), "\"hi\"");
        let big = json!({"tags": (0..100_000).map(|i| s(format!("w{i}"))).collect::<Vec<_>>()});
        assert_eq!(f(&big["tags"]).as_deref(), Some("100000 items (w0)"));
        assert_eq!(r(&big), "- Tags: 100000 items (w0)");
        assert_eq!(f(&json!(["a", "  "])).as_deref(), Some("2 items (a)"));
        assert_eq!(r(&json!({"message":"ok","x":null})), "ok");
        assert_eq!(r(&json!({"message":"ok","x":1})), "- Message: ok\n- X: 1");
        let none = "99999999999999999999999 items|99999999999999999999999 items found 3|\
            found 99999999999999999999999|18446744073709551616 items|found 0 found 3|\
            3\u{200b}items|3é items|1_0 items";
        for text in none.split('|') {
            assert_eq!(count_from_text(text, "item"), None, "{text:?}");
        }
        for (text, n, u) in [
            ("18446744073709551615 items", u64::MAX, "item"),
            ("found 3 found 5", 3, "item"),
            ("found 0 2 files", 2, "file"),
            ("found 3 2 files", 2, "file"),
            ("café 3 items", 3, "item"),
            ("café3 items", 3, "item"),
            ("3\u{00a0}items", 3, "item"),
            ("0003 items", 3, "item"),
        ] {
            assert_eq!(count_from_text(text, "item"), Some((n, u.into())));
        }
        assert_eq!(count_from_text(&"1 2 ".repeat(250_000), "item"), None);
        let (e, raw, d) = (super::elide_data_urls, "data:".repeat(100_000), "data:");
        assert!(e("data:a;base64,1!data:;base64,") == "[a data, 1 chars]![ data, 0 chars]");
        for m in ["a".repeat(74), format!("{}é", "a".repeat(72))] {
            assert!(e(&format!("{d}{m};base64,A=")) == format!("[{m} data, 2 chars]"));
            assert!(e(&format!("{d}{m}a;base64,A=")) == format!("{d}{m}a;base64,A="));
        }
        let t = format!("{}[{} data, 4 chars]", d.repeat(99_985), d.repeat(14));
        assert!(e(&raw) == raw && e(&format!("{raw};base64,A+/=!{d}")) == format!("{t}!{d}"));
    }
}
