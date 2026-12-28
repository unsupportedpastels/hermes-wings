//! Desktop's tool-row wording, ported rule for rule:
//! - `summarize_shell_command` = desktop lib/summarize-command.ts:1-215
//! - `tool_title` = tool/fallback-model/index.ts:89-145 (read_file target/line range),
//!   :236-279 (toolMeta), :1339-1492 (titlePartsFromAction, withoutLeadingAction, dynamicTitle)
//!   with the English catalog i18n/en.ts:5059-5120 (assistant.tool.actions/titleTemplates/titles)
//! - `count_label` = fallback-model/index.ts:284-560 (COUNT_* tables, countFromRecord, pluralize)
//! - `format_duration_seconds` = fallback-model/format.ts:159-186
//! - `reasoning_snippet` = thread/message-parts.tsx:533-562
//! - `tool_present_verb` (status line while a call is drafted) = tool/run-summary.ts:48-118
//! - `tool_outcome` (row tone) = fallback-model/index.ts:665-765

mod catalog;
mod cron;
mod detail;
mod outcome;
mod read_context;
#[cfg(test)]
mod read_context_tests;
mod run_label;
#[cfg(test)]
mod tests;

pub use catalog::tool_title_with_args;
pub use cron::{CronRowTitle, cron_row_title_key};
pub use detail::{
    count_label, elide_data_urls, read_result_lines, reasoning_snippet, result_record,
    technical_trace, tool_detail_text, tool_image_url,
};
pub use outcome::{ToolOutcome, is_left_out, outcome_unknown, tool_outcome};
pub(super) use read_context::ReadCalls;
pub use run_label::{tool_arg_text, tool_run_label};

const SILENT_HEADS: &[&str] = &[
    "cd", "pushd", "popd", "export", "set", "unset", "source", ".", "true", "false", ":",
];
const PIPE_TAIL_HEADS: &[&str] = &["head", "tail", "wc", "sort", "uniq"];

fn basename(head: &str) -> &str {
    match head.rsplit('/').next() {
        Some(s) if !s.is_empty() => s,
        _ => head,
    }
}

/// summarize-command.ts:13-56 — split on `&&`, `||`, `;`, newline (not pipe), quote-aware.
fn split_compound_command(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut segments = Vec::new();
    let mut buf = String::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            buf.push(ch);
            if ch == q && (i == 0 || chars[i - 1] != '\\') {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            buf.push(ch);
            i += 1;
            continue;
        }
        let two = i + 1 < chars.len()
            && ((ch == '&' && chars[i + 1] == '&') || (ch == '|' && chars[i + 1] == '|'));
        if two || ch == ';' || ch == '\n' {
            segments.push(std::mem::take(&mut buf));
            i += if two { 2 } else { 1 };
            continue;
        }
        buf.push(ch);
        i += 1;
    }
    segments.push(buf);
    segments
        .into_iter()
        .map(|s| strip_pipe_tail(s.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// summarize-command.ts:58-98
fn split_words(segment: &str) -> Vec<String> {
    let chars: Vec<char> = segment.chars().collect();
    let mut words = Vec::new();
    let mut buf = String::new();
    let mut quote: Option<char> = None;
    for (i, &ch) in chars.iter().enumerate() {
        if let Some(q) = quote {
            buf.push(ch);
            if ch == q && (i == 0 || chars[i - 1] != '\\') {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            buf.push(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !buf.is_empty() {
                words.push(std::mem::take(&mut buf));
            }
            continue;
        }
        buf.push(ch);
    }
    if !buf.is_empty() {
        words.push(buf);
    }
    words
}

/// `/^[A-Za-z_]\w*=/`
fn is_env_assignment(token: &str) -> bool {
    let mut it = token.chars();
    match it.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    for c in it {
        if c == '=' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
    }
    false
}

/// summarize-command.ts:100-110
fn head_word(segment: &str) -> String {
    let tokens = split_words(segment);
    let mut index = 0;
    while index < tokens.len() && is_env_assignment(&tokens[index]) {
        index += 1;
    }
    basename(tokens.get(index).map(String::as_str).unwrap_or("")).to_owned()
}

/// summarize-command.ts:112-127
fn strip_pipe_tail(segment: &str) -> String {
    let words = split_words(segment);
    let mut out: Vec<&str> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if word == "|"
            && PIPE_TAIL_HEADS.contains(&basename(
                words.get(i + 1).map(String::as_str).unwrap_or(""),
            ))
        {
            break;
        }
        out.push(word);
    }
    out.join(" ").trim().to_owned()
}

fn digits_then(word: &str) -> &str {
    word.trim_start_matches(|c: char| c.is_ascii_digit())
}

/// summarize-command.ts:129-149
fn clean_segment(segment: &str) -> String {
    let words = split_words(segment);
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = words[i].as_str();
        let rest = digits_then(word);
        // /^\d*(?:>>?|<)$/
        if matches!(rest, ">" | ">>" | "<") {
            i += 2;
            continue;
        }
        // /^\d*(?:>&|<&)\d+$/
        if let Some(tail) = rest.strip_prefix(">&").or_else(|| rest.strip_prefix("<&"))
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
        {
            i += 1;
            continue;
        }
        out.push(word);
        i += 1;
    }
    out.join(" ").trim().to_owned()
}

/// summarize-command.ts:151-163 — `/-{2,}|_exit=|(?:^|\s|=)\$[?{]|PIPESTATUS/`
fn is_boundary_echo(segment: &str) -> bool {
    let words = split_words(segment);
    if basename(words.first().map(String::as_str).unwrap_or("")) != "echo" {
        return false;
    }
    let rest = words[1..].join(" ");
    if rest.contains("--") || rest.contains("_exit=") || rest.contains("PIPESTATUS") {
        return true;
    }
    let chars: Vec<char> = rest.chars().collect();
    for i in 0..chars.len() {
        if chars[i] == '$'
            && matches!(chars.get(i + 1), Some('?' | '{'))
            && (i == 0 || chars[i - 1].is_whitespace() || chars[i - 1] == '=')
        {
            return true;
        }
    }
    false
}

/// summarize-command.ts:165-215
pub fn summarize_shell_command(raw: &str) -> String {
    let original = raw.trim();
    if original.is_empty() {
        return String::new();
    }
    let segments = split_compound_command(original);
    if segments.len() <= 1 {
        let cleaned = clean_segment(original);
        return if cleaned.is_empty() {
            original.to_owned()
        } else {
            cleaned
        };
    }
    let core: Vec<String> = segments
        .iter()
        .map(|s| clean_segment(s))
        .filter(|s| {
            !s.is_empty() && !SILENT_HEADS.contains(&head_word(s).as_str()) && !is_boundary_echo(s)
        })
        .collect();
    match core.len() {
        0 => original.to_owned(),
        1 => core[0].clone(),
        n => format!(
            "{} + {} {}",
            core[0],
            n - 1,
            if n == 2 { "command" } else { "commands" }
        ),
    }
}

/// format.ts:27-51 compactPreview for a string value.
pub fn compact_preview(value: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > max {
        let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        line
    }
}

/// format.ts:159-186
pub fn format_duration_seconds(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0. {
        return String::new();
    }
    if seconds < 1. {
        let ms = ((seconds * 1000.).round() as u64).max(1);
        return format!("{ms}ms");
    }
    if seconds < 60. {
        return if seconds >= 10. {
            format!("{:.0}s", seconds)
        } else {
            format!("{:.1}s", seconds)
        };
    }
    let whole = seconds.round() as u64;
    let minutes = whole / 60;
    let rem = whole % 60;
    if minutes < 60 {
        return if rem > 0 {
            format!("{minutes}m {rem}s")
        } else {
            format!("{minutes}m")
        };
    }
    let hours = minutes / 60;
    let rem_m = minutes % 60;
    if rem_m > 0 {
        format!("{hours}h {rem_m}m")
    } else {
        format!("{hours}h")
    }
}

/// Canonical tool name (`TOOL_ALIASES` in `fallback-model/index.ts`).
pub fn canonical_tool_name(name: &str) -> &str {
    match name.trim() {
        "cronjob_manage" => "cronjob",
        other => other,
    }
}

/// Hermes Desktop tool icon key (resolved via `wings-icons` in UI crates).
pub fn tool_icon_key(name: &str) -> Option<&'static str> {
    Some(match canonical_tool_name(name) {
        "browser_take_screenshot" | "image_generate" => "image",
        "clarify" => "circle-question",
        "cronjob" => "date-time",
        "todo" => "tools",
        "edit_file" | "patch" | "write_file" => "pencil",
        "execute_code" | "terminal" => "terminal",
        "list_files" | "read_file" => "file",
        "memory" => "lightbulb",
        "search_files" | "session_search_recall" | "web_search" => "search",
        "vision_analyze" => "eye",
        n if n.starts_with("browser_") || n.starts_with("web_") => "globe",
        _ => return None,
    })
}

pub(super) fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

const TOOL_PREFIXES: &[(&str, &str)] = &[("browser_", "Browser"), ("web_", "Web")];

/// fallback-model/index.ts:236-240
fn title_words(raw: &str) -> String {
    raw.split('_')
        .filter(|s| !s.is_empty())
        .map(capitalize)
        .collect::<Vec<_>>()
        .join(" ")
}

/// toolMeta (fallback-model/index.ts:247-279): (done, pending, pendingAction).
fn tool_meta(name: &str) -> (String, String, String) {
    let name = canonical_tool_name(name);
    if name.is_empty() {
        return ("Tool".into(), "Running tool".into(), "Running".into());
    }
    if let Some((d, p, a)) = catalog::catalog_title(name) {
        return (d.into(), p.into(), a.into());
    }
    for &(prefix, label) in TOOL_PREFIXES {
        if let Some(rest) = name.strip_prefix(prefix) {
            let action = title_words(rest);
            return if action.is_empty() {
                (
                    label.into(),
                    format!("Running {}", label.to_lowercase()),
                    "Running".into(),
                )
            } else {
                (
                    format!("{label} {action}"),
                    format!("Running {} {}", label.to_lowercase(), action.to_lowercase()),
                    "Running".into(),
                )
            };
        }
    }
    let words = title_words(name);
    let action = if words.is_empty() {
        name.to_owned()
    } else {
        words
    };
    (
        action.clone(),
        format!("Running {}", action.to_lowercase()),
        "Running".into(),
    )
}

/// The title a running tool shows in chat status lists (its catalog `pending` title).
pub fn tool_present_title(name: &str) -> String {
    tool_meta(name).1
}

/// The status line's word for a call the model is still drafting
/// (run-summary.ts:48-118 `toolPresentVerb`).
pub fn tool_present_verb(name: &str) -> &'static str {
    match name.trim() {
        "skill_view" => "Loading skill",
        "edit_file" | "patch" | "write_file" => "Editing",
        "browser_navigate" => "Opening",
        "delegate_task" => "Delegating",
        "execute_code" | "terminal" => "Running",
        "list_files" | "read_file" | "search_files" => "Exploring",
        "session_search_recall" | "web_search" => "Searching",
        "vision_analyze" => "Analyzing",
        "web_extract" => "Reading",
        n if n.starts_with("browser_") => "Performing",
        _ => "Using",
    }
}

/// Everything Desktop's title rules read from a call's args and result.
#[derive(Clone, Debug, Default)]
pub struct TitleInput<'a> {
    pub name: &'a str,
    pub done: bool,
    pub command: Option<&'a str>,
    pub context: &'a str,
    pub path: Option<&'a str>,
    pub offset: Option<i64>,
    pub limit: Option<i64>,
    /// First and last `N|` line numbers of a read_file result's content.
    pub result_lines: Option<(u64, u64)>,
    pub query: Option<&'a str>,
    pub url: Option<&'a str>,
    pub code: Option<&'a str>,
}

/// A row title split the way Desktop styles it: `verb` (the action word) and `subject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTitle {
    pub title: String,
    pub verb: String,
    pub subject: String,
}

pub(super) fn parts(title: String, verb: &str) -> ToolTitle {
    let verb = verb.trim();
    let trimmed = title.trim();
    if !verb.is_empty()
        && let Some(rest) = trimmed.strip_prefix(verb)
        && rest.starts_with(char::is_whitespace)
    {
        let subject = rest.trim();
        if !subject.is_empty() {
            return ToolTitle {
                verb: verb.to_owned(),
                subject: subject.to_owned(),
                title: trimmed.to_owned(),
            };
        }
    }
    let owned = trimmed.to_owned();
    ToolTitle {
        verb: String::new(),
        subject: owned.clone(),
        title: owned,
    }
}

fn strip_leading_phrase<'a>(text: &'a str, phrase: &str) -> Option<&'a str> {
    let mut t_chars = text.chars();
    for p in phrase.chars() {
        let t = t_chars.next()?;
        if !t.to_lowercase().eq(p.to_lowercase()) {
            return None;
        }
    }
    let rest = t_chars.as_str();
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim_start())
}

/// fallback-model/index.ts:1364-1374 (extended for multi-word actions and exact matches).
fn without_leading_action(value: &str, action: &str) -> String {
    let verb = action.trim();
    let text = value.trim_start();
    if verb.is_empty() {
        return value.to_owned();
    }
    strip_leading_phrase(text, verb)
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_owned())
}

fn file_basename(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let normalized = normalized.trim();
    normalized
        .split('/')
        .rfind(|s| !s.is_empty())
        .unwrap_or(normalized)
        .to_owned()
}

/// fallback-model/index.ts:89-120
fn read_file_line_label(input: &TitleInput) -> String {
    if input.offset.is_none() && input.limit.is_none() {
        return String::new();
    }
    if let Some(offset) = input.offset.filter(|&o| o > 0) {
        return match input.limit {
            Some(limit) if limit > 1 => {
                format!("L{offset}-{}", offset.saturating_add(limit - 1))
            }
            _ => format!("L{offset}"),
        };
    }
    match input.result_lines {
        Some((a, b)) if a == b => format!("L{a}"),
        Some((a, b)) => format!("L{a}-{b}"),
        None => String::new(),
    }
}

fn hostname_of(value: &str) -> String {
    let Ok(parsed) = url::Url::parse(value) else {
        return value.to_owned();
    };
    let Some(host) = parsed.host_str() else {
        return value.to_owned();
    };
    let path = parsed.path();
    if path.is_empty() || path == "/" {
        host.to_owned()
    } else {
        format!("{host}{path}")
    }
}

pub(super) fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// format.ts:12-26 `browserExecStepLabel` — leading `# …` comment line, UTF-8-safe char clamp.
pub fn browser_exec_step_label(code: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let first = code.trim().split('\n').next()?.trim();
    let label = first.strip_prefix('#')?.trim_start_matches('#').trim();
    if label.is_empty() {
        return None;
    }
    Some(if label.chars().count() > max_chars {
        let mut out: String = label.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    } else {
        label.to_owned()
    })
}

/// buildToolView's title (fallback-model/index.ts:1506-1531 + dynamicTitle :1376-1492).
pub fn tool_title(input: &TitleInput) -> ToolTitle {
    let (done_t, pending_t, pending_action) = tool_meta(input.name);
    let pending = !input.done;
    let verb =
        |gerund: &str, past: &str| -> String { if pending { gerund.into() } else { past.into() } };
    let fallback = || {
        if pending {
            parts(pending_t.clone(), &pending_action)
        } else {
            // Completed titles carry no action split (titlePartsFromAction with no action).
            let d = done_t.clone();
            let first = d.split(' ').next().unwrap_or("").to_owned();
            parts(d, &first)
        }
    };
    let titled = |action: &str, target: &str| {
        let target = target.trim();
        if target.is_empty() {
            fallback()
        } else {
            parts(format!("{action} {target}"), action)
        }
    };
    match input.name {
        "web_extract" => match non_empty_trimmed(input.url) {
            Some(url) => titled(&verb("Reading", "Read"), &hostname_of(url)),
            None => fallback(),
        },
        "browser_navigate" => match non_empty_trimmed(input.url) {
            Some(url) => titled(&verb("Opening", "Opened"), &hostname_of(url)),
            None => fallback(),
        },
        "web_search" => match non_empty_trimmed(input.query)
            .or_else(|| non_empty_trimmed(Some(input.context)))
        {
            Some(q) => titled(
                &verb("Searching", "Searched"),
                &format!("“{}”", compact_preview(q, 48)),
            ),
            None => fallback(),
        },
        "read_file" => {
            let action = verb("Reading", "Read");
            // The inherited preview is a literal target, not an action-prefixed title.
            if let Some(ctx) = non_empty_trimmed(Some(input.context)) {
                return titled(&action, ctx);
            }
            let target = if let Some(path) = non_empty_trimmed(input.path) {
                [file_basename(path), read_file_line_label(input)]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                String::new()
            };
            // A basename can itself start with spaces after the last separator.
            if target.trim().is_empty() {
                fallback()
            } else {
                ToolTitle {
                    title: format!("{action} {target}"),
                    verb: action,
                    subject: target,
                }
            }
        }
        "terminal" | "execute_code" => {
            let explicit =
                non_empty_trimmed(input.command).or_else(|| non_empty_trimmed(input.code));
            let Some(command) = explicit.or_else(|| non_empty_trimmed(Some(input.context))) else {
                return fallback();
            };
            let action = if input.name == "execute_code" {
                verb("Scripting", "Ran code")
            } else {
                verb("Running", "Ran")
            };
            let mut summary = without_leading_action(
                &compact_preview(&summarize_shell_command(command), 160),
                &action,
            );
            if explicit.is_none() && !pending {
                let pending_verb = if input.name == "execute_code" {
                    "Scripting"
                } else {
                    "Running"
                };
                summary = without_leading_action(&summary, pending_verb);
            }
            titled(&action, &summary)
        }
        "browser_exec" => input
            .code
            .and_then(|code| browser_exec_step_label(code, 80))
            .map_or_else(fallback, |label| parts(label, "")),
        // Desktop skill-activity.ts:16-40 (en.ts:5060-5071).
        "skill_view" => {
            let file = non_empty_trimmed(input.path);
            let label = if file.is_some() {
                verb("Reading skill resource", "Read skill resource")
            } else {
                verb("Loading skill", "Loaded skill")
            };
            let ctx = non_empty_trimmed(Some(input.context));
            let target = match (ctx, file) {
                (Some(c), Some(f)) if c.contains('→') || c == f => compact_preview(c, 80),
                (Some(c), Some(f)) => compact_preview(&format!("{c} → {f}"), 80),
                (Some(c), None) | (None, Some(c)) => compact_preview(c, 80),
                (None, None) => String::new(),
            };
            if target.is_empty() {
                fallback()
            } else {
                parts(format!("{label}: {target}"), "")
            }
        }
        "skills_list" => match non_empty_trimmed(Some(input.context)) {
            Some(ctx) => {
                let base = if pending { &pending_t } else { &done_t };
                parts(format!("{base}: {}", compact_preview(ctx, 80)), "")
            }
            None => fallback(),
        },
        "edit_file" | "patch" | "write_file" => match non_empty_trimmed(input.path) {
            Some(p) => parts(file_basename(p), ""),
            None => fallback(),
        },
        _ => fallback(),
    }
}

// ---- result counts (fallback-model/index.ts:284-560) ----
