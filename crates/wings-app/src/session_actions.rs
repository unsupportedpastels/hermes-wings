//! Sidebar session actions, live online guards, attachment routing, and
//! Markdown transcript export for [`WingsWorkspace`].
#[path = "agent_menu_glue.rs"]
pub(crate) mod agent_menu_glue;
#[path = "archive_undo.rs"]
pub(crate) mod archive_undo;
#[path = "connection_notice_glue.rs"]
pub(crate) mod connection_notice_glue;
#[path = "image_lightbox.rs"]
pub(crate) mod image_lightbox;
#[path = "notif_actions.rs"]
mod notif_actions;
#[path = "project_crud.rs"]
pub(crate) mod project_crud;
#[path = "prompt_history_glue.rs"]
pub(crate) mod prompt_history_glue;
#[path = "session_move_fallback.rs"]
pub(crate) mod session_move_fallback;
#[path = "submit_live_draft.rs"]
mod submit_live_draft;
use crate::bootstrap::perf_log;
use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{BorrowAppContext, ClipboardItem, Context, Focusable, Window};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;
use wings_composer::model::ComposerAction as Ca;
use wings_i18n::generated::strings as s;
use wings_protocol::credentials::os_keychain_denied;
use wings_shell::model::{NavDestination, ShellAction, TabItem, ToastTone as Tone};
use wings_sidebar::model::{SessionColor, SidebarAction as SA};
use wings_sidebar::state::session_colors::{
    MAX_SESSION_COLORS, SESSION_COLORS_PREF_KEY, is_valid_session_color_key, merge_session_colors,
    resolve_durable_session_id,
};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_webview::guards::real_web_view_denied;
type C<'a> = Context<'a, WingsWorkspace>;
pub(crate) const MOVE_PROJECT_FAILED: &str = s::SIDEBAR_PROJECTS_MOVE_FAILED;
impl WingsWorkspace {
    pub(crate) fn sidebar_extra(&mut self, act: SA, w: &mut Window, cx: &mut Context<Self>) {
        match act {
            SA::ToggleSearch if self.workspace.sidebar.apply(SA::ToggleSearch) => {
                crate::chat_search::input::on_toggle(self, w, cx);
                cx.notify();
            }
            SA::BlurSearch => crate::chat_search::input::on_blur_action(self, w, cx),
            SA::OpenSessionInNewTab(id) => _ = self.open_in_new_tab(id, w, cx),
            SA::OpenSessionInNewWindow(id) => {
                let p = if let Some(owner) = crate::chat_search::opening_owner(self, &id) {
                    owner.to_owned()
                } else if self.workspace.sidebar.context_menu.is_some() {
                    let Some(owner) = self.sidebar_mutation_profile(&id, true, cx) else {
                        return;
                    };
                    owner
                } else {
                    self.resolve_move_target(&id, None).0
                };
                if crate::live_client::helpers::open_or_focus(self, id, p, w, cx).opened() {
                    self.toast("Opened in new window", None, Tone::Neutral, cx);
                }
            }
            SA::CopySessionId(id) => self.copy_session_id(id, cx),
            SA::ToggleUnread(id) => self.toggle_unread(id, cx),
            SA::ArchiveSession(id) => self.set_session_archived(id, true, cx),
            SA::UnarchiveSession(id) => self.set_session_archived(id, false, cx),
            SA::ExportSession(id) => {
                let o = crate::export_unopened_glue::take_menu_owner(self, &id, cx);
                crate::export_unopened_glue::export_session_owned(self, id, o, cx);
            }
            SA::ExportSessionOwned(id, o) => {
                crate::export_unopened_glue::clear_menu_owner(cx);
                crate::export_unopened_glue::export_session_owned(self, id, Some(o), cx);
            }
            SA::ReloadSession(id) => {
                let o = crate::export_unopened_glue::take_menu_owner(self, &id, cx);
                session_move_fallback::reload_session(self, id, o, w, cx);
            }
            SA::ReloadSessionOwned(id, o) => {
                crate::export_unopened_glue::clear_menu_owner(cx);
                session_move_fallback::reload_session(self, id, Some(o), w, cx);
            }
            SA::OpenOwnedContextMenu(sid, p, a, o) => {
                use crate::export_unopened_glue::dispatch_context_menu_action;
                dispatch_context_menu_action(self, sid, p, a, Some(o), w, cx);
            }
            SA::OpenContextMenu {
                session_id,
                pinned,
                anchor,
            } => {
                crate::export_unopened_glue::dispatch_context_menu_action(
                    self, session_id, pinned, anchor, None, w, cx,
                );
            }
            SA::DismissContextMenu => {
                crate::export_unopened_glue::clear_menu_owner(cx);
                if self.workspace.sidebar.apply(SA::DismissContextMenu) {
                    cx.notify();
                }
            }
            SA::ToggleTabBar => {
                self.dismiss_sidebar_menus();
                self.handle_shell_action(ShellAction::ToggleTabBar, w, cx);
            }
            SA::AgentComputer(key) => {
                self.dismiss_sidebar_menus();
                crate::device_page::open(self, &key, w, cx);
            }
            SA::OpenAgentMenu(key, anchor) => {
                self.workspace.sidebar.menu_agent_elsewhere =
                    crate::device_page::gateway_of(self, &key, cx).is_some();
                if wings_sidebar::agents::agents_extra::open_agent_menu(
                    &mut self.workspace.sidebar,
                    &key,
                    anchor,
                ) {
                    cx.notify();
                }
            }
            SA::SetAgentHidden(key, hidden) => {
                let dismissed = self.dismiss_sidebar_menus();
                if !self.set_sidebar_agent_hidden(&key, hidden, cx) && dismissed {
                    cx.notify();
                }
            }
            SA::ProfileMenu(action) => agent_menu_glue::handle_profile_menu(self, action, w, cx),
            SA::SetSessionColor { ref session_id, .. }
            | SA::MoveSessionToProject { ref session_id, .. }
                if self
                    .sidebar_mutation_profile(session_id, false, cx)
                    .is_none() => {}
            SA::SetSessionColor { session_id, color } => {
                self.set_session_color(session_id, color, cx)
            }
            SA::MoveSessionToProject {
                session_id,
                project_id,
            } => self.move_session_to_project(session_id, project_id, cx),
            SA::SetContextSubmenu(submenu) => crate::remote_chats::set_submenu(self, submenu, cx),
            SA::ChatList(action) => crate::chat_search::run_list_action(self, action, w, cx),
            other if project_crud::dispatch_action(self, &other, w, cx) => {}
            other if crate::server_label::dispatch_sidebar_action(self, &other, w, cx) => {}
            other => _ = self.workspace.sidebar.apply(other).then(|| cx.notify()),
        }
    }
    pub(crate) fn open_att(&mut self, id: String, mut w: Option<&mut Window>, cx: &mut C<'_>) {
        let s = id.trim();
        if super::browser_pane::is_web_href(s) {
            super::browser_pane::open_link(self, s, w, cx);
        } else if !s.is_empty()
            && (crate::live_client::media_fetch::viewport::retry_attachment(self, s, cx)
                || image_lightbox::try_open(self, s, w.as_deref_mut(), cx))
        {
        } else if let Some(win) = w.filter(|_| !s.is_empty()) {
            self.navigate_to(NavDestination::Library, Instant::now(), win, cx);
        } else if !s.is_empty() {
            let m = Some(format!("Open Library to view {s}."));
            self.toast("Attachment", m, Tone::Neutral, cx);
        }
    }
    pub(crate) fn open_composer_settings(&mut self, a: Ca, w: Option<&mut Window>, cx: &mut C<'_>) {
        let route = match a {
            Ca::OpenModelSettings => Some("/settings?tab=config:model"),
            Ca::OpenVoiceSettings => Some("/settings?tab=config:voice"),
            Ca::OpenApprovalSettings => Some("/settings?tab=config:safety"),
            _ => None,
        };
        let dismissed = self.workspace.composer.apply_action(a);
        if let Some(win) = w {
            match route {
                Some(path) => self.open_settings_route(path, win, cx),
                None => self.navigate_to(NavDestination::Settings, Instant::now(), win, cx),
            }
        } else if dismissed {
            cx.notify();
        }
    }
    pub(crate) fn close_command_palette(
        &mut self,
        restore_focus: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let had_palette_focus = window.as_deref().is_some_and(|w| {
            self.palette
                .input()
                .is_some_and(|i| i.focus_handle(cx).is_focused(w))
        });
        crate::palette::closed(self, cx);
        self.shell.apply_action(&ShellAction::CloseCommandPalette);
        let should_restore = std::mem::take(&mut self.palette_return_composer) && restore_focus;
        if !restore_focus {
            crate::focus_return::suppress_closing_restore(self);
        }
        let blocked = crate::prompt_suggestion_glue::has_blocking_overlay(self);
        if should_restore
            && self.shell.active_nav.is_native()
            && !blocked
            && let Some(window) = window
        {
            self.restore_chats_focus(window, cx);
        } else if had_palette_focus
            && !blocked
            && let Some(window) = window
        {
            self.restore_root_focus(Some(window), cx);
        }
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
        cx.notify();
    }
    pub(crate) fn restore_chats_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.sidebar.search_focused {
            self.restore_root_focus(Some(window), cx);
        } else if self.shows_connect_card() {
            self.focus_gateway_input(window, cx);
        } else if self.connection_mode == ConnectionMode::Connected || !self.is_live_mode() {
            self.focus_composer(window, cx);
        } else {
            self.workspace.composer.focused = false;
            self.restore_root_focus(Some(window), cx);
        }
    }
    pub(crate) fn sync_view_menu_commands(&mut self) {
        let connected = self.connection_mode == ConnectionMode::Connected;
        session_move_fallback::sync_view_menu_commands(self, connected);
    }
    pub(crate) fn sync_roster_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::live_client::fleet_roster_fetch::sync_roster_snapshot(self, window, cx);
    }
    pub(crate) fn dispatch_shell_command(&mut self, cmd_id: &str, w: &mut Window, cx: &mut C<'_>) {
        if crate::plugin_host::contrib::run_command(self, cmd_id, w, cx)
            || self.handle_status_bar_command(cmd_id, cx)
            || self.handle_notification_command(cmd_id, w, cx)
            || self.handle_nav_retry_command(cmd_id, w, cx)
            || self.handle_compact_command(cmd_id, cx)
            || self.handle_native_command(cmd_id, cx)
            || project_crud::sidebar_projects::handle_command(self, cmd_id, cx)
            || crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::handle_command(
                self, cmd_id, cx,
            )
            || self.handle_profile_switch_command(cmd_id, w, cx)
            || session_move_fallback::handle_view_menu_command(self, cmd_id, w, cx)
            || crate::chat_search::run_palette_chat(self, cmd_id, w, cx)
            || crate::palette::run(self, cmd_id, w, cx)
            || crate::shell_links::run_tab_command(self, cmd_id, w, cx)
        {
            return;
        }
        if let Some(tid) = cmd_id.strip_prefix(archive_undo::CMD_UNDO_ARCHIVE_PREFIX) {
            if !tid.is_empty() {
                archive_undo::undo_archived_toast(self, tid, cx);
            }
            return;
        }
        let now = Instant::now();
        match cmd_id {
            "cmd:connect" if self.connection_mode == ConnectionMode::Connected => {
                self.open_gateway_settings_page(w, cx);
            }
            "cmd:connect" => {
                self.workspace.sidebar.search_focused = false;
                self.navigate_to(NavDestination::Chats, now, w, cx);
                if self.connection_mode == ConnectionMode::Disconnected {
                    self.focus_gateway_input(w, cx);
                }
            }
            "cmd:disconnect" => {
                if self.is_live_mode() && self.connection_mode == ConnectionMode::Connected {
                    archive_undo::clear_window(cx.entity_id());
                    self.disconnect(cx);
                } else {
                    self.open_gateway_settings_page(w, cx);
                }
            }
            "cmd:connections" => self.open_gateway_settings_page(w, cx),
            crate::server_label::CMD_RENAME_SERVER => {
                crate::server_label::open_primary(self, w, cx)
            }
            archive_undo::CMD_UNDO_ARCHIVE => archive_undo::undo_latest_archive(self, cx),
            "cmd:toggle-theme" => self.toggle_theme(cx),
            "cmd:skin-portal" => self.select_skin("portal", cx),
            "cmd:skin-noir" => self.select_skin("noir", cx),
            "cmd:skin-mono" => self.select_skin("mono", cx),
            "cmd:open-settings" => self.navigate_to(NavDestination::Settings, now, w, cx),
            connection_notice_glue::RECONNECT_NOW_CMD => {
                connection_notice_glue::retry_active_connection(self, Some(w), cx);
            }
            _ => self.run_command(cmd_id, w, cx),
        }
    }
    fn shows_connect_card(&self) -> bool {
        self.is_live_mode()
            && self.connection_mode != ConnectionMode::Connected
            && self.workspace.transcript.messages.is_empty()
    }
    fn focus_gateway_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_focus_root = false;
        self.workspace.composer.focused = false;
        let handle = self.gateway_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }
    fn select_skin(&mut self, slug: &str, cx: &mut Context<Self>) {
        self.apply_skin(slug, cx);
        self.secondary.sync_theme(self.theme, cx);
        crate::theme_glue::commit(self, cx);
        cx.notify();
    }
    pub(crate) fn toast(
        &mut self,
        title: &str,
        msg: Option<String>,
        tone: Tone,
        cx: &mut Context<Self>,
    ) {
        self.push_toast(title, msg, tone);
        cx.notify();
    }
    pub(crate) fn dismiss_sidebar_menus(&mut self) -> bool {
        let sb = &mut self.workspace.sidebar;
        sb.apply(SA::DismissContextMenu) | sb.close_filter_menu()
    }
    pub(crate) fn open_in_new_tab(&mut self, sid: String, w: &mut Window, cx: &mut C<'_>) -> bool {
        self.open_in_new_tab_opt(sid, Some(w), cx)
    }
    pub(crate) fn open_in_new_tab_opt(
        &mut self,
        sid: String,
        w: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.dismiss_sidebar_menus();
        let Some(clean) =
            crate::live_project_rows::subagent_delegate_sync::sanitize_session_id(&sid)
        else {
            cx.notify();
            return false;
        };
        let sid = clean.to_owned();
        self.cancel_voice();
        self.image_lightbox.clear();
        crate::workspace_mutations::group_chat_glue::close_active_room(self, cx);
        if self.is_live_mode() {
            if !self.is_live_online(cx) {
                let m = "Connect to a Hermes server first";
                self.toast(m, None, Tone::Neutral, cx);
                return false;
            }
            self.flush_live_draft(cx);
            perf_log::begin_session_switch(&sid);
            let p = crate::chat_search::owner_of(self, &sid);
            let scoped = crate::chat_search::opening_owner(self, &sid).is_some();
            let here = self.workspace.active_profile == p;
            let opened = cx.update_global::<ClientGlobal, _>(|g, _| {
                let opened = g.0.open_session_in_new_tab(&p, &sid);
                if !opened && !scoped && here {
                    g.0.open_session(&sid);
                }
                opened
            });
            if scoped && !opened {
                return false;
            }
            if let Some(win) = w {
                self.sync_live_after(win, cx);
            } else {
                self.project_client_now(cx);
                perf_log::check_live_session_ready(&cx.global::<ClientGlobal>().0, &self.workspace);
                cx.notify();
            }
            return true;
        }
        let t = self.session_title_for(&sid);
        let lbl = if t.trim().is_empty() { sid.clone() } else { t };
        let mut tab = TabItem::new(sid.clone(), lbl);
        tab.agent_label = Some(self.workspace.overview.agent.display_name.clone());
        self.shell.open_tab(tab);
        perf_log::begin_session_switch(&sid);
        self.workspace
            .select_session(Some(&sid), Some(&mut self.shell));
        perf_log::finish_session_switch(&sid, self.workspace.transcript.messages.len());
        cx.notify();
        true
    }
    pub(crate) fn copy_session_id(&mut self, sid: String, cx: &mut Context<Self>) {
        self.dismiss_sidebar_menus();
        if !sid.trim().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
            self.push_toast("Copied", Some(sid), Tone::Success);
        }
        cx.notify();
    }
    fn toggle_unread(&mut self, sid: String, cx: &mut Context<Self>) {
        let Some(p) = self.sidebar_mutation_profile(&sid, false, cx) else {
            return;
        };
        self.dismiss_sidebar_menus();
        if sid.trim().is_empty() {
            return cx.notify();
        }
        let next = !self.workspace.sidebar.is_session_unread(&sid);
        self.workspace.sidebar.apply(SA::ToggleUnread(sid.clone()));
        if self.is_live_mode() && cx.has_global::<ClientGlobal>() {
            cx.update_global::<ClientGlobal, _>(|g, _| g.0.set_tab_unread(&p, &sid, next));
            self.live.last_projection_key = None;
        }
        cx.notify();
    }
    fn set_session_archived(&mut self, sid: String, archived: bool, cx: &mut Context<Self>) {
        let Some(p) = self.sidebar_mutation_profile(&sid, false, cx) else {
            return;
        };
        session_move_fallback::set_session_archived_for(self, p, sid, archived, cx);
    }
    fn move_session_to_project(
        &mut self,
        sid: String,
        project_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_sidebar_menus();
        if matches!(sid.trim(), "" | "." | "..") {
            return cx.notify();
        }
        let target_pid = project_id.as_deref().map(str::trim);
        if matches!(target_pid, Some("" | "." | "..")) {
            return cx.notify();
        }
        if !self.is_live_mode() {
            return cx.notify();
        }
        if !self.is_live_online(cx) {
            let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
            return self.toast(MOVE_PROJECT_FAILED, m, Tone::Warning, cx);
        }
        if os_keychain_denied() || real_web_view_denied() {
            return cx.notify();
        }
        self.move_session_to_project_live(sid, target_pid.map(str::to_owned), cx);
    }
    pub(super) fn move_session_to_project_live(
        &mut self,
        sid: String,
        target_pid: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let profile = self.resolve_move_target(&sid, None).0;
        let mv = session_move_fallback::Move {
            profile,
            session: sid,
            project: target_pid,
            announce: true,
        };
        session_move_fallback::file_session(self, mv, cx);
    }
    pub(crate) fn resolve_move_target(
        &self,
        sid: &str,
        target_pid: Option<&str>,
    ) -> (String, Option<String>) {
        use wings_sidebar::model::{BranchClusterModel as Bc, ChatRowModel as Cr, ProjectRowModel};
        fn trim(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|s| !s.is_empty())
        }
        fn hit(r: &Cr, sid: &str) -> bool {
            r.id == sid || r.matches_stored_id(sid)
        }
        fn in_cs<'a>(cs: &'a [Bc], sid: &str) -> Option<&'a Cr> {
            cs.iter()
                .flat_map(|c| [&c.parent].into_iter().chain(&c.children))
                .find(|r| hit(r, sid))
        }
        fn in_ps<'a>(ps: &'a [ProjectRowModel], sid: &str) -> Option<&'a Cr> {
            ps.iter().find_map(|p| {
                in_cs(&p.clusters, sid).or_else(|| p.sessions.iter().find(|r| hit(r, sid)))
            })
        }
        let sb = &self.workspace.sidebar;
        let mut proj_keys: Vec<&str> = sb.agent_projects.keys().map(String::as_str).collect();
        proj_keys.sort_unstable();
        let mut clus_keys: Vec<&str> = sb.agent_clusters.keys().map(String::as_str).collect();
        clus_keys.sort_unstable();
        let ws_conn = wings_protocol::sidebar_model::normalize_pin_connection_id(Some(
            &self.workspace.connection_id,
        ));
        let same_conn = |r: &Cr| {
            wings_protocol::sidebar_model::session_owner_connection(
                r.connection_id.as_deref(),
                Some(ws_conn),
            ) == ws_conn
        };
        let profile = sb
            .pinned
            .iter()
            .find(|r| hit(r, sid) && same_conn(r))
            .or_else(|| sb.pinned.iter().find(|r| hit(r, sid)))
            .or_else(|| in_ps(&sb.projects, sid))
            .or_else(|| in_cs(&sb.clusters, sid))
            .and_then(|r| trim(r.profile.as_deref()))
            .or_else(|| {
                proj_keys.into_iter().find_map(|k| {
                    in_ps(sb.agent_projects.get(k)?, sid)
                        .and_then(|r| trim(r.profile.as_deref()).or_else(|| trim(Some(k))))
                })
            })
            .or_else(|| {
                clus_keys.into_iter().find_map(|k| {
                    in_cs(sb.agent_clusters.get(k)?, sid)
                        .and_then(|r| trim(r.profile.as_deref()).or_else(|| trim(Some(k))))
                })
            })
            .or_else(|| sb.search_result_owner(sid))
            .unwrap_or(&self.workspace.active_profile)
            .to_owned();
        let target_name = target_pid.map(|pid| {
            let list = sb.agent_projects.get(&profile).unwrap_or(&sb.projects);
            list.iter()
                .chain(sb.projects.iter())
                .find(|p| p.id == pid)
                .map_or_else(|| pid.to_owned(), |p| p.name.clone())
        });
        (profile, target_name)
    }
    pub(crate) fn set_session_color(
        &mut self,
        sid: String,
        color: Option<SessionColor>,
        cx: &mut C<'_>,
    ) {
        let trimmed = sid.trim().to_owned();
        let sb = &mut self.workspace.sidebar;
        let durable = resolve_durable_session_id(sb, &trimmed);
        let prev = sb.session_colors.get(&durable).copied();
        let changed = sb.apply(SA::SetSessionColor {
            session_id: sid,
            color,
        });
        let can_write = is_valid_session_color_key(&trimmed)
            && (prev != color || color.is_none())
            && self.options.state_preset.is_none()
            && !os_keychain_denied()
            && !real_web_view_denied();
        if can_write && let Some(p) = crate::prefs::default_path() {
            let mut map = crate::prefs::load_shared_ui_prefs()
                .get(SESSION_COLORS_PREF_KEY)
                .map_or_else(HashMap::new, |raw| decode_session_colors_json(raw));
            merge_session_colors(&mut map, &sb.session_colors, &durable, &trimmed, color);
            let val = (!map.is_empty()).then(|| encode_session_colors_json(&map));
            let updates = BTreeMap::from([(SESSION_COLORS_PREF_KEY.to_owned(), val)]);
            let _ = crate::prefs::schedule_shared_ui_prefs_update(&p, &updates);
        }
        if changed {
            cx.notify();
        }
    }
    pub(crate) fn prompt_and_write_export(
        &mut self,
        title: String,
        sid: String,
        md: String,
        cx: &mut Context<Self>,
    ) {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let dir = home.map_or_else(|| PathBuf::from("."), PathBuf::from);
        let name = export_filename(&title, &sid);
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(Some(p))) = rx.await else { return };
            let lbl = p.file_name().map_or(name, |n| n.to_string_lossy().into());
            let (wr, bg) = (write_export_markdown, cx.background_executor());
            let res = bg.spawn(async move { wr(&p, &md) }).await;
            let _ = weak.update(cx, |ws, cx| match res {
                Ok(()) => ws.toast("Exported", Some(lbl), Tone::Success, cx),
                Err(e) => {
                    let msg = archive_undo::sanitize_live_error(ws, &e, cx);
                    ws.toast("Export failed", msg, Tone::Warning, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }
}
fn write_export_markdown(path: &Path, md: &str) -> Result<(), String> {
    crate::upstream::bridge_ops::themes::atomic_write_0600(path, md.as_bytes())
        .map_err(|e| crate::runtime::sanitize_error_message(&e.to_string(), &[]))
}
/// Encodes session color overrides using Desktop's `Record<string, string>` JSON format
/// (`session-color.ts:14-18`, sorted keys, bounded by `MAX_SESSION_COLORS`).
pub(crate) fn encode_session_colors_json(colors: &HashMap<String, SessionColor>) -> String {
    let mut sorted: BTreeMap<&str, &str> = colors
        .iter()
        .filter(|(k, _)| is_valid_session_color_key(k))
        .map(|(k, &v)| (k.as_str(), v.as_str()))
        .collect();
    while sorted.len() > MAX_SESSION_COLORS {
        sorted.pop_last();
    }
    let cap = crate::prefs::MAX_SHARED_UI_PREF_VALUE_BYTES;
    loop {
        let enc = serde_json::to_string(&sorted).unwrap_or_else(|_| "{}".into());
        if enc.len() <= cap || sorted.pop_last().is_none() {
            return enc;
        }
    }
}
/// Decodes Desktop's `hermes.desktop.sessionColors` JSON object, ignoring unknown color IDs,
/// non-string values, and invalid keys.
pub(crate) fn decode_session_colors_json(raw: &str) -> HashMap<String, SessionColor> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return HashMap::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| {
            is_valid_session_color_key(&k)
                .then(|| v.as_str().and_then(SessionColor::from_id).map(|c| (k, c)))
                .flatten()
        })
        .take(MAX_SESSION_COLORS)
        .collect()
}
#[cfg(test)]
fn persist_session_colors_to(
    path: &Path,
    current: &HashMap<String, SessionColor>,
    durable: &str,
    raw_id: &str,
    updated: Option<SessionColor>,
) -> std::io::Result<bool> {
    let mut map = crate::prefs::load_shared_ui_prefs_from(path)
        .get(SESSION_COLORS_PREF_KEY)
        .map_or_else(HashMap::new, |raw| decode_session_colors_json(raw));
    merge_session_colors(&mut map, current, durable, raw_id, updated);
    let val = (!map.is_empty()).then(|| encode_session_colors_json(&map));
    let updates = BTreeMap::from([(SESSION_COLORS_PREF_KEY.to_owned(), val)]);
    crate::prefs::update_shared_ui_prefs_to(path, &updates)
}
/// Formats `messages` under `title` as clean Markdown for session export.
pub(crate) fn export_transcript_markdown(title: &str, messages: &[TranscriptMessage]) -> String {
    let h = title.trim();
    let mut out = format!("# {}\n", if h.is_empty() { "Untitled chat" } else { h });
    for m in messages {
        let who = match m.role {
            MessageRole::User => "You",
            MessageRole::Assistant => "Assistant",
            MessageRole::System => "System",
        };
        let _ = write!(out, "\n**{who}:** {}\n", m.content.trim_end());
    }
    out
}
fn export_filename(title: &str, sid: &str) -> String {
    let src = if title.trim().is_empty() { sid } else { title };
    let map = |c: char| match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => c.to_ascii_lowercase(),
        _ => '-',
    };
    let slug: String = src.trim().chars().take(48).map(map).collect();
    let clean = slug.trim_matches('-');
    format!("{}.md", if clean.is_empty() { "chat" } else { clean })
}
#[cfg(test)]
#[path = "connection_apply_tests.rs"]
mod connection_apply_tests;
#[cfg(test)]
#[path = "connection_notice_tests.rs"]
mod connection_notice_tests;
#[cfg(test)]
#[path = "diagram_modal_tests.rs"]
mod diagram_modal_tests;
#[cfg(test)]
#[path = "workspace_hooks_tests.rs"]
mod hooks_tests;
#[cfg(test)]
#[path = "image_lightbox_tests.rs"]
mod image_lightbox_tests;
#[cfg(test)]
#[path = "session_actions/search_open_tests.rs"]
mod search_open_tests;
#[cfg(test)]
#[path = "session_actions_tests.rs"]
mod tests;
#[cfg(test)]
mod session_color_tests {
    use super::*;
    use crate::{install_test_guards, prefs};
    pub(super) fn check_workspace_submenus_and_colors(
        ws: &mut WingsWorkspace,
        w: &mut Window,
        cx: &mut C<'_>,
    ) {
        use wings_sidebar::model::ContextSubmenu as CS;
        let sc = |color| SA::SetSessionColor {
            session_id: "s-1".into(),
            color,
        };
        ws.handle_sidebar_action(SA::SetMoveToProjectSubmenu(true), w, cx);
        assert_eq!(ws.workspace.sidebar.active_submenu, Some(CS::MoveToProject));
        ws.handle_sidebar_action(SA::SetContextSubmenu(Some(CS::Appearance)), w, cx);
        assert_eq!(ws.workspace.sidebar.active_submenu, Some(CS::Appearance));
        ws.handle_sidebar_action(sc(Some(SessionColor::Red)), w, cx);
        let sb = &ws.workspace.sidebar;
        assert!(sb.context_menu.is_none() && sb.active_submenu.is_none());
        assert_eq!(sb.session_colors.get("s-1"), Some(&SessionColor::Red));
        assert_ne!(ws.shell.active_nav, NavDestination::Settings);
        ws.handle_sidebar_action(sc(None), w, cx);
        assert!(ws.workspace.sidebar.session_colors.is_empty());
    }
    #[test]
    fn session_colors_json_matches_desktop_and_ignores_unknown_ids() {
        install_test_guards();
        let (enc, dec) = (encode_session_colors_json, decode_session_colors_json);
        let map = HashMap::from([
            ("s-b".into(), SessionColor::Blue),
            ("s-a".into(), SessionColor::Red),
        ]);
        let want = r#"{"s-a":"hsl(0 68% 58%)","s-b":"hsl(240 68% 58%)"}"#;
        let noisy = r#"{"s-a":"hsl(0 68% 58%)","bad":"unknown","num":1,"":"hsl(0 68% 58%)"}"#;
        assert!(enc(&HashMap::new()) == "{}" && enc(&map) == want && dec(want) == map);
        assert_eq!(dec(noisy).get("s-a"), Some(&SessionColor::Red));
        assert!(dec(noisy).len() == 1 && dec("bad").is_empty() && dec("[]").is_empty());
        assert!(os_keychain_denied() && prefs::default_path().is_none());
        let dir = std::env::temp_dir().join(format!("wings-sc-{}", std::process::id()));
        let path = dir.join(prefs::PREFS_FILE_NAME);
        assert!(prefs::is_allowed_shared_ui_pref_key(
            SESSION_COLORS_PREF_KEY
        ));
        assert!(persist_session_colors_to(&path, &map, "s-a", "s-a", None).unwrap());
        let saved = prefs::load_shared_ui_prefs_from(&path);
        assert!(saved.contains_key(SESSION_COLORS_PREF_KEY));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
