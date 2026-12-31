//! Transcript, tool, model/effort and status bar projection for [`crate::live_project`].
#[path = "sidebar_filter.rs"]
pub(crate) mod sidebar_filter;
#[path = "subagent_delegate_sync.rs"]
pub(crate) mod subagent_delegate_sync;
#[path = "resume_tool.rs"]
pub(crate) mod tool_row_rules;
use crate::fixture_loader::{LoadedAgent, LoadedWorkspace};
use crate::live_client::{LiveState, gateway_bridge_mode, redact_display_url};
use crate::{connection_glue, live_project::cache};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use tool_row_rules::{MAX_FULL_OUTPUT_BYTES, map_tool_rows, opens_on_diff, settled_title};
use wings_composer::model::{EffortLevel, EffortOption};
use wings_i18n::generated::strings;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::tool_title as tt;
use wings_protocol::core::{Client, Model, Phase, ReplyTo, ReplyToAuthor, Row, Tab};
use wings_protocol::sidebar_model::SessionDotState;
use wings_shell::frame::ShellFrame;
use wings_shell::model::StatusBarModel;
use wings_sidebar::model::SidebarState;
use wings_transcript::model::{
    ErrorCardItem, InteractiveToolCard, MessageAttachment, MessageRole, SetupBeatOption,
    ToolCallItem, ToolCallStatus, TranscriptMessage, TranscriptState, tool_image_attachment_id,
};
use wings_transcript::{ReplyTargetPreview, find_reply_target_index};
/// Returns `true` when `id` is a transient local `row-{key}` identifier produced by `project_rows`.
pub(crate) fn is_ephemeral_row_id(id: &str) -> bool {
    id.strip_prefix("row-")
        .is_some_and(|raw| raw.parse::<u64>().is_ok())
}
/// Resolves `r` against prior rows' durable database IDs (never ephemeral `row.key`),
/// falling back to a non-ephemeral `r.message_id` or a synthetic
/// `history-synthetic-reply-row-{row_id}` anchor.
pub(crate) fn project_reply_preview(
    r: &ReplyTo,
    prior: &[TranscriptMessage],
    durable_ids: &HashMap<u64, String>,
    ignore_ephemeral: bool,
) -> ReplyTargetPreview {
    let by_durable = r
        .row_id
        .filter(|&d| d > 0)
        .and_then(|d| durable_ids.get(&d))
        .filter(|mid| find_reply_target_index(prior, mid).is_some())
        .cloned();
    let (message_id, unavailable) = if let Some(mid) = by_durable {
        (mid, false)
    } else if let Some(mid) = r.message_id.as_deref().filter(|s| {
        !s.is_empty() && !((ignore_ephemeral || r.row_id.is_some()) && is_ephemeral_row_id(s))
    }) {
        (
            mid.to_owned(),
            find_reply_target_index(prior, mid).is_none(),
        )
    } else if let Some(dur) = r.row_id {
        (format!("history-synthetic-reply-row-{dur}"), true)
    } else {
        (String::new(), true)
    };
    let author = match r.author {
        ReplyToAuthor::Assistant => "assistant",
        ReplyToAuthor::User => "user",
    };
    ReplyTargetPreview {
        message_id,
        author: Some(author.to_owned()),
        excerpt: r.excerpt.clone(),
        unavailable,
    }
}
fn record_durable(row: &Row, msg_id: &str, durable_ids: &mut HashMap<u64, String>) {
    if let Some(dur) = row.durable_id.filter(|&d| d > 0) {
        durable_ids.entry(dur).or_insert_with(|| msg_id.to_owned());
    }
}
#[cfg(test)]
pub(crate) fn project_rows(rows: &[Row], now_epoch_s: i64) -> Vec<TranscriptMessage> {
    let mut out = Vec::with_capacity(rows.len());
    project_rows_onto(rows, 0, now_epoch_s, &mut out, &mut HashMap::new());
    out
}
/// Adds the messages of `rows[from..]` to `out`; `durable_ids` names those of stored rows.
pub(crate) fn project_rows_onto(
    rows: &[Row],
    from: usize,
    now_epoch_s: i64,
    out: &mut Vec<TranscriptMessage>,
    durable_ids: &mut HashMap<u64, String>,
) {
    let (before, rows) = rows.split_at(from);
    wings_ui::work::count(|w| w.rows_projected += rows.len() as u64);
    let mut made = crate::pictures::Made::since_prompt(before);
    // A finished prefix can end in silent tools or filtered thoughts. Recover their
    // wake, looking no further than the last prompt or assistant message we kept.
    let mut work_stretch = before
        .iter()
        .rev()
        .take_while(|r| !matches!(r.role, "user" | "assistant"))
        .find(|r| r.after_hidden_prompt)
        .map_or_else(|| out.last().map_or(0, |m| m.work_stretch), |r| r.key);
    for row in rows {
        made.read(row);
        if row.role == "user" {
            work_stretch = 0;
        } else if row.after_hidden_prompt {
            work_stretch = row.key;
        }
        let id = format!("row-{}", row.key);
        let completed_ms = row
            .completed_at_ms
            .or_else(|| row.completed_at.map(|s| s.saturating_mul(1_000)));
        let created_ms = row
            .created_at_ms
            .or_else(|| row.created_at.map(|s| s.saturating_mul(1_000)));
        let timestamp =
            crate::fixture_parse::format_msg_hover_time(completed_ms.or(created_ms), now_epoch_s);
        let msg = |role, content, streaming, attachments| TranscriptMessage {
            id: id.clone(),
            role,
            content,
            timestamp: timestamp.clone(),
            work_stretch,
            created_at_ms: created_ms,
            completed_at_ms: completed_ms,
            streaming,
            attachments,
            ..TranscriptMessage::default()
        };
        use MessageRole as MR;
        match row.role {
            "user" => {
                let mut m = msg(MR::User, row.text.clone(), false, map_media(row));
                m.legacy_process_notice = row.legacy_process_notice;
                let rp = row.reply_to.as_ref();
                m.reply_to = rp.map(|r| project_reply_preview(r, out, durable_ids, true));
                record_durable(row, &id, durable_ids);
                out.push(m);
            }
            "system" | "status" | "divider" if !row.text.trim().is_empty() => {
                record_durable(row, &id, durable_ids);
                let kind = row.display_kind.as_deref();
                let text = crate::approval_glue::timed_out_text(kind, &row.text);
                // `review:` only marks a memory review (Desktop system-message.tsx).
                let plain = || row.text.strip_prefix("review:").unwrap_or(&row.text);
                let text = text.unwrap_or_else(|| plain().to_owned());
                let mut m = msg(MR::System, text, false, Vec::new());
                m.notice_detail = row
                    .notice_detail
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                m.notice_kind = row
                    .display_kind
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                out.push(m);
            }
            "system" | "status" | "divider" => {}
            "reasoning" | "thinking" => {
                let text = row.text.trim().to_owned();
                if text.is_empty() {
                    continue;
                }
                let m = work_message(out, row, &id, work_stretch);
                m.reasoning_ms = row.duration_ms;
                match &mut m.reasoning_summary {
                    Some(prev) if !prev.is_empty() => {
                        prev.push('\n');
                        prev.push_str(&text);
                    }
                    slot => *slot = Some(text),
                }
                record_durable(row, &m.id, durable_ids);
            }
            "tool" | "tool_call" | "function" => {
                if tool_row_rules::hidden(row) {
                    record_durable(row, &id, durable_ids);
                    continue;
                }
                let m = work_message(out, row, &id, work_stretch);
                m.tool_calls.extend(map_tool_rows(row, &id));
                record_durable(row, &m.id, durable_ids);
            }
            _ => {
                let (content, error_card) = match &row.error_card {
                    Some(e) => {
                        let card = ErrorCardItem::new(e, crate::error_card_glue::now_ms());
                        (card.body.clone(), Some(card))
                    }
                    None => (made.without_echoes(row.text.clone()), None),
                };
                record_durable(row, &id, durable_ids);
                let mut m = msg(MR::Assistant, content, row.streaming, map_media(row));
                m.error_card = error_card;
                out.push(m);
            }
        }
    }
}
/// Coalesce thoughts before calls, but never attach across a hidden prompt.
fn work_message<'a>(
    out: &'a mut Vec<TranscriptMessage>,
    row: &Row,
    id: &str,
    work_stretch: u64,
) -> &'a mut TranscriptMessage {
    let thinking = matches!(row.role, "reasoning" | "thinking");
    if !out.last().is_some_and(|m| {
        m.role == MessageRole::Assistant
            && m.work_stretch == work_stretch
            && m.content.trim().is_empty()
            && (!thinking || m.tool_calls.is_empty())
    }) {
        out.push(TranscriptMessage {
            id: format!("{id}-msg"),
            role: MessageRole::Assistant,
            work_stretch,
            ..TranscriptMessage::default()
        });
    }
    let m = out.last_mut().unwrap();
    m.streaming |= row.streaming;
    m.created_at_ms = m.created_at_ms.or(row.created_at_ms);
    m
}
fn map_media(row: &Row) -> Vec<MessageAttachment> {
    row.media
        .iter()
        .enumerate()
        .map(|(idx, media)| {
            let src = &media.src;
            let label = if !media.alt.is_empty() {
                media.alt.clone()
            } else if src.contains("://") || (src.starts_with('/') && src.contains(['?', '#'])) {
                redact_display_url(src)
            } else {
                src.clone()
            };
            MessageAttachment {
                id: format!("row-{}-media-{idx}", row.key),
                label,
                badge: Some(media.kind.to_owned()),
                is_image: media.kind == "image",
            }
        })
        .collect()
}
fn non_empty(s: &str, fb: &str) -> String {
    let t = s.trim();
    if t.is_empty() { fb } else { t }.to_owned()
}
const MAX_TOOL_DETAIL_LINES: usize = 120;
const MAX_TOOL_DETAIL_BYTES: usize = 16_384;
fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut end = idx.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}
fn truncate_tool_lines(raw: &str, max_lines: usize, max_bytes: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut used = 0usize;
    let mut overflowed = false;
    for line in raw.lines() {
        if out.len() >= max_lines {
            overflowed = true;
            break;
        }
        let sep = usize::from(!out.is_empty());
        let needed = used.saturating_add(sep).saturating_add(line.len());
        if needed > max_bytes {
            let budget = max_bytes.saturating_sub(used.saturating_add(sep));
            let end = floor_char_boundary(line, budget);
            if end > 0 {
                out.push(format!("{}…", &line[..end]));
            } else {
                out.push("…".to_owned());
            }
            return out;
        }
        used = needed;
        out.push(line.to_owned());
    }
    if overflowed {
        out.push("…".to_owned());
    }
    out
}
fn map_tool_row(row: &Row, fallback_id: &str, running: bool) -> ToolCallItem {
    let Some(tool) = row.tool.as_ref() else {
        let name = non_empty(&row.tool_name, "tool");
        let status = [ToolCallStatus::Done, ToolCallStatus::Running][usize::from(running)];
        let summary_lines = if row.text.trim().is_empty() {
            Vec::new()
        } else {
            truncate_tool_lines(&row.text, MAX_TOOL_DETAIL_LINES, MAX_TOOL_DETAIL_BYTES)
        };
        return ToolCallItem {
            id: fallback_id.into(),
            icon_key: tt::tool_icon_key(&name).map(str::to_owned),
            title: name.clone(),
            name,
            status,
            summary_lines,
            ..ToolCallItem::default()
        };
    };
    let done = !running;
    let args_val = (tool.name != "read_file" || tool.read_lines.is_none())
        .then_some(tool.args_json.as_deref())
        .flatten()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()));
    let computed = match args_val.as_ref() {
        Some(args) => tt::tool_title_with_args(&tool.name, Some(args), &tool.context, done),
        None => tt::tool_title(&tt::TitleInput {
            name: &tool.name,
            done,
            command: tool.command.as_deref(),
            context: &tool.context,
            path: tool.file_path.as_deref(),
            offset: tool.read_offset,
            limit: tool.read_limit,
            result_lines: tool.read_lines,
            query: tool.search_query.as_deref(),
            url: tool.url.as_deref(),
            code: tool.code.as_deref(),
        }),
    };
    let status = match (done, tool.outcome) {
        (false, _) => ToolCallStatus::Running,
        // A call the turn ended on is only odd when nobody stopped it.
        (true, _) if tool.unanswered && !tool.interrupted => ToolCallStatus::Warning,
        (true, tt::ToolOutcome::Error) => ToolCallStatus::Error,
        (true, tt::ToolOutcome::Warning) => ToolCallStatus::Warning,
        (true, tt::ToolOutcome::Notice | tt::ToolOutcome::Success) => ToolCallStatus::Done,
    };
    let summary = tool.summary.trim();
    let mut summary_lines = Vec::new();
    if !summary.is_empty() {
        summary_lines.push(summary.to_owned());
    }
    if tool.outcome_unknown {
        let note = strings::ASSISTANT_TOOL_CONNECTOR_OUTCOME_UNKNOWN_DETAIL;
        summary_lines.insert(0, note.to_owned());
    }
    let (max_lines, max_bytes) = if tool.full_output {
        (usize::MAX, MAX_FULL_OUTPUT_BYTES)
    } else {
        (MAX_TOOL_DETAIL_LINES, MAX_TOOL_DETAIL_BYTES)
    };
    if !tool.detail.trim().is_empty() && tool.detail.trim() != summary {
        summary_lines.extend(truncate_tool_lines(&tool.detail, max_lines, max_bytes));
    }
    let name = non_empty(&tool.name, "tool");
    let id = non_empty(&tool.tool_call_id, fallback_id);
    let tool_call_id = tool.tool_call_id.trim().to_owned();
    let (title, subtitle) = if !computed.verb.is_empty() && !computed.subject.is_empty() {
        (computed.verb, Some(computed.subject))
    } else {
        (non_empty(&computed.title, &name), None)
    };
    let (title, subtitle) = match settled_title(tool, done, status, args_val.as_ref()) {
        Some(text) => (text, None),
        None => (title, subtitle),
    };
    let image_attachment_id = tool
        .image_url
        .as_deref()
        .filter(|url| crate::live_client::media_fetch::is_supported_tool_image_url(url))
        .map(|_| tool_image_attachment_id(row.key));
    ToolCallItem {
        id,
        tool_call_id,
        icon_key: tt::tool_icon_key(&name).map(str::to_owned),
        name,
        title,
        subtitle,
        count_label: tool.count_label.clone(),
        duration_label: tool.duration_ms.map(format_duration_ms),
        outcome_label: (done && tool.outcome_unknown)
            .then(|| strings::ASSISTANT_TOOL_CONNECTOR_OUTCOME_UNKNOWN.to_owned()),
        run_label: done.then(|| {
            let args = args_val.as_ref().unwrap_or(&Value::Null);
            tt::tool_run_label(&tool.name, args, tool.outcome)
        }),
        expanded: done && opens_on_diff(tool),
        full_output: tool.full_output,
        status,
        summary_lines,
        image_attachment_id,
        picture: crate::pictures::of_row(row),
        command: tool.command.clone().filter(|s| !s.trim().is_empty()),
        exit_code: tool.exit_code,
        stdout: tool.stdout.clone().filter(|s| !s.is_empty()),
        stderr: tool.stderr.clone().filter(|s| !s.is_empty()),
        inline_diff: (tool.inline_diff.as_deref()).and_then(wings_protocol::ansi::owned_diff),
        search_hits: tool.search_hits.clone(),
        clarify_qa: tool
            .clarify_qa
            .iter()
            .map(|(q, a, _)| (q.clone(), a.clone()))
            .collect(),
        is_warning: tool.is_warning,
        local_device: tool.local_device,
        args_json: tool.args_json.clone().filter(|s| !s.trim().is_empty()),
        result_json: tool.result_json.clone().filter(|s| !s.trim().is_empty()),
        ..ToolCallItem::default()
    }
}
pub(crate) fn project_models_and_effort(c: &Client, l: &mut LiveState, ws: &mut LoadedWorkspace) {
    let active_tab = c.tabs.get(c.selected);
    let active = active_model_for(c, active_tab);
    let m_key = cache::models_key(c, l, active);
    let m_guard = cache::models_guard(l, ws);
    if !l.project_cache.check_models(m_key, m_guard) {
        l.stream.offscreen = None;
        let now_ms = c.status_metrics().now_ms;
        crate::live_project::live_project_glue::picker_usage_glue::project_models_catalog(
            c, active, l, ws, now_ms,
        );
        l.project_cache
            .store_models(m_key, cache::models_guard(l, ws));
    }
    let cp = &mut ws.composer;
    let u_id = active_tab.map(|t| t.binding);
    let eo = active_tab.and_then(|t| c.effort_options(t));
    let persistent = active_tab.is_some_and(|t| c.persistent_reasoning_offered(t));
    let tg = active_tab.map(|t| c.model_toggles(t));
    let profile_daybreak = active_tab.map_or(c.daybreak, |t| c.daybreak_for(t));
    let daybreak_enabled = tg.and_then(|t| t.daybreak).unwrap_or(profile_daybreak);
    let e_key = cache::effort_key(u_id, eo, persistent, tg, daybreak_enabled);
    let e_guard = cache::effort_guard(l.active_effort_binding, cp);
    if !l.project_cache.check_effort(e_key, e_guard) {
        l.stream.offscreen = None;
        let mut opts = Vec::new();
        if let Some(eo) = eo {
            let checked = eo.checked_with_persistent(persistent);
            let mut levels: Vec<_> = eo.choices().filter_map(EffortLevel::from_wire).collect();
            if persistent && !levels.contains(&EffortLevel::Persistent) {
                levels.push(EffortLevel::Persistent);
            }
            (l.active_effort_binding, cp.effort_levels) = (Some(eo.binding), levels);
            if eo.choices().any(|x| x == "none") {
                opts.push(EffortOption::Thinking(checked != "none"));
            }
            (cp.selected_effort, cp.effort_label) = (EffortLevel::from_wire(checked), eo.label());
        } else {
            (l.active_effort_binding, cp.selected_effort) = (u_id, None);
            cp.effort_levels.clear();
            cp.effort_label.clear();
        }
        if let Some(tg) = tg {
            use EffortOption as EO;
            opts.extend(tg.fast.map(EO::Fast));
            opts.extend(tg.ultrafast.map(EO::Ultrafast));
            opts.extend(tg.daybreak.map(EO::Daybreak));
            opts.extend(tg.extended_context.map(|(x, _)| EO::ExtendedContext(x)));
        }
        cp.options = opts;
        cp.model_picker.p2.daybreak_enabled = daybreak_enabled;
        cp.model_picker.p2.active_effort_requested = eo.map(|e| e.current.to_owned());
        cp.model_picker.p2.active_effort_wire = eo.and_then(|e| e.wire.map(str::to_owned));
        cp.model_picker.p2.active_service_tier = tg.and_then(|t| {
            if t.ultrafast == Some(true) {
                Some("ultrafast".to_owned())
            } else if t.fast == Some(true) {
                Some("priority".to_owned())
            } else {
                None
            }
        });
        l.project_cache
            .store_effort(e_key, cache::effort_guard(l.active_effort_binding, cp));
    }
    let next_reply = active_tab.and_then(|t| t.pending_reply());
    if cp.pending_reply.as_ref() != next_reply {
        cp.pending_reply = next_reply.cloned();
    }
    sidebar_filter::sync_sidebar_metadata(c, l, ws);
    sync_active_tool_card(active_tab, &mut ws.transcript);
    if active_tab.is_none() {
        ws.transcript.expanded_errors.clear();
    }
    if let Some(tab) = active_tab {
        let now_ms = crate::subagent_glue::current_epoch_ms();
        let messages = &mut ws.transcript.messages;
        messages.update(|shown| subagent_delegate_sync::merge_tab(tab, shown, now_ms));
        if messages.update(|shown| tool_row_rules::sync_row_status(tab, shown)) {
            ws.transcript.refresh_facts();
        }
    }
}
/// Normalizes a workspace git branch label for the composer coding row, returning
/// `None` when unset, whitespace-only, or the placeholder `"No branch"` string.
pub(crate) fn format_workspace_branch(raw: Option<&str>) -> Option<String> {
    let nb = strings::STATUS_STACK_CODING_NO_BRANCH;
    let ok = |s: &&str| !s.is_empty() && !s.eq_ignore_ascii_case(nb);
    raw.map(str::trim).filter(ok).map(str::to_owned)
}
/// Syncs non-selected agents into `agent_projects`/`agent_clusters`, preserving expanded flags.
pub(crate) fn sync_sidebar_agent_maps(s: &mut SidebarState, agents: &[LoadedAgent], active: &str) {
    let prev = std::mem::take(&mut s.agent_projects);
    let mut expanded: HashSet<(&str, &str)> = HashSet::new();
    for (agent, rows) in &prev {
        for p in rows.iter().filter(|p| p.expanded) {
            expanded.insert((agent.as_str(), p.id.as_str()));
        }
    }
    s.agent_clusters.clear();
    for a in agents.iter().filter(|a| a.card.profile != active) {
        let mut projects = a.projects.clone();
        for p in &mut projects {
            p.expanded |= expanded.contains(&(a.card.profile.as_str(), p.id.as_str()));
        }
        s.agent_projects.insert(a.card.profile.clone(), projects);
        s.agent_clusters
            .insert(a.card.profile.clone(), a.clusters.clone());
    }
}
/// Builds a `519585b` `DesktopAgentRoster` `(agents, sources)` snapshot from `client`.
pub fn build_roster_snapshot(client: &Client) -> (Value, Value) {
    build_roster_snapshot_for(client, None)
}
/// Builds a `519585b` `DesktopAgentRoster` `(agents, sources)` snapshot tagged with
/// `connection_id` (defaulting to `"local"` when empty or for loopback `"local"` gateways).
pub fn build_roster_snapshot_for(client: &Client, connection_id: Option<&str>) -> (Value, Value) {
    let (online, kind) = (
        client.phase == Phase::Online,
        gateway_bridge_mode(client.gateway_url()),
    );
    let cid = if kind == "local" {
        "local".to_owned()
    } else {
        non_empty(connection_id.unwrap_or_default(), "local")
    };
    let origin = client.gateway_url().map_or_else(String::new, |u| {
        redact_display_url(u).trim_end_matches('/').into()
    });
    let label = match (kind, origin.is_empty()) {
        ("local", _) => strings::COMMAND_CENTER_THIS_DEVICE,
        (_, false) => origin.as_str(),
        _ => "Remote gateway",
    };
    let (mut seen, mut roster) = (HashSet::new(), client.effective_roster());
    roster.retain(|r| !r.name.trim().is_empty() && seen.insert(r.name.trim().to_owned()));
    if roster.is_empty() && online {
        roster.push(RosterAgent::from_name(non_empty(
            client.profile(),
            "default",
        )));
    }
    let agents = roster
        .iter()
        .map(|r| {
            let p = r.name.trim();
            let mut row = json!({
                "connectionId": cid, "connectionKind": kind, "connectionLabel": label,
                "profile": p, "targetProfile": p, "handle": p, "reachable": online,
            });
            let pairs = [
                (
                    "display_name",
                    r.explicit_display_name(kind != "local").trim(),
                ),
                ("title", r.title_text().trim()),
            ];
            let meta: Map<_, _> = pairs
                .into_iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.into(), json!(v)))
                .collect();
            if !meta.is_empty() {
                row["profileMetadata"] = Value::Object(meta);
            }
            row
        })
        .collect();
    let mut src = json!({"connectionId": cid, "label": label, "kind": kind, "reachable": online});
    if client.phase == Phase::Lost {
        let err = crate::live_project::live_project_glue::roster_recovery_reason(client);
        if !err.is_empty() {
            src["error"] = json!(err);
        }
    }
    (Value::Array(agents), json!([src]))
}
/// Docked composer toast floor (123 base; +26 tray, +29 coding row; `None` on landing).
pub(crate) fn docked_toast_floor_height(landing: bool, bg: usize, coding: bool) -> Option<f32> {
    (!landing).then_some(123.0 + if bg > 0 { 26.0 } else { 0.0 } + if coding { 29.0 } else { 0.0 })
}
pub(crate) fn with_toast_floor(f: ShellFrame, l: bool, bg: usize, coding: bool) -> ShellFrame {
    if let Some(h) = docked_toast_floor_height(l, bg, coding) {
        f.toast_floor_height(h)
    } else {
        f
    }
}
/// Overview status label (`28e866a:overview-status.ts:14-33,48-74`); two strings omit `i18n/`.
pub(crate) fn overview_status_label(
    reachable: bool,
    needs_you: bool,
    dot: SessionDotState,
    background: bool,
) -> &'static str {
    use SessionDotState::{Background, Delegating, NeedsInput, Stalled, Working};
    match (reachable, needs_you || dot == NeedsInput, dot, background) {
        (false, _, _, _) => strings::SHELL_GATEWAY_MENU_OFFLINE,
        (_, true, _, _) => strings::SIDEBAR_ROW_STATUS_NEEDS_YOU,
        (_, _, Working, _) => strings::SIDEBAR_ROW_STATUS_WORKING,
        (_, _, Stalled, _) => "Still working", // overview-status.ts:19
        (_, _, Background | Delegating, _) | (_, _, _, true) => "Running in background", // :15
        _ => strings::SETTINGS_TOOLSETS_READY,
    }
}
pub(crate) fn active_model_for<'a>(c: &'a Client, tab: Option<&'a Tab>) -> &'a Model {
    match tab {
        Some(t) if !t.chat.model.model.is_empty() => &t.chat.model,
        Some(t) => c.default_for(t),
        None => &c.default_model,
    }
}
fn catalog_context_window(c: &Client, m: &Model) -> Option<u64> {
    (!m.model.is_empty()).then_some(())?;
    c.model_catalog.iter().find_map(|p| {
        (m.provider.is_empty() || p.slug.eq_ignore_ascii_case(&m.provider))
            .then(|| p.capabilities.get(&m.model)?.context_window)
            .flatten()
            .filter(|&w| w > 0)
    })
}
pub(crate) fn build_live_status_bar(client: &Client, host_label: &str) -> StatusBarModel {
    let tab = client.tabs.get(client.selected);
    let m = tab
        .map(|t| client.status_metrics_for(t.view_id))
        .unwrap_or_default();
    let (cwd, branch, backend_version) =
        crate::live_project::live_project_glue::tab_status_fields(tab);
    let used = m.context_used.or(m.estimated_total);
    let max = m.context_max.or_else(|| {
        used.and_then(|_| catalog_context_window(client, active_model_for(client, tab)))
    });
    let pct = m
        .context_percent
        .map(|p| f32::from(p.min(100)))
        .or_else(|| {
            let (u, x) = (used?, max.filter(|&v| v > 0)?);
            Some(((u as f64 / x as f64) * 100.0).round().clamp(0.0, 100.0) as f32)
        });
    // Match `519585b:approval-mode-menu.tsx:112-114`: only show a mode once read online.
    let owner_online = tab.map_or(client.phase, |t| client.phase_for(t)) == Phase::Online;
    let raw = tab.map_or_else(
        || client.active_approval_mode(),
        |t| client.approval_mode_for(t),
    );
    let raw = raw.filter(|_| owner_online);
    let mode_label =
        owner_online.then(
            || match raw.unwrap_or(strings::SHELL_APPROVAL_MODE_UNREAD) {
                "Manual" => strings::SHELL_APPROVAL_MODE_MANUAL.to_owned(),
                "Smart" => strings::SHELL_APPROVAL_MODE_SMART.to_owned(),
                "Off" => strings::SHELL_APPROVAL_MODE_OFF.to_owned(),
                other => other.to_owned(),
            },
        );
    let context_bar = (!m.context_bar.is_empty()).then_some(m.context_bar);
    let cwd_is_home = client.phase == Phase::Online && tab.is_some() && cwd.is_none();
    let client_ver = crate::live_project::live_project_glue::version_status::client_app_version();
    StatusBarModel {
        host: Some(redact_display_url(host_label)),
        context_used: used,
        context_max: max,
        context_pct: pct,
        context_estimated: m.context_estimated,
        context_bar,
        compressions: m.compressions,
        cache_live: m.prompt_cache_live == Some(true),
        prompt_cache_label: (!m.prompt_cache_label.is_empty()).then_some(m.prompt_cache_label),
        cache_miss: m.cache_miss,
        cache_hit_pct: parse_leading_f32(&m.cache_hit_label),
        tokens_per_sec: parse_leading_f32(&m.tps_label),
        branch,
        cwd,
        cwd_is_home,
        mode_label,
        approvals_off: raw == Some("Off"),
        approvals_unread: owner_online && raw.is_none(),
        client_version: Some(client_ver.to_owned()),
        backend_version,
        ..StatusBarModel::default()
    }
}
#[cfg(test)]
fn format_context_window(n: u64) -> String {
    match n {
        1_000_000.. => format!("{}M", n / 1_000_000),
        1_000.. => format!("{}K", n / 1_000),
        _ => n.to_string(),
    }
}
fn format_duration_ms(ms: u64) -> String {
    tt::format_duration_seconds(ms as f64 / 1_000.0)
}
fn parse_leading_f32(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if s.starts_with('-') {
        return None;
    }
    let ok = |c: &char| c.is_ascii_digit() || *c == '.';
    let tok: String = s.chars().skip_while(|c| !ok(c)).take_while(ok).collect();
    tok.parse::<f32>().ok().filter(|v| v.is_finite())
}
fn setup_beat_options(card: &Value) -> Vec<SetupBeatOption> {
    let mut out = Vec::new();
    if let Some(arr) = card.get("options").and_then(Value::as_array) {
        for item in arr {
            let id = item["id"].as_str().unwrap_or_default().trim();
            if id.is_empty() {
                continue;
            }
            let lbl = item["label"].as_str().unwrap_or_default().trim();
            let label = if lbl.is_empty() { id } else { lbl }.to_owned();
            out.push(SetupBeatOption {
                id: id.into(),
                label,
            });
        }
        return out;
    }
    let push_str = |s: &str, dst: &mut Vec<SetupBeatOption>| {
        let t = s.trim();
        if !t.is_empty() {
            dst.push(SetupBeatOption {
                id: t.into(),
                label: t.into(),
            });
        }
    };
    if let Some(arr) = card.get("plugins").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .for_each(|s| push_str(s, &mut out));
    } else if let Some(s) = card.get("suggested").and_then(Value::as_str) {
        push_str(s, &mut out);
    } else if let Some(arr) = card.get("suggested").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .for_each(|s| push_str(s, &mut out));
    }
    out
}
/// Projects the active pending protocol tool card (`theme.pick`, `setup_beat`, or an open
/// connection) of `tab`.
pub(crate) fn project_active_tool_card(tab: &Tab) -> Option<InteractiveToolCard> {
    let cards = &tab.chat.cards;
    if let Some(pick) = &cards.theme_pick {
        return Some(InteractiveToolCard::ThemePick {
            picker: pick.picker.clone(),
        });
    }
    if let Some(beat) = &cards.setup_beat {
        return Some(InteractiveToolCard::SetupBeat {
            beat: beat.beat.clone(),
            question: beat.question.clone(),
            options: setup_beat_options(&beat.card),
        });
    }
    let open = cards.connection.as_ref().filter(|c| !c.settled)?;
    (!open.op_id.is_empty())
        .then(|| InteractiveToolCard::Connection(Box::new(connection_glue::project(open))))
}
/// Syncs `transcript.active_tool_card` from the active tab's `chat.cards`.
pub(crate) fn sync_active_tool_card(tab: Option<&Tab>, transcript: &mut TranscriptState) {
    let shown = |op_id: &str| {
        let mut cards = transcript.messages.iter().flat_map(|m| &m.connections);
        cards.any(|c| c.op_id == op_id)
    };
    let next = tab.and_then(project_active_tool_card).filter(|card| {
        // A connection that has its place in the chat is not drawn below it as well.
        !matches!(card, InteractiveToolCard::Connection(c) if shown(&c.op_id))
    });
    if transcript.active_tool_card != next {
        transcript.active_tool_card = next;
    }
}
#[cfg(test)]
#[path = "live_featured_models_tests.rs"]
mod featured_models_tests;
#[cfg(test)]
#[path = "live_project_fold_tests.rs"]
mod fold_tests;
#[cfg(test)]
#[path = "live_project_rows_tests.rs"]
mod tests;
