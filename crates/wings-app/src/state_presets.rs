//! Named Gate 4 visual state presets matching the 32 IDs in `fixtures/states.json`.
use gpui::{ImageFormat, RenderImage, ScrollHandle, point};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use wings_composer::attachments::{decode_attachment_preview, set_attachment_preview};
use wings_composer::model::{AttachmentChip, ComposerMenu};
use wings_i18n::generated::strings;
use wings_overview::model::NeedsYouItem;
use wings_protocol::core::ClarifyQuestionItem;
use wings_shell::model::{NavDestination, ShellState, TabActivity, ToastItem, ToastTone};
use wings_sidebar::model::SidebarContextMenu;
use wings_transcript::model::{ClarifyCardModel, HoverAnchor, MessageRole, TranscriptMessage};
use wings_ui::scale::px;
use wings_ui::{Theme, ThemeMode};

use crate::fixture_loader::{LoadedWorkspace, SessionRecord};
use crate::fixture_parse::{format_msg_hover_time, friendly_model_name};
/// Unread notification badge count matching all 32 `ref-baseline` captures.
pub const PRESET_UNREAD_NOTIFICATIONS: usize = 2;
/// Initial scroll offset (px) for `narrow-width-chat` (`ref-baseline-28e866a-w48` at `1200x800`).
pub const NARROW_CHAT_SCROLL_TOP_PX: f32 = 46.0;
/// All 32 canonical Gate 4 visual capture state IDs from `fixtures/states.json`.
pub const STATE_PRESET_IDS: [&str; 32] = [
    "shell-idle-dark-1440",
    "shell-idle-light-1440",
    "shell-idle-dark-1200",
    "shell-idle-light-1200",
    "nav-rail-zoom-dark",
    "nav-rail-zoom-light",
    "sidebar-default-dark",
    "sidebar-project-expanded-dark",
    "sidebar-pinned-zoom-dark",
    "sidebar-context-menu-open-dark",
    "transcript-rich-dark",
    "transcript-rich-light",
    "transcript-pr-hover-open",
    "transcript-linear-hover-open",
    "transcript-scroll-bottom-pill",
    "transcript-tool-row-expanded",
    "transcript-clarify-card",
    "composer-focused-empty-dark",
    "composer-focused-empty-light",
    "composer-focused-attachments",
    "composer-effort-picker-open-dark",
    "composer-effort-picker-open-light",
    "composer-model-picker-open-dark",
    "composer-model-picker-open-light",
    "composer-more-menu-open",
    "overview-plain-agent-1-item",
    "overview-plain-agent-36-items",
    "overview-bot-agent-screen-off",
    "command-palette-open",
    "toast-visible",
    "light-mode-full-chat",
    "narrow-width-chat",
];
/// Returns the default `(width, height)` viewport for a known state preset ID.
pub fn preset_viewport(state_id: &str) -> Option<(u32, u32)> {
    match state_id {
        "shell-idle-dark-1200" | "shell-idle-light-1200" | "narrow-width-chat" => Some((1200, 800)),
        id if STATE_PRESET_IDS.contains(&id) => Some((1440, 900)),
        _ => None,
    }
}
/// Returns a fresh [`ScrollHandle`] armed to bottom or preset `scroll_top`.
pub(crate) fn scroll_handle_for_preset(
    scroll_to_bottom: bool,
    scroll_top: Option<f32>,
) -> ScrollHandle {
    let handle = ScrollHandle::new();
    if scroll_to_bottom {
        handle.scroll_to_bottom();
    } else if let Some(y) = scroll_top.filter(|y| y.is_finite() && *y > 0.0) {
        handle.set_offset(point(px(0.0), px(-y)));
    }
    handle
}
/// Applies one of the 32 canonical state presets onto `ws`, `theme`, and `shell`.
///
/// Returns `false` without mutating state when `state_id` is unknown.
pub fn apply_state_preset(
    ws: &mut LoadedWorkspace,
    theme: &mut Theme,
    shell: &mut ShellState,
    state_id: &str,
) -> bool {
    if !STATE_PRESET_IDS.contains(&state_id) {
        return false;
    }
    let light = state_id.split('-').any(|p| p == "light");
    let mode = [ThemeMode::Dark, ThemeMode::Light][usize::from(light)];
    *theme = theme.with_mode(mode);
    reset_transient(ws, shell);
    match state_id {
        "shell-idle-dark-1440"
        | "shell-idle-light-1440"
        | "shell-idle-dark-1200"
        | "shell-idle-light-1200"
        | "composer-focused-empty-dark"
        | "composer-focused-empty-light"
        | "nav-rail-zoom-dark"
        | "nav-rail-zoom-light"
        | "sidebar-default-dark"
        | "sidebar-pinned-zoom-dark" => {
            shell.rail_collapsed = state_id.starts_with("nav-rail-");
            open_idle(ws, shell);
            ws.composer.focused =
                !state_id.starts_with("nav-") && !state_id.starts_with("sidebar-");
        }
        "sidebar-project-expanded-dark" => {
            open_idle(ws, shell);
            if let Some(first) = ws.sidebar.projects.first_mut() {
                first.expanded = true;
            }
        }
        "sidebar-context-menu-open-dark" => {
            open_idle(ws, shell);
            let sb = &ws.sidebar;
            let alt = || sb.clusters.first().map(|c| &c.parent);
            if let Some(row) = sb.pinned.first().or_else(alt) {
                ws.sidebar.context_menu = Some(SidebarContextMenu {
                    session_id: row.id.clone(),
                    pinned: row.pinned,
                    archived: false,
                    anchor: point(px(373.0), px(197.0)),
                });
            }
        }
        "transcript-rich-dark" | "transcript-rich-light" => open_rich_focused(ws, shell),
        "transcript-pr-hover-open" => {
            open_rich_focused(ws, shell);
            ws.transcript.hover_anchor = HoverAnchor::InPlace;
            ws.transcript.hover_pr("acme/widget-app#252");
        }
        "transcript-linear-hover-open" => {
            open_rich_focused(ws, shell);
            ws.transcript.hover_anchor = HoverAnchor::InPlace;
            ws.transcript.hover_linear("acme/ENG-418");
        }
        "transcript-scroll-bottom-pill" => {
            open_rich_focused(ws, shell);
            ws.overview.needs_you.clear();
            ws.sync_overview_status();
            ws.composer.scrolled_up = true;
            prepend_long_turns(ws, 18);
        }
        "transcript-tool-row-expanded" => {
            open_rich_focused(ws, shell);
            ws.transcript.toggle_tool("call_rich_read_1");
        }
        "transcript-clarify-card" => {
            open_rich_focused(ws, shell);
            attach_clarify(ws);
            let act = shell.tabs.iter_mut().filter(|t| t.active);
            act.for_each(|t| t.status = TabActivity::NeedsInput);
            ws.scroll_to_bottom = true;
        }
        "composer-focused-attachments" => {
            open_rich_focused(ws, shell);
            if let Some(preview) = sample_preview_image() {
                set_attachment_preview("sample-img-1", preview);
            }
            let mk = |(id, label, is_image, size_bytes, mime): (&str, &str, bool, u64, &str)| {
                let (id, label, mime) = (id.into(), label.into(), mime.into());
                AttachmentChip {
                    id,
                    label,
                    is_image,
                    size_bytes,
                    mime,
                }
            };
            let p = (
                "sample-img-1",
                "sample-preview.png",
                true,
                24_576,
                "image/png",
            );
            let t = ("sample-txt-1", "filter-notes.txt", false, 64, "text/plain");
            ws.composer.attachments = vec![mk(p), mk(t)];
        }
        "composer-effort-picker-open-dark"
        | "composer-effort-picker-open-light"
        | "composer-model-picker-open-dark"
        | "composer-model-picker-open-light" => {
            open_rich(ws, shell);
            let eff = state_id.contains("effort");
            ws.composer.open_menu = [ComposerMenu::Model, ComposerMenu::Effort][usize::from(eff)];
        }
        "composer-more-menu-open" => {
            open_rich(ws, shell);
            shell.overview_open = true;
            ws.composer.open_menu = ComposerMenu::More;
        }
        "overview-plain-agent-1-item" | "overview-plain-agent-36-items" => {
            let many = state_id.ends_with("36-items");
            ws.select_agent("primary-agent", Some(shell));
            let sid = ["chat-one-item", "chat-many-items"][usize::from(many)];
            ws.select_session(Some(sid), Some(shell));
            (shell.overview_open, ws.scroll_to_bottom) = (true, many);
        }
        "overview-bot-agent-screen-off" => {
            ws.select_agent("bot-agent", Some(shell));
            // Desktop `519585b` Pinned is cross-agent (`simplified-pinned-sessions.tsx`);
            // keep `select_agent` per-agent for unowned `workspace_actions.rs:206-212`.
            ws.sidebar.pinned = ws.agents.iter().flat_map(|a| a.pinned.clone()).collect();
            ws.select_session(Some("bot-chat-001"), Some(shell));
            shell.overview_open = true;
        }
        "command-palette-open" => {
            open_rich(ws, shell);
            (shell.command_palette_open, shell.command_selected_index) = (true, 0);
            shell.command_query.clear();
        }
        "toast-visible" => {
            open_rich(ws, shell);
            let lbl = strings::COMMON_COPIED;
            let mut toast = ToastItem::new("preset-toast", lbl, ToastTone::Success);
            toast.message = Some("/srv/workspaces/alpha-core".to_owned());
            shell.push_toast(toast);
        }
        "light-mode-full-chat" | "narrow-width-chat" => {
            open_rich(ws, shell);
            let nar = state_id == "narrow-width-chat";
            (shell.overview_open, ws.composer.scrolled_up) = (true, nar);
            ws.scroll_top = nar.then_some(NARROW_CHAT_SCROLL_TOP_PX);
        }
        _ => return false,
    }
    true
}
/// Decoded bytes of `SYNTHETIC_PNG_B64` from `tools/capture_reference.mjs:50-51` (1x1 RGBA PNG).
const SAMPLE_PREVIEW_PNG: [u8; 70] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 176, 110, 250, 246, 31, 0,
    5, 98, 2, 179, 64, 188, 197, 79, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
fn sample_preview_image() -> Option<Arc<RenderImage>> {
    static IMG: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    let img = IMG.get_or_init(|| decode_attachment_preview(ImageFormat::Png, &SAMPLE_PREVIEW_PNG));
    img.clone()
}
fn reset_transient(ws: &mut LoadedWorkspace, sh: &mut ShellState) {
    sh.active_nav = NavDestination::Chats;
    (sh.rail_collapsed, sh.sidebar_open, sh.overview_open) = (false, true, false);
    (sh.tab_menu_open, sh.command_palette_open) = (false, false);
    sh.command_selected_index = 0;
    sh.command_query.clear();
    sh.toasts.clear();
    sh.tabs.clear();
    (sh.unread_notifications, sh.commands) = (PRESET_UNREAD_NOTIFICATIONS, ws.default_commands());
    let (sb, cp, tr) = (&mut ws.sidebar, &mut ws.composer, &mut ws.transcript);
    (sb.context_menu, sb.search_open, sb.search_focused) = (None, false, false);
    (sb.gateway_collapsed, sb.filter) = (false, Default::default());
    sb.search_query.clear();
    sb.collapsed_sections.clear();
    (cp.open_menu, cp.model_provider_filter, cp.model_cursor) = (ComposerMenu::None, None, None);
    (cp.model_filter_open, cp.model_filter_selected, cp.dragging) = (false, false, false);
    (cp.focused, cp.scrolled_up, cp.busy, tr.busy) = (false, false, false, false);
    cp.model_filter.clear();
    cp.searchable_models.clear();
    cp.attachments.clear();
    cp.text.clear();
    tr.clear_hover();
    tr.clarify_selections.clear();
    ws.overview.needs_you.clear();
    (tr.provider_wait, ws.scroll_to_bottom, ws.scroll_top) = (None, false, None);
}
fn open_idle(ws: &mut LoadedWorkspace, shell: &mut ShellState) {
    ws.select_agent("primary-agent", Some(shell));
    ws.select_session(None, Some(shell));
}
fn open_rich_focused(ws: &mut LoadedWorkspace, shell: &mut ShellState) {
    open_rich(ws, shell);
    ws.composer.focused = true;
}
fn open_rich(ws: &mut LoadedWorkspace, shell: &mut ShellState) {
    ws.select_agent("primary-agent", Some(shell));
    ws.select_session(Some("chat-rich"), Some(shell));
    // Clear inline approval cards while keeping `overview.needs_you` (matches `ref-baseline`).
    ws.transcript
        .messages
        .iter_mut()
        .for_each(|m| m.approval = None);
}
fn active_model_label(ws: &LoadedWorkspace) -> Option<String> {
    let rec = ws.sessions.get(ws.active_session_id.as_deref()?)?;
    rec.model.as_deref().map(friendly_model_name)
}
fn prepend_long_turns(ws: &mut LoadedWorkspace, turns: usize) {
    let sid = ws.active_session_id.as_deref();
    let fallback = ws.reference_epoch_s.saturating_sub(3_600);
    let raw_ts = sid.and_then(|id| ws.sessions.get(id)?.started_at);
    let started_at = raw_ts.filter(|&t| t != 0).unwrap_or(fallback);
    let base_epoch = started_at.saturating_sub((turns as i64).saturating_mul(120));
    let model_label = active_model_label(ws);
    let mut generated = Vec::with_capacity(turns.saturating_mul(2) + ws.transcript.messages.len());
    let mut next_id: u64 = 800_001;
    for idx in 1..=turns {
        let label = format!("{idx:02}");
        let user_ts = base_epoch.saturating_add(((idx - 1) as i64).saturating_mul(120));
        let asst_ts = user_ts.saturating_add(45);
        let ts =
            |s: i64| format_msg_hover_time(Some(s.saturating_mul(1_000)), ws.reference_epoch_s);
        let u_txt = format!(
            "Checkpoint {label}: verify deterministic ordering and pagination boundaries for batch {label} across the cached sidebar projection."
        );
        let a_txt = format!(
            "Completed synthetic audit for checkpoint {label}.\n\n- Confirmed `is_visible_session()` excludes archived, hidden, and delegated subagent entries before computing row totals.\n- Verified pinned rows stay deduplicated against the recents page window when offset advances past slice {label}.\n- Recorded deterministic timestamp `{asst_ts}` with zero stale cache diffs."
        );
        let mut push = |id: u64, role, content, t, model_label| {
            let (id, timestamp) = (id.to_string(), ts(t));
            generated.push(TranscriptMessage {
                id,
                role,
                content,
                timestamp,
                model_label,
                ..Default::default()
            });
        };
        push(next_id, MessageRole::User, u_txt, user_ts, None);
        push(
            next_id + 1,
            MessageRole::Assistant,
            a_txt,
            asst_ts,
            model_label.clone(),
        );
        next_id += 2;
    }
    generated.append(&mut ws.transcript.messages);
    ws.transcript.messages = generated.into();
}
fn attach_clarify(ws: &mut LoadedWorkspace) {
    let mut max_id = 3_000u64;
    for m in &ws.transcript.messages {
        max_id = m.id.parse::<u64>().map_or(max_id, |n| max_id.max(n));
    }
    let next_id = max_id.saturating_add(1);
    let model_label = active_model_label(ws);
    let r = ws.reference_epoch_s;
    let (user_ts, asst_ts) = (r.saturating_sub(20), r.saturating_sub(10));
    let question = "Which layer should enforce the visibility filter?".to_owned();
    let clarify = ClarifyCardModel {
        id: "clr_rich_001".to_owned(),
        prompt: String::new(),
        questions: vec![ClarifyQuestionItem {
            qid: "q1".to_owned(),
            question: question.clone(),
            choices: vec![
                "Both REST and sidebar caches (Recommended)".to_owned(),
                "REST endpoints only".to_owned(),
                "Sidebar cache only".to_owned(),
            ],
            multi_select: false,
        }],
    };
    ws.transcript.messages.push(TranscriptMessage {
        id: next_id.to_string(),
        role: MessageRole::User,
        content: "Proceed with wiring the visibility filter across the app.".to_owned(),
        timestamp: format_msg_hover_time(Some(user_ts.saturating_mul(1_000)), ws.reference_epoch_s),
        created_at_ms: Some(user_ts.saturating_mul(1_000)),
        ..TranscriptMessage::default()
    });
    ws.transcript.messages.push(TranscriptMessage {
        id: next_id.saturating_add(1).to_string(),
        role: MessageRole::Assistant,
        content: String::new(),
        timestamp: format_msg_hover_time(Some(asst_ts.saturating_mul(1_000)), ws.reference_epoch_s),
        created_at_ms: Some(asst_ts.saturating_mul(1_000)),
        model_label,
        clarify: Some(clarify),
        ..TranscriptMessage::default()
    });
    // `mock_gateway.mjs:3511` `clarify-pending`: clears approvals, sets `clr_rich_001` (`running`).
    ws.overview.needs_you = vec![NeedsYouItem {
        id: "clr_rich_001".to_owned(),
        kind: "clarify".to_owned(),
        title: question,
        subtitle: None,
        session_id: ws.active_session_id.clone().unwrap_or_default(),
    }];
    (ws.composer.busy, ws.transcript.busy) = (true, true);
    ws.sync_overview_status();
}
/// Clears `git_branch` outside git repos (`28e866ada7` `coding-row.tsx:169-171`, `hermes.ts:670`).
pub(crate) fn prune_non_repo_branches(raw: &[Value], out: &mut HashMap<String, SessionRecord>) {
    let ok = |v: &Value| json_str(v).is_some();
    let keep: HashMap<_, _> = raw
        .iter()
        .filter_map(|r| {
            let repo = r
                .get("git_repo_root")
                .map_or_else(|| ok(&r["project_id"]), ok);
            Some((r["id"].as_str()?, ok(&r["cwd"]) && repo))
        })
        .collect();
    out.values_mut()
        .filter(|r| keep.get(r.id.as_str()) != Some(&true))
        .for_each(|r| r.git_branch = None);
}
#[path = "overview_needs_you.rs"]
mod overview_needs_you;
use overview_needs_you::json_str;
pub(crate) use overview_needs_you::{
    collect_client_needs_you, needs_you_for_session, parse_fixture_needs_you, tab_rows_for_items,
};
#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::IDLE_TAB_ID;
    #[test]
    fn all_presets_set_unread_notifications_and_unknown_leaves_state_unchanged() {
        use wings_sidebar::model::SidebarSection;
        crate::install_test_guards();
        let (mut ws, mut th) = (LoadedWorkspace::empty(None), Theme::dark());
        let mut sh = ws.initial_shell_state(ThemeMode::Dark);
        assert_eq!(sh.unread_notifications, 0);
        assert!(!apply_state_preset(&mut ws, &mut th, &mut sh, "unknown"));
        assert_eq!(sh.unread_notifications, 0);
        for id in STATE_PRESET_IDS {
            sh.unread_notifications = 0;
            let (cp, sb) = (&mut ws.composer, &mut ws.sidebar);
            (cp.model_filter, cp.model_provider_filter) = ("stale".into(), Some("mock".into()));
            (cp.model_filter_open, cp.model_filter_selected, cp.dragging) = (true, true, true);
            (cp.model_cursor, cp.scrolled_up, cp.busy) = (Some(2), true, true);
            sb.collapsed_sections.insert(SidebarSection::Pinned);
            (sb.gateway_collapsed, ws.scroll_top, ws.transcript.busy) = (true, Some(999.0), true);
            assert!(apply_state_preset(&mut ws, &mut th, &mut sh, id));
            let (cp, sb) = (&ws.composer, &ws.sidebar);
            let mf = cp.model_filter.is_empty() && cp.model_provider_filter.is_none();
            let clean = mf && !cp.model_filter_open && !cp.model_filter_selected;
            let idle = clean && cp.model_cursor.is_none() && !cp.dragging;
            let sb_ok = sb.collapsed_sections.is_empty() && !sb.gateway_collapsed;
            let (dim, n) = (id == "narrow-width-chat", NARROW_CHAT_SCROLL_TOP_PX);
            assert_eq!(sh.unread_notifications, PRESET_UNREAD_NOTIFICATIONS, "{id}");
            assert!(idle && sb_ok && cp.is_scrolled_up_dimmed() == dim, "{id}");
            let clr = id == "transcript-clarify-card";
            let bot = clr || id == "overview-plain-agent-36-items";
            let su = dim || id == "transcript-scroll-bottom-pill";
            assert!(ws.scroll_to_bottom == bot && cp.scrolled_up == su, "{id}");
            assert!(cp.busy == clr && ws.transcript.busy == clr, "{id}");
            assert_eq!(ws.scroll_top, dim.then_some(n), "{id}");
        }
        let n = NARROW_CHAT_SCROLL_TOP_PX;
        assert!(!apply_state_preset(&mut ws, &mut th, &mut sh, "unknown"));
        assert_eq!(ws.scroll_top, Some(n));
        assert_eq!(scroll_handle_for_preset(false, Some(n)).offset().y, px(-n));
        assert_eq!(scroll_handle_for_preset(false, None).offset().y, px(0.0));
        for bad in [0.0, -4.0, f32::NAN, f32::INFINITY] {
            let off = scroll_handle_for_preset(false, Some(bad)).offset().y;
            assert_eq!(off, px(0.0));
        }
    }
    fn golden_workspace() -> LoadedWorkspace {
        let dir = env!("CARGO_MANIFEST_DIR");
        let p = format!("{dir}/../../fixtures/golden-state.json");
        LoadedWorkspace::load_from_path(p.as_ref()).expect("load golden fixture")
    }
    #[test]
    fn scroll_bottom_pill_prepends_18_checkpoints_before_chat_rich() {
        crate::install_test_guards();
        let (mut ws, mut theme) = (golden_workspace(), Theme::dark());
        let mut shell = ws.initial_shell_state(ThemeMode::Dark);
        let base_count = ws.sessions["chat-rich"].messages.len();
        let id = "transcript-scroll-bottom-pill";
        assert!(apply_state_preset(&mut ws, &mut theme, &mut shell, id));
        let (msgs, c) = (&ws.transcript.messages, &ws.composer);
        assert_eq!(msgs.len(), base_count + 36);
        assert!(msgs[0].id == "800001" && msgs[0].role == MessageRole::User);
        let u0 = "Checkpoint 01: verify deterministic ordering and pagination boundaries for batch 01 across the cached sidebar projection.";
        let a0 =
            "Completed synthetic audit for checkpoint 01.\n\n- Confirmed `is_visible_session()`";
        assert!(msgs[0].content == u0 && msgs[1].id == "800002");
        assert!(msgs[1].role == MessageRole::Assistant && msgs[1].content.starts_with(a0));
        assert!(msgs[1].content.contains("`1797548085`"));
        assert!(msgs[34].id == "800035" && msgs[34].content.starts_with("Checkpoint 18:"));
        assert!(msgs[35].id == "800036" && msgs[35].content.contains("`1797550125`"));
        assert!(msgs[36].id == "3001" && msgs.iter().all(|m| m.approval.is_none()));
        assert!(c.background_task_count == 0 && !c.show_status_grip && c.scrolled_up && c.focused);
        assert!(!c.is_scrolled_up_dimmed());
    }
    #[test]
    fn clarify_card_appends_user_turn_and_separate_assistant_clarify() {
        crate::install_test_guards();
        let (mut ws, mut theme) = (golden_workspace(), Theme::dark());
        let mut shell = ws.initial_shell_state(ThemeMode::Dark);
        let base = ws.sessions["chat-rich"].messages.len();
        let id = "transcript-clarify-card";
        assert!(apply_state_preset(&mut ws, &mut theme, &mut shell, id));
        let msgs = &ws.transcript.messages;
        assert_eq!(msgs.len(), base + 2);
        assert!(msgs[base - 1].id == "3006" && msgs[base - 1].clarify.is_none());
        let (u, a) = (&msgs[base], &msgs[base + 1]);
        assert!(u.id == "3007" && u.role == MessageRole::User);
        assert_eq!(
            u.content,
            "Proceed with wiring the visibility filter across the app."
        );
        assert!(a.id == "3008" && a.role == MessageRole::Assistant);
        assert!(a.content.is_empty() && a.tool_calls.is_empty());
        let clr = a.clarify.as_ref().expect("clarify attached");
        assert!(clr.id == "clr_rich_001" && clr.prompt.is_empty() && clr.questions.len() == 1);
        assert!(ws.composer.background_task_count == 0 && !ws.composer.show_status_grip);
        assert_eq!(shell.active_tab().unwrap().status, TabActivity::NeedsInput);
        assert!(ws.scroll_to_bottom && ws.scroll_top.is_none());
        assert!(ws.composer.busy && ws.transcript.busy);
    }
    #[test]
    fn idle_presets_show_untitled_chat_tab_and_attachments_preset_registers_preview() {
        use wings_composer::attachments::attachment_preview as preview;
        use wings_shell::tab_bar::{TabMarkKind, resolve_tab_mark};
        crate::install_test_guards();
        let (mut ws, mut th) = (golden_workspace(), Theme::dark());
        let mut sh = ws.initial_shell_state(ThemeMode::Dark);
        let title = strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER;
        for id in STATE_PRESET_IDS {
            assert!(apply_state_preset(&mut ws, &mut th, &mut sh, id));
            let (idle, t) = (ws.active_session_id.is_none(), &sh.tabs[0]);
            assert!(sh.tabs.len() == 1 && t.active, "{id}");
            let kind_ok = t.closeable == !idle && (t.id == IDLE_TAB_ID) == idle;
            let grip_ok = !ws.composer.show_status_grip && ws.composer.background_task_count == 0;
            let clr = id == "transcript-clarify-card";
            let wst = [TabActivity::Idle, TabActivity::NeedsInput][usize::from(clr)];
            let mk = clr.then_some(TabMarkKind::NeedsInput);
            assert!(kind_ok && grip_ok && (!idle || t.title == title), "{id}");
            assert!(t.status == wst && resolve_tab_mark(t) == mk, "{id}");
            assert!(ws.composer.busy == clr && ws.transcript.busy == clr, "{id}");
        }
        let (idle_id, cr) = ("shell-idle-dark-1440", "chat-rich");
        assert!(apply_state_preset(&mut ws, &mut th, &mut sh, idle_id));
        use TabActivity as A;
        ws.select_session(Some(cr), Some(&mut sh));
        let t0 = &sh.tabs[0];
        assert!(sh.tabs.len() == 1 && t0.id == cr && t0.closeable && t0.status == A::Idle);
        for (sid, want, bg) in [
            ("chat-branch-child-working", A::Working, 0),
            ("chat-bg-job", A::Background, 1),
        ] {
            ws.select_session(Some(sid), Some(&mut sh));
            assert_eq!(sh.active_tab().unwrap().status, want, "{sid}");
            let cp = &ws.composer;
            assert!(
                cp.background_task_count == bg && cp.show_status_grip == (bg > 0),
                "{sid}"
            );
        }
        for (d, want) in [(A::NeedsInput, A::NeedsInput), (A::Unread, A::Idle)] {
            ws.session_dots.insert(cr.into(), d);
            ws.scroll_top = Some(12.0);
            ws.select_session(Some(cr), Some(&mut sh));
            let st = sh.active_tab().unwrap().status;
            assert!(st == want && ws.scroll_top.is_none(), "{d:?}");
        }
        ws.session_dots.remove(cr);
        ws.select_session(Some(cr), Some(&mut sh));
        assert_eq!(sh.active_tab().unwrap().status, A::Idle);
        let att = "composer-focused-attachments";
        assert!(apply_state_preset(&mut ws, &mut th, &mut sh, att));
        let px0 = preview("sample-img-1").expect("thumb");
        assert!(px0.as_bytes(0) == Some(&[246, 130, 59, 255][..]));
        assert!(preview("sample-txt-1").is_none());
    }
    #[gpui::test]
    fn clarify_preset_scrolls_transcript_to_bottom_and_resets_on_other_preset(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::RuntimeOptions as Opts;
        use crate::workspace::{ConnectionMode::Fixture, WingsWorkspace as Ws};
        use gpui::{VisualTestContext as Vcx, WindowHandle as Wh, size};
        crate::install_test_guards();
        let mk = |p: Option<&str>| {
            let state_preset = p.map(Into::into);
            Opts {
                fixture_mode: true,
                state_preset,
                ..Opts::default()
            }
        };
        let draw = |w: Wh<Ws>, v: &mut Vcx, n: usize| {
            for _ in 0..n {
                v.update(|win, a| {
                    win.refresh();
                    win.draw(a).clear(a);
                });
                v.run_until_parked();
            }
            w.read_with(v, |s, _| {
                let t = &s.transcript_scroll;
                (t.max_offset().y, t.offset().y)
            })
            .unwrap()
        };
        let set = |w: Wh<Ws>, v: &mut Vcx, p, ok| {
            let r = w.update(v, |s, _, c| assert_eq!(s.apply_preset(p, c), ok, "{p}"));
            r.unwrap();
        };
        let open = |cx: &mut gpui::TestAppContext, (w, h), p| {
            let o = mk(p);
            cx.open_window(size(px(w), px(h)), |_, c| {
                Ws::from_loaded(golden_workspace(), Fixture, o, c)
            })
        };
        let opts = mk(Some("transcript-clarify-card"));
        cx.update(|a| crate::globals::register_globals(a, opts.clone(), None));
        let win = open(cx, (1440.0, 900.0), Some("transcript-clarify-card"));
        let mut vcx = Vcx::from_window(win.into(), cx);
        let ((max_y, off_y), dot) = (draw(win, &mut vcx, 1), "portal-chat-tab-mark-needs-input");
        assert!(max_y > px(0.0) && off_y == -max_y && vcx.debug_bounds(dot).is_some());
        for (p, bot) in [
            ("overview-plain-agent-36-items", true),
            ("transcript-scroll-bottom-pill", false),
        ] {
            set(win, &mut vcx, p, true);
            let (my, oy) = draw(win, &mut vcx, 1);
            assert!(my > px(0.0) && oy == if bot { -my } else { px(0.0) }, "{p}");
        }
        set(win, &mut vcx, "overview-bot-agent-screen-off", true);
        win.read_with(&vcx, |s, _| {
            let sb = &s.workspace.sidebar;
            let p1 = sb.pinned.iter().any(|r| r.id == "chat-pin-1" && r.unread);
            let ag = sb.selected_agent.as_deref();
            assert!(sb.pinned.len() == 8 && p1 && ag == Some("bot-agent"));
            let (want, act) = (
                Some("bot-chat-001"),
                s.workspace.active_session_id.as_deref(),
            );
            assert!(sb.selected_session_id() == want && act == want);
        })
        .unwrap();
        for p in ["shell-idle-dark-1440", "composer-focused-attachments"] {
            set(win, &mut vcx, p, true);
            draw(win, &mut vcx, 1);
        }
        drop(vcx);
        let nwin = open(cx, (1200.0, 800.0), Some("narrow-width-chat"));
        cx.simulate_window_scale_factor_change(nwin.into(), 1.0);
        let mut nv = Vcx::from_window(nwin.into(), cx);
        let top = NARROW_CHAT_SCROLL_TOP_PX;
        let ((nm, no), want) = (draw(nwin, &mut nv, 3), px(-top));
        assert!(nm > px(top) && no == want, "{nm:?} {no:?}");
        for (p, ok, y) in [
            ("unknown", false, want),
            ("transcript-scroll-bottom-pill", true, px(0.0)),
            ("narrow-width-chat", true, want),
        ] {
            set(nwin, &mut nv, p, ok);
            assert_eq!(draw(nwin, &mut nv, 2).1, y, "{p}");
        }
        drop(nv);
        let (mut sc, mut sth, nar) = (golden_workspace(), Theme::dark(), "narrow-width-chat");
        let mut ssh = sc.initial_shell_state(ThemeMode::Dark);
        assert!(apply_state_preset(&mut sc, &mut sth, &mut ssh, nar));
        let plain = open(cx, (1200.0, 800.0), None);
        let py = plain.read_with(cx, |s, _| s.transcript_scroll.offset().y);
        assert_eq!(py.ok(), Some(px(0.0)));
    }
}
