//! Low-level JSON parsing and formatting helpers for [`crate::fixture_loader`].
use serde_json::Value;
use std::collections::HashMap;
use wings_composer::model::{ComposerState, EffortLevel, EffortOption, ModelOption};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_overview::model::RoutineRowModel;
use wings_protocol::chat_items::{DisplayStatus, extract_chat_items};
use wings_protocol::core::ApprovalFacts;
use wings_protocol::core::model_label::{display_model_name, picker_provider_display_name};
use wings_protocol::core::status_stack::{BackgroundState, StatusStack};
use wings_protocol::core::tool_title::{self as tt, count_label};
use wings_protocol::link_previews::{
    GitHubPrPreview, LinearIssuePreview, parse_github_pr_url, parse_linear_issue_url,
};
use wings_protocol::sidebar_model::{SessionDotState, SidebarSession};
use wings_shell::model::{CommandItem, NavDestination};
use wings_sidebar::model::ChatRowModel;
use wings_transcript::format_short_relative_time as rel_time;
use wings_transcript::model::{
    ApprovalCardModel, MessageAttachment, MessageRole, ToolCallItem, ToolCallStatus,
    TranscriptMessage,
};

use crate::fixture_loader::{ModelSpec, SessionRecord};
use crate::live_project_rows::format_workspace_branch;

/// Default visible model cap per provider when `featured_models` is empty (`model-visibility.ts:17`).
pub(crate) const DEFAULT_VISIBLE_PER_PROVIDER: usize = 50;

const DEFAULT_STARTER_PROMPTS: [&str; 3] = [
    "Summarize the active workspace changes",
    "Review open pull requests and linked issues",
    "Run verification checks on the current branch",
];

pub(crate) fn row_from_session(
    session: &SidebarSession,
    dots: &HashMap<String, SessionDotState>,
    ref_epoch_s: i64,
) -> ChatRowModel {
    let dot = dots.get(&session.id).copied().unwrap_or(if session.unread {
        SessionDotState::Unread
    } else {
        SessionDotState::Idle
    });
    ChatRowModel::from_session(
        session,
        dot,
        format_relative_time(session.recency(), ref_epoch_s),
        session.parent_session_id.is_some(),
        false,
    )
}

pub(crate) fn parse_live_dots(root: &Value) -> HashMap<String, SessionDotState> {
    let mut dots = HashMap::new();
    for entry in root["live_sessions"].as_array().into_iter().flatten() {
        let id = entry["id"]
            .as_str()
            .or_else(|| entry["stored_session_id"].as_str());
        let state = match entry["status"].as_str().unwrap_or("") {
            "working" => SessionDotState::Working,
            "delegating" => SessionDotState::Delegating,
            "stalled" => SessionDotState::Stalled,
            "needs_input" | "needs-input" => SessionDotState::NeedsInput,
            "background" => SessionDotState::Background,
            _ if entry["running"].as_bool() == Some(true) => SessionDotState::Working,
            _ => SessionDotState::Idle,
        };
        if let Some(id) = id.filter(|_| state != SessionDotState::Idle) {
            dots.insert(id.to_owned(), state);
        }
    }
    for entry in root["live_work_roster"].as_array().into_iter().flatten() {
        if let Some(id) = entry["session_id"]
            .as_str()
            .filter(|_| entry["background"].as_u64().unwrap_or(0) > 0)
        {
            dots.entry(id.to_owned())
                .or_insert(SessionDotState::Background);
        }
    }
    dots
}

/// Counts running background tasks per `session_id` (`mock_gateway.mjs:3282-3297`).
pub(crate) fn parse_background_task_counts(root: &Value) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    let sid_of: fn(&Value) -> Option<&str> = |v| v["session_id"].as_str().filter(|s| !s.is_empty());
    let has_id = |p: &Value, k| p[k].as_str().is_some_and(|s| !s.trim().is_empty());
    if let Some(procs) = root.get("processes").and_then(Value::as_array) {
        let mut by: HashMap<&str, Vec<Value>> = HashMap::new();
        for (sid, p) in procs.iter().filter_map(|p| Some((sid_of(p)?, p))) {
            let mut row = p.clone();
            if has_id(p, "process_id") || has_id(p, "id") {
                row.as_object_mut().and_then(|o| o.remove("session_id"));
            }
            by.entry(sid).or_default().push(row);
        }
        for (sid, rows) in by {
            let mut st = StatusStack::default();
            st.apply_process_list(&Value::Array(rows));
            st.background
                .retain(|p| p.state == BackgroundState::Running);
            out.insert(sid.to_owned(), st.background.len());
        }
    } else {
        for e in root["live_work_roster"].as_array().into_iter().flatten() {
            if let (Some(s), Some(v)) = (sid_of(e), e["background"].as_u64()) {
                let slot = out.entry(s.to_owned()).or_default();
                *slot = slot.saturating_add(usize::try_from(v).unwrap_or(usize::MAX));
            }
        }
    }
    out.retain(|_, n| *n > 0);
    out
}
pub(crate) fn parse_display_statuses(root: &Value) -> HashMap<String, DisplayStatus> {
    root["display_status"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(p, v)| Some((p.clone(), serde_json::from_value(v.clone()).ok()?)))
        .collect()
}

pub(crate) fn parse_routines(root: &Value) -> HashMap<String, Vec<RoutineRowModel>> {
    let mut out: HashMap<String, Vec<RoutineRowModel>> = HashMap::new();
    if let Some(list) = root["routines"].as_array() {
        for entry in list {
            let profile = entry["profile"].as_str().unwrap_or("default").to_owned();
            let id = entry["id"].as_str().unwrap_or("routine").to_owned();
            let name = entry["name"].as_str().unwrap_or(&id).to_owned();
            let schedule_label = entry["schedule_display"]
                .as_str()
                .unwrap_or("Scheduled")
                .to_owned();
            let enabled = entry["enabled"].as_bool().unwrap_or(true);
            let failed = entry["failure_streak"].as_u64().unwrap_or(0) > 0
                || entry["last_status"].as_str() == Some("error");
            let last_run_label = entry["last_status"].as_str().map(|s| format!("Last: {s}"));
            out.entry(profile).or_default().push(RoutineRowModel {
                id,
                name,
                schedule_label,
                enabled,
                last_run_label,
                failed,
                overdue: false,
                result: crate::notif_items::routine_result(entry),
            });
        }
    }
    out
}
pub(crate) fn parse_pr_previews(root: &Value, ref_s: i64) -> HashMap<String, GitHubPrPreview> {
    let mut out = HashMap::new();
    for (k, v) in root["github_prs"].as_object().into_iter().flatten() {
        if let Ok(mut p) = serde_json::from_value::<GitHubPrPreview>(v.clone()) {
            p.updated_at = rel_time(&p.updated_at, ref_s).unwrap_or(p.updated_at);
            if let Some(parsed) = parse_github_pr_url(&p.url) {
                out.insert(parsed.key(), p.clone());
            }
            out.insert(k.clone(), p);
        }
    }
    out
}
pub(crate) fn parse_linear_previews(r: &Value, ref_s: i64) -> HashMap<String, LinearIssuePreview> {
    let mut out = HashMap::new();
    for (k, v) in r["linear_issues"].as_object().into_iter().flatten() {
        if let Ok(mut p) = serde_json::from_value::<LinearIssuePreview>(v.clone()) {
            p.updated_at = rel_time(&p.updated_at, ref_s).unwrap_or(p.updated_at);
            if let Some(parsed) = parse_linear_issue_url(&p.url) {
                out.insert(parsed.key(), p.clone());
            }
            out.insert(k.clone(), p);
        }
    }
    out
}
#[cfg(test)]
pub(crate) fn parse_models(root: &Value) -> (String, Vec<ModelOption>, HashMap<String, ModelSpec>) {
    parse_models_full(root, &mut Vec::new())
}
pub(crate) fn parse_models_full(
    root: &Value,
    searchable: &mut Vec<ModelOption>,
) -> (String, Vec<ModelOption>, HashMap<String, ModelSpec>) {
    let models = &root["models"];
    let default_id = models["model"]
        .as_str()
        .unwrap_or("mock-reasoning-pro")
        .to_owned();
    let default_provider = models["provider"].as_str().map(str::trim);
    let (mut list, mut specs) = (Vec::new(), HashMap::new());
    searchable.clear();
    if let Some(providers) = models["providers"].as_array() {
        for provider in providers {
            let slug = provider["slug"].as_str().unwrap_or("default");
            let provider_name = provider["name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| picker_provider_display_name(slug).to_owned());
            let featured: Vec<&str> = provider["featured_models"]
                .as_array()
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let caps = &provider["capabilities"];
            let provider_matches_default =
                default_provider.is_none_or(|p| p.is_empty() || p.eq_ignore_ascii_case(slug));
            let mut default_visible = 0usize;
            if let Some(model_ids) = provider["models"].as_array() {
                for id_val in model_ids {
                    let Some(id) = id_val.as_str() else {
                        continue;
                    };
                    let cap = &caps[id];
                    let ctx = cap["context_window"].as_u64();
                    let effort_levels: Vec<EffortLevel> = cap["reasoning_efforts"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .filter_map(EffortLevel::from_wire)
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut options = Vec::new();
                    if cap["reasoning"].as_bool() == Some(true)
                        || cap["can_disable_reasoning"].as_bool() == Some(true)
                    {
                        options.push(EffortOption::Thinking(true));
                    }
                    if cap["fast"].as_bool() == Some(true) {
                        options.push(EffortOption::Fast(false));
                    }
                    if cap["ultrafast"].as_bool() == Some(true) {
                        options.push(EffortOption::Ultrafast(false));
                    }
                    specs.insert(
                        id.to_owned(),
                        ModelSpec {
                            effort_levels,
                            options,
                            context_window: ctx,
                        },
                    );
                    let is_active = id == default_id && provider_matches_default;
                    // 519585b model-visibility.ts:17,241-245 & model-catalog-menu.tsx:1441-1451
                    let visible = if featured.is_empty() {
                        default_visible += 1;
                        default_visible <= DEFAULT_VISIBLE_PER_PROVIDER
                    } else {
                        featured.contains(&id)
                    };
                    let opt = ModelOption {
                        id: id.to_owned(),
                        display_name: friendly_model_name(id),
                        provider: provider_name.clone(),
                        context_label: ctx.map(format_context_window).unwrap_or_default(),
                        is_selected: is_active,
                        badge: None,
                    };
                    if visible || is_active {
                        list.push(opt.clone());
                    }
                    searchable.push(opt);
                }
            }
        }
    }
    if searchable.len() <= list.len() {
        searchable.clear();
    }
    (default_id, list, specs)
}
pub(crate) fn build_session_records(
    root: &Value,
    raw_sessions: &[Value],
    ref_epoch_s: i64,
) -> HashMap<String, SessionRecord> {
    let messages_map = root["messages"].as_object();
    let approvals_map = root["pending_approvals"].as_object();
    let mut out = HashMap::with_capacity(raw_sessions.len());

    for raw in raw_sessions {
        let Some(id) = raw["id"].as_str() else {
            continue;
        };
        let profile = raw["profile"].as_str().unwrap_or("default").to_owned();
        let title = raw["title"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Untitled chat")
            .to_owned();
        let model = raw["model"].as_str().map(str::to_owned);
        let started_at = raw["started_at"]
            .as_i64()
            .or_else(|| raw["started_at"].as_f64().map(|t| t as i64));
        let raw_msgs = messages_map
            .and_then(|m| m.get(id))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let items = extract_chat_items(id, raw_msgs);
        let mut messages = convert_messages(raw_msgs, model.as_deref(), ref_epoch_s);
        if let Some(approval) = approvals_map.and_then(|m| m.get(id)).map(parse_approval) {
            attach_approval(&mut messages, approval);
        }
        let in_repo = raw.get("git_repo_root").is_none_or(|v| tstr(v).is_some());
        let br = raw["git_branch"].as_str();
        out.insert(
            id.to_owned(),
            SessionRecord {
                id: id.to_owned(),
                profile,
                title,
                cwd: raw["cwd"].as_str().map(str::to_owned),
                git_branch: in_repo.then(|| format_workspace_branch(br)).flatten(),
                model,
                started_at,
                input_tokens: raw["input_tokens"].as_u64(),
                output_tokens: raw["output_tokens"].as_u64(),
                messages,
                items,
            },
        );
    }
    out
}
fn convert_messages(
    raw_msgs: &[Value],
    model: Option<&str>,
    ref_epoch_s: i64,
) -> Vec<TranscriptMessage> {
    let mut out: Vec<TranscriptMessage> = Vec::new();
    set_fixture_reference_epoch_s(ref_epoch_s);
    let model_label = model.map(friendly_model_name);

    for (idx, msg) in raw_msgs.iter().enumerate() {
        let role_str = msg["role"].as_str().unwrap_or("assistant");
        if role_str == "tool" {
            fold_tool_result(&mut out, msg);
            continue;
        }
        let id = msg["id"]
            .as_i64()
            .map(|n| n.to_string())
            .or_else(|| msg["id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("msg-{idx}"));
        let created_at_ms = msg["timestamp"].as_f64().and_then(epoch_ms);
        let completed_at_ms = hover_time::fixture_completed_ms(msg);
        let timestamp = format_msg_hover_time(completed_at_ms.or(created_at_ms), ref_epoch_s);
        let role = match role_str {
            "user" => MessageRole::User,
            "system" => MessageRole::System,
            _ => MessageRole::Assistant,
        };
        let (content, media_attachments) =
            extract_content_and_attachments(&msg["content"], role != MessageRole::User);
        let attachments = if role == MessageRole::User {
            parse_user_attachment_refs(msg)
        } else {
            media_attachments
        };
        let tool_calls = msg["tool_calls"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, tc)| parse_tool_call(tc, i))
                    .collect()
            })
            .unwrap_or_default();
        let reasoning_summary = msg["reasoning_summary"]
            .as_str()
            .or_else(|| msg["reasoning"].as_str())
            .map(str::to_owned);

        out.push(TranscriptMessage {
            id,
            role,
            content,
            timestamp,
            created_at_ms,
            completed_at_ms,
            model_label: (role == MessageRole::Assistant)
                .then(|| model_label.clone())
                .flatten(),
            reasoning_summary,
            tool_calls,
            attachments,
            ..TranscriptMessage::default()
        });
    }
    out
}
/// Reads user-message attachments strictly from `metadata.custom.attachmentRefs`
/// when it is an array of strings (`519585b` `user-message.tsx:606-610`,
/// `thread/content.ts:49-55`).
fn parse_user_attachment_refs(msg: &Value) -> Vec<MessageAttachment> {
    let Some(arr) = msg["metadata"]["custom"]["attachmentRefs"].as_array() else {
        return Vec::new();
    };
    if !arr.iter().all(Value::is_string) {
        return Vec::new();
    }
    arr.iter()
        .filter_map(Value::as_str)
        .enumerate()
        .filter_map(|(idx, raw)| {
            let trimmed = raw.trim();
            let (is_image, target) = if let Some(rest) = trimmed.strip_prefix("@image:") {
                (true, rest)
            } else if let Some(rest) = trimmed.strip_prefix("@file:") {
                (false, rest)
            } else {
                (trimmed.starts_with("data:image/"), trimmed)
            };
            let cleaned = target.trim().trim_matches(['`', '"', '\'']);
            if cleaned.is_empty() {
                return None;
            }
            let label = if cleaned.starts_with("data:image/") {
                "image".to_owned()
            } else {
                short_path_tail(cleaned)
            };
            let badge = label
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_uppercase())
                .filter(|ext| ext.len() <= 5);
            Some(MessageAttachment {
                id: format!("att-{idx}"),
                label,
                badge,
                is_image,
            })
        })
        .collect()
}
fn extract_content_and_attachments(
    content: &Value,
    include_media_parts: bool,
) -> (String, Vec<MessageAttachment>) {
    if let Some(text) = content.as_str() {
        return (text.to_owned(), Vec::new());
    }
    let Some(parts) = content.as_array() else {
        return (String::new(), Vec::new());
    };
    let mut texts = Vec::new();
    let mut attachments = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        match part["type"].as_str().unwrap_or("") {
            "text" => {
                if let Some(t) = part["text"].as_str()
                    && !t.is_empty()
                {
                    texts.push(t);
                }
            }
            "image_url" | "file" if include_media_parts => {
                let meta = &part["metadata"];
                let label = meta["filename"]
                    .as_str()
                    .or_else(|| meta["path"].as_str().map(short_path_tail_str))
                    .unwrap_or("attachment")
                    .to_owned();
                let is_image = part["type"].as_str() == Some("image_url")
                    || meta["mime_type"]
                        .as_str()
                        .is_some_and(|m| m.starts_with("image/"));
                let badge = label
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_uppercase())
                    .filter(|ext| ext.len() <= 5);
                attachments.push(MessageAttachment {
                    id: format!("att-{idx}"),
                    label,
                    badge,
                    is_image,
                });
            }
            _ => {}
        }
    }
    (texts.join("\n"), attachments)
}
fn read_title(args: &Value, result: Option<&Value>) -> String {
    let first = |keys: &[&str]| keys.iter().find_map(|k| tstr(&args[*k]));
    tt::tool_title(&tt::TitleInput {
        name: "read_file",
        done: true,
        context: first(&["context", "preview"]).unwrap_or_default(),
        path: first(&["path", "file", "filepath"]),
        offset: args["offset"].as_i64(),
        limit: args["limit"].as_i64(),
        result_lines: result
            .and_then(|v| tstr(&v["content"]))
            .and_then(tt::read_result_lines),
        ..Default::default()
    })
    .title
}
fn parse_tool_call(tc: &Value, idx: usize) -> ToolCallItem {
    let id = tc["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("tool-{idx}"));
    let func = &tc["function"];
    let name = func["name"]
        .as_str()
        .or_else(|| tc["name"].as_str())
        .unwrap_or("tool")
        .to_owned();
    let raw = &func["arguments"];
    let parsed = raw
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    if name == "read_file" {
        let args = parsed.as_ref().unwrap_or(raw);
        return ToolCallItem {
            id,
            name,
            title: read_title(args, None),
            args_json: args.is_object().then(|| args.to_string()),
            ..ToolCallItem::default()
        };
    }
    let subtitle = parsed.and_then(|args| {
        args["path"]
            .as_str()
            .or_else(|| args["command"].as_str())
            .map(short_path_tail)
    });
    let title = match name.as_str() {
        "clarify" => wings_i18n::generated::strings::ASSISTANT_TOOL_TITLES_CLARIFY_DONE.to_owned(),
        other => format!("Ran {}", other.replace('_', " ")),
    };
    ToolCallItem {
        id,
        name,
        title,
        subtitle,
        ..ToolCallItem::default()
    }
}

fn fold_tool_result(messages: &mut [TranscriptMessage], msg: &Value) {
    let Some(call_id) = msg["tool_call_id"].as_str() else {
        return;
    };
    let raw = msg["content"].as_str().unwrap_or("");
    let is_error = msg["is_error"].as_bool().unwrap_or(false);
    let parsed = serde_json::from_str::<Value>(raw).ok();
    let summary_lines: Vec<String> = if let Some(parsed) = parsed.as_ref() {
        if let Some(body) = parsed["content"].as_str() {
            body.lines().take(6).map(str::to_owned).collect()
        } else if let Some(answers) = parsed["answers"].as_array() {
            answers
                .iter()
                .filter_map(|a| {
                    let (q, ans) = (a["question"].as_str()?, a["answer"].as_str()?);
                    Some(format!("{q} -> {ans}"))
                })
                .collect()
        } else {
            vec![raw.chars().take(160).collect()]
        }
    } else if !raw.is_empty() {
        raw.lines().take(6).map(str::to_owned).collect()
    } else {
        Vec::new()
    };
    let obj = parsed
        .as_ref()
        .or(Some(&msg["content"]))
        .filter(|v| v.is_object());
    for existing in messages.iter_mut().rev() {
        if let Some(tool) = existing.tool_calls.iter_mut().find(|t| t.id == call_id) {
            tool.status = if is_error {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Done
            };
            tool.count_label = (!is_error)
                .then(|| obj.and_then(|v| count_label(&tool.name, v)))
                .flatten();
            if tool.name == "read_file"
                && let Some(raw) = &tool.args_json
                && let Ok(args) = serde_json::from_str(raw)
            {
                tool.title = read_title(&args, obj);
            }
            tool.summary_lines = summary_lines;
            return;
        }
    }
}
fn parse_approval(val: &Value) -> ApprovalCardModel {
    let id = val["request_id"].as_str().unwrap_or("approval").to_owned();
    let mut data = val.clone();
    if data["choices"].is_null() {
        // The mock gateway offers everything when a scenario does not say.
        data["choices"] = serde_json::json!(["once", "session", "always", "deny"]);
    }
    ApprovalCardModel {
        id,
        facts: ApprovalFacts::from_payload(&data),
        ..ApprovalCardModel::default()
    }
}

fn attach_approval(messages: &mut Vec<TranscriptMessage>, approval: ApprovalCardModel) {
    if let Some(last) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::Assistant)
    {
        last.approval = Some(approval);
    } else {
        messages.push(TranscriptMessage {
            id: "approval-msg".to_owned(),
            role: MessageRole::Assistant,
            approval: Some(approval),
            ..TranscriptMessage::default()
        });
    }
}
// Desktop `28e866ada7` `command-palette/index.tsx:960-1169` (unchanged in `6ecdb1f`),
// keeping only commands backed by live handlers in `workspace_keys::run_command`.
const BASE_COMMANDS: &[(&str, &str, &str, Icon, &[&str])] = {
    use self::s::{
        COMMAND_CENTER_APPEARANCE as A, COMMAND_CENTER_CHANGE_THEME as SK,
        COMMAND_CENTER_COMMANDS as C, COMMAND_CENTER_GO_TO as G,
        COMMAND_CENTER_NAV_NEW_CHAT_TITLE as NW, COMMAND_CENTER_NAV_SETTINGS_TITLE as ST,
        KEYBINDS_ACTIONS_APPEARANCE_TOGGLE_MODE as MD,
        KEYBINDS_ACTIONS_VIEW_TOGGLE_PROFILE_RAIL as RL,
        KEYBINDS_ACTIONS_VIEW_TOGGLE_SIDEBAR as SB, SIMPLIFIED_AGENTS_LIBRARY as LB,
    };
    use self::{Icon as I, NavDestination as D};
    const MOD: &str = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    &[
        ("new-chat", NW, G, I::Plus, &[MOD, "N"]),
        ("open-settings", ST, G, I::SettingsAgent, &[MOD, ","]),
        ("open-market", D::Market.label(), G, I::Tools, &[]),
        ("open-library", LB, G, I::Package, &[]),
        ("open-routines", s::CRON_TITLE, G, I::Clock, &[]),
        ("toggle-sidebar", SB, C, I::SidebarLeft, &[MOD, "B"]),
        (
            "toggle-overview",
            "Toggle Overview",
            C,
            I::SidebarRight,
            &[MOD, "J"],
        ),
        ("toggle-rail", RL, C, I::Users, &[]),
        ("switch-skin", SK, A, I::Sparkle, &[]),
        ("toggle-theme", MD, A, I::Sun, &[]),
    ]
};
pub(crate) fn base_commands() -> Vec<CommandItem> {
    BASE_COMMANDS
        .iter()
        .map(|(id, label, category, icon, shortcut)| cmd(id, label, category, *icon, shortcut))
        .collect()
}
pub(crate) fn cmd(
    id: &str,
    label: &str,
    category: &str,
    icon: Icon,
    shortcut: &[&str],
) -> CommandItem {
    CommandItem {
        category: Some(category.to_owned()),
        icon: Some(icon),
        shortcut: shortcut.iter().map(|s| (*s).to_owned()).collect(),
        ..CommandItem::new(id, label)
    }
}

pub(crate) fn starter_prompts() -> Vec<String> {
    DEFAULT_STARTER_PROMPTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

pub(crate) fn friendly_model_name(model_id: &str) -> String {
    let rendered = display_model_name(model_id);
    if rendered.trim().is_empty() {
        model_id.to_owned()
    } else {
        rendered
    }
}

fn format_context_window(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn epoch_ms(t: f64) -> Option<i64> {
    let s = if t > 1e10 { 1.0 } else { 1000.0 };
    (t.is_finite() && t > 0.0).then(|| (t * s).round() as i64)
}

#[path = "hover_time_glue.rs"]
pub(crate) mod hover_time;
pub(crate) use hover_time::{
    format_msg_hover_time, register_time_formatters, set_fixture_reference_epoch_s,
};

pub(crate) fn epoch_ms_of(t: f64) -> Option<i64> {
    epoch_ms(t)
}

pub(crate) fn format_relative_time(epoch_s: f64, ref_epoch_s: i64) -> String {
    let Some(ms) = (ref_epoch_s > 0).then(|| epoch_ms(epoch_s)).flatten() else {
        return String::new();
    };
    let delta = ref_epoch_s.saturating_sub(ms / 1000).max(0);
    if delta < 60 {
        "now".to_owned()
    } else if delta < 3_600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3_600)
    } else {
        format!("{}d", delta / 86_400)
    }
}

/// Resolves landing `cwd` (`519585b` `use-gateway-boot.ts:888-901`).
pub(crate) fn parse_default_cwd(root: &Value, raw: &[Value], profile: &str) -> Option<String> {
    let (c, m) = (&root["config"], &root["meta"]);
    let cfg = [&c["terminal"]["cwd"], &c["cwd"], &m["default_cwd"]];
    if let Some(d) = cfg.into_iter().chain([&root["default_cwd"]]).find_map(tstr) {
        return Some(d.to_owned());
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in raw {
        if s["profile"].as_str().unwrap_or("default") == profile
            && tstr(&s["project_id"]).is_none()
            && let Some(d) = tstr(&s["cwd"])
        {
            *counts.entry(d).or_insert(0) += 1;
        }
    }
    let best = counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)));
    best.map(|(d, _)| d.to_owned())
}

fn tstr(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}
/// Applies idle landing workspace/branch labels (no branch without git metadata).
pub(crate) fn apply_idle_workspace(composer: &mut ComposerState, cwd: Option<&str>) {
    let tail = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(short_path_tail);
    composer.branch_label = None;
    composer.workspace_label = tail;
}

pub(crate) fn short_path_tail(path: &str) -> String {
    short_path_tail_str(path).to_owned()
}
fn short_path_tail_str(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}
#[cfg(test)]
#[path = "fixture_parse_cases.rs"]
mod cases;
#[cfg(test)]
#[path = "fixture_parse_tests.rs"]
mod tests;
