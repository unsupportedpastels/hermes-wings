//! What the chat's content cards show and open: files a turn changed, and artifacts.

use gpui::{Context, Div};
use serde_json::Value;
use wings_transcript::cards::{count_diff_lines, is_file_edit_tool};
use wings_transcript::chat_cards::{ChangedFile, fold_review_notes};
#[cfg(test)]
use wings_transcript::model::ToolCallItem;
use wings_transcript::model::{MessageRole, ToolCallStatus, TranscriptMessage};
use wings_ui::Theme;

use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_actions::browser_pane;

fn json(raw: Option<&String>) -> Value {
    raw.and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or_default()
}

/// Turn data is retained only while Review uses it. Don't duplicate the tool
/// payloads in every cached transcript.
#[derive(Default)]
pub(crate) struct Edit {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub elsewhere: bool,
    pub diffs: Vec<String>,
}

fn edits(messages: &[TranscriptMessage], capture: bool) -> Vec<Edit> {
    let start = messages
        .iter()
        .rposition(|m| m.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    let mut files: Vec<Edit> = Vec::new();
    let mut positions = std::collections::HashMap::new();
    for tool in messages[start..].iter().flat_map(|m| &m.tool_calls) {
        if matches!(tool.status, ToolCallStatus::Running | ToolCallStatus::Error)
            || !is_file_edit_tool(&tool.name)
        {
            continue;
        }
        let result = json(tool.result_json.as_ref());
        let Some(diff) = [
            tool.inline_diff.as_deref(),
            result["inline_diff"].as_str(),
            result["diff"].as_str(),
        ]
        .into_iter()
        .flatten()
        .map(wings_protocol::ansi::clean_diff)
        .find(|d| !d.trim().is_empty())
        .or_else(|| {
            (tool.name == "write_file" && result["bytes_written"].as_u64().is_some())
                .then_some("".into())
        }) else {
            continue;
        };
        let args = json(tool.args_json.as_ref());
        let Some(path) = [
            &result["resolved_path"],
            &args["path"],
            &args["file"],
            &args["filepath"],
            &result["path"],
            &result["file"],
            &result["filepath"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.trim().is_empty()) else {
            continue;
        };
        let index = *positions.entry(path.to_owned()).or_insert_with(|| {
            files.push(Edit {
                path: path.into(),
                ..Edit::default()
            });
            files.len() - 1
        });
        let file = &mut files[index];
        let (added, removed) = count_diff_lines(&diff);
        file.added += added;
        file.removed += removed;
        file.elsewhere |= tool.local_device
            || args["device"]
                .as_str()
                .is_some_and(|v| !matches!(v, "" | "agent"));
        if capture {
            file.diffs.push(diff.into_owned());
        }
    }
    files
}

pub(crate) fn turn_edits(messages: &[TranscriptMessage]) -> Vec<Edit> {
    edits(messages, true)
}

/// Folds review rows, and closes the newest settled turn with the files it changed.
pub(crate) fn add_cards(messages: &mut Vec<TranscriptMessage>, busy: bool) {
    fold_review_notes(messages);
    let last = messages.last();
    if busy || !last.is_some_and(|m| m.role == MessageRole::Assistant && !m.streaming) {
        return;
    }
    let files = edits(messages, false)
        .into_iter()
        .map(|e| ChangedFile {
            path: e.path,
            added: e.added,
            removed: e.removed,
        })
        .collect();
    if let Some(last) = messages.last_mut() {
        last.changed_files = files;
    }
}

/// Follows a link chip of the composer, in the system browser when `external`.
pub(crate) fn open_link(ws: &mut Ws, url: &str, external: bool, cx: &mut Context<Ws>) {
    if external {
        browser_pane::open_external(ws, url, cx);
    } else {
        browser_pane::open_link(ws, url, None, cx);
    }
}

/// Opens a `@session:` chip reference from the composer through the normal new-tab chat path.
/// Routes to the referenced profile (or active profile) on the current connection, preserves
/// the originating tab's draft, and shows a clear message when the id, agent, or chat is missing.
pub(crate) fn open_session_ref(ws: &mut Ws, raw: &str, cx: &mut Context<Ws>) -> bool {
    use wings_i18n::generated::strings;
    use wings_shell::model::ToastTone;

    let (profile, raw_id) = wings_composer::session_titles::parse_session_ref(raw);
    let bad_profile = profile.is_some_and(|p| {
        p.is_empty()
            || matches!(p, "." | "..")
            || p.contains(['/', '\\'])
            || p.chars().any(|c| c.is_control() || c.is_whitespace())
    });
    let Some(clean_id) = (!bad_profile)
        .then(|| crate::live_project_rows::subagent_delegate_sync::sanitize_session_id(raw_id))
        .flatten()
        .map(str::to_owned)
    else {
        ws.toast(
            strings::DESKTOP_SESSION_OPEN_FAILED,
            None,
            ToastTone::Danger,
            cx,
        );
        return false;
    };
    if ws.is_live_mode() {
        if !ws.is_live_online(cx) {
            ws.toast(
                "Connect to a Hermes server first",
                None,
                ToastTone::Neutral,
                cx,
            );
            return false;
        }
        let target_profile = match (
            wings_protocol::remote_owner::decode(&ws.workspace.active_profile),
            profile,
        ) {
            (Some((machine, _)), Some(p)) => wings_protocol::remote_owner::encode(machine, p),
            (_, Some(p)) => p.to_owned(),
            (_, None) => ws.workspace.active_profile.clone(),
        };
        let unknown_agent = profile.is_some()
            && cx
                .try_global::<crate::globals::ProtocolClientGlobal>()
                .is_some_and(|g| {
                    g.0.profile() != target_profile
                        && !g.0.agent_available(&target_profile)
                        && wings_protocol::remote_owner::account(&target_profile).is_none()
                });
        if unknown_agent {
            ws.toast(
                strings::DESKTOP_UNKNOWN_PROFILE,
                Some(profile.unwrap_or(&target_profile).to_owned()),
                ToastTone::Danger,
                cx,
            );
            return false;
        }
        let prev_views: Vec<u64> = cx
            .try_global::<crate::globals::ProtocolClientGlobal>()
            .map(|g| g.0.tabs.iter().map(|t| t.view_id).collect())
            .unwrap_or_default();
        let prev_edit = ws.active_edit_scope();
        ws.flush_pending_input(cx);
        let opened = crate::chat_search::with_opening_owner(ws, &clean_id, &target_profile, |ws| {
            ws.open_in_new_tab_opt(clean_id.clone(), None, cx)
        });
        if !opened {
            ws.toast(
                strings::DESKTOP_SESSION_OPEN_FAILED,
                None,
                ToastTone::Danger,
                cx,
            );
            return false;
        }
        ws.clear_edit_if_scope_changed(&prev_edit);
        crate::workspace::find_glue::sync_scope(ws, None, cx);
        if let Some(view_id) = cx
            .try_global::<crate::globals::ProtocolClientGlobal>()
            .and_then(|g| g.0.tabs.get(g.0.selected).map(|t| t.view_id))
            && !prev_views.contains(&view_id)
        {
            crate::chat_search::note_ref_open_view(ws, view_id);
        }
        ws.sync_live_draft(cx);
        crate::workspace_actions::reply_glue::sync_active(ws, cx);
        return true;
    }
    let found = ws
        .workspace
        .sessions
        .get(&clean_id)
        .is_some_and(|rec| profile.is_none_or(|p| rec.profile == p));
    if !found {
        ws.toast(
            strings::DESKTOP_SESSION_OPEN_FAILED,
            Some(clean_id),
            ToastTone::Danger,
            cx,
        );
        return false;
    }
    ws.open_in_new_tab_opt(clean_id, None, cx)
}

/// Mounts the dialogs that the chat's cards and the right panel open.
pub(crate) fn attach(ws: &Ws, mut root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    root = crate::right_panel::attach_confirm(ws, root, theme, cx);
    root = crate::prompt_glue::attach(ws, root, theme, cx);
    root = crate::error_report::attach(ws, root, theme, cx);
    root = crate::connection_glue::attach(ws, root, theme, cx);
    crate::agent_meta_glue::manage_groups::attach(ws, root, theme, cx)
}

#[cfg(test)]
#[path = "content_cards_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "content_cards_click_tests.rs"]
pub(crate) mod click_tests;
