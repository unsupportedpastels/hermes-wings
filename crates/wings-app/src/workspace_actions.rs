//! Action dispatch, live-gateway mutation routing, hover-card grace timers, and
//! secondary-surface eviction scheduling for [`crate::workspace::WingsWorkspace`].
#[path = "overview_actions.rs"]
pub(crate) mod overview_actions;
pub(crate) use overview_actions::browser_pane;
#[path = "secondary_closed.rs"]
pub(crate) mod closed_page;
#[path = "picker_select_glue.rs"]
mod picker_select_glue;
#[path = "reply_glue.rs"]
pub(crate) mod reply_glue;
#[path = "routine_toggle_tests.rs"]
pub(crate) mod routine_toggle;
#[path = "session_actions.rs"]
pub(crate) mod session_actions;
#[cfg(test)]
#[path = "sidebar_mutation_tests.rs"]
mod sidebar_mutation_tests;
#[path = "tool_card_glue.rs"]
pub(crate) mod tool_card_glue;
#[path = "workspace_actions_transcript.rs"]
mod transcript_dispatch;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue;
use crate::live_project::live_project_glue::picker_usage_glue as pug;
use crate::live_project_rows::active_model_for;
use crate::prompt_suggestion_glue::slash_at_glue::accept_completion_and_sync;
pub(crate) use crate::tab_actions as tab_glue;
use crate::workspace::{
    ConnectionMode, WingsWorkspace, find_glue, selection_glue, workspace_scroll,
};
use crate::workspace_mutations::group_chat_glue::close_active_room;
use crate::{bootstrap::perf_log, clarify_input_glue as clarify, image_context_menu};
use gpui::{BorrowAppContext, Context, Focusable, Global, Window};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use wings_composer::model::{ComposerAction, ComposerMenu, EffortOption};
use wings_composer::view::edit_banner::{find_edit_row, prepare_edit_submit_input as prep_edit};
use wings_overview::model::RoutineRowModel;
use wings_protocol::core::effort::OptionToggle;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::{NavDestination, ShellAction, ToastTone};
use wings_shell::narrow::Side;
use wings_sidebar::model::{SidebarAction, decode_fleet_agent_target};
use wings_transcript::HoverController;
use wings_transcript::model::{HoverAnchor, MessageRole, TranscriptAction};
type C<'a> = Context<'a, WingsWorkspace>;
type Ta = TranscriptAction;
type Ca = ComposerAction;
#[derive(Default)]
struct ModelPickerLoads(HashSet<(u64, u128, String, String)>);
impl Global for ModelPickerLoads {}
fn thinking_effort_for(c: &Client, on: bool) -> Option<&'static str> {
    if !on {
        return Some("none");
    }
    let eo = c.effort_options(c.tabs.get(c.selected)?)?;
    (eo.default != "none" && eo.choices().any(|x| x == eo.default))
        .then_some(eo.default)
        .or_else(|| eo.choices().find(|&x| x != "none"))
}
const RECOVERY_GUIDE: &str = "https://hermes-agent.nousresearch.com/docs/user-guide/session-storage-recovery#when-the-three-steps-do-not-work";

impl WingsWorkspace {
    /// Applies a [`ShellAction`] emitted by the nav rail, tab bar, status bar,
    /// command palette, or toast stack.
    pub fn handle_shell_action(&mut self, action: ShellAction, w: &mut Window, cx: &mut C<'_>) {
        if let ShellAction::PointAtNav(page) = action {
            return crate::secondary::ahead::point_at(self, page, w, cx);
        }
        let side = match action {
            ShellAction::ToggleSidebar => Some(Side::Left),
            ShellAction::ToggleOverview => Some(Side::Right),
            _ => None,
        };
        if side.is_some_and(|side| crate::narrow_glue::toggle(self, side, cx)) {
            return;
        }
        if matches!(action, ShellAction::ToggleOverview)
            && crate::right_panel::toggle_panel(self, cx)
        {
            return;
        }
        let prev_edit = self.active_edit_scope();
        let closing = tab_glue::capture_closing_tab_scopes(self, &action);
        self.run_shell_action(action, w, cx);
        self.clear_edit_if_scope_changed(&prev_edit);
        for scope in closing {
            reply_glue::remove_captured_scope(self, scope, cx);
        }
        reply_glue::sync_active(self, cx);
        browser_pane::sync_scope(self, cx);
        clarify::clear_if_stale(self, Some(w), cx);
        find_glue::sync_scope(self, Some(w), cx);
    }
    fn run_shell_action(&mut self, action: ShellAction, window: &mut Window, cx: &mut C<'_>) {
        if self.is_live_mode()
            && matches!(action, ShellAction::ToggleTabMenu)
            && !self.shell.tab_menu_open
        {
            self.sync_view_menu_commands();
        }
        match action {
            ShellAction::SelectNav(NavDestination::Notifications) => {
                return self.open_notifications(Instant::now(), window, cx);
            }
            ShellAction::SelectNav(d) => {
                if !crate::rail_glue::open_machines(self, d, window, cx) {
                    self.navigate_to(d, Instant::now(), window, cx);
                }
                return;
            }
            ShellAction::ToggleSidebar => return self.toggle_sidebar(cx),
            ShellAction::SelectTab(id) => {
                close_active_room(self, cx);
                crate::voice_ctrl::cancel_if_tab_changes(self, &id);
                if self.is_live_mode() && cx.has_global::<Pcg>() {
                    if let Some(view_id) = self.live.tab_view_ids.get(&id).copied() {
                        self.flush_live_draft_now(cx);
                        cx.update_global::<Pcg, _>(|global, _| {
                            if let Some(idx) = global.0.index_of(view_id) {
                                global.0.select(idx);
                            }
                        });
                        self.sync_live_after(window, cx);
                    }
                } else {
                    self.shell.select_tab(&id);
                    self.workspace
                        .select_session(Some(&id), Some(&mut self.shell));
                    self.workspace.transcript.error_banner = None;
                }
                if !self.shell.active_nav.is_native() {
                    self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
                    return;
                }
            }
            ShellAction::NewTab => {
                self.start_new_chat(window, cx);
                if !self.shell.active_nav.is_native() {
                    self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
                }
                return;
            }
            act @ (ShellAction::CloseTab(_)
            | ShellAction::CloseOtherTabs(_)
            | ShellAction::CloseTabsToRight(_)) => {
                if tab_glue::close_tabs_action(self, &act, window, cx) {
                    return;
                }
            }
            ShellAction::ToggleTabList => crate::tab_menu_glue::toggle_list(self, window, cx),
            act @ ShellAction::OpenTabMenu(..) => {
                self.shell.apply_action(&act);
                crate::tab_menu_glue::opened(self, window, cx);
            }
            ShellAction::DropTabs { ids, to } => {
                crate::window_tabs::drop_tabs(self, &ids, to, window, cx);
            }
            ShellAction::ReopenClosedTab => {
                if tab_glue::reopen_closed_tab(self, window, cx) {
                    return;
                }
            }
            ShellAction::OpenCommandPalette => {
                if !self.shell.command_palette_open {
                    self.toggle_command_palette(window, cx);
                }
                return;
            }
            ShellAction::CloseCommandPalette => {
                return self.close_command_palette(true, Some(window), cx);
            }
            ShellAction::HighlightCommand(_) | ShellAction::CommandPaletteBack => {
                let back = matches!(action, ShellAction::CommandPaletteBack);
                self.shell.apply_action(&action);
                if back {
                    crate::palette::sync_input(self, cx);
                }
                crate::palette::follow_highlight(self, cx);
            }
            ShellAction::RunCommand(cmd_id) => {
                if crate::palette::choose(self, &cmd_id, window, cx) {
                    return;
                }
                self.close_command_palette(false, Some(window), cx);
                self.dispatch_shell_command(&cmd_id, window, cx);
                return;
            }
            ShellAction::OpenChipMenu(kind, at) => {
                return crate::status_menu::open(self, kind, at, window, cx);
            }
            ShellAction::PickChipMenu(id) => {
                return crate::status_menu::pick(self, &id, window, cx);
            }
            ShellAction::CloseChipMenu => return crate::status_menu::close(self, window, cx),
            ShellAction::LeaveSheet => return crate::narrow_glue::leave(self, cx),
            ShellAction::OpenSettingsRoute(route) => {
                return self.open_settings_route(route, window, cx);
            }
            ShellAction::ToggleStatusBar => {
                self.shell.apply_action(&action);
                self.sync_status_bar(cx);
                self.persist_ui_prefs();
            }
            other if crate::prefs::is_persisted_shell_action(&other) => {
                self.shell.apply_action(&other);
                self.persist_ui_prefs();
            }
            ShellAction::DismissToast(id) => {
                crate::toast_life::close(self, &id, cx);
            }
            ShellAction::ClearToasts => crate::toast_life::clear(self, cx),
            ShellAction::CopyToastDetail(id) => crate::toast_life::copy_detail(self, id, cx),
            ShellAction::OpenPluginRoute(route) => {
                return self.open_plugin_route(route, window, cx);
            }
            ShellAction::InvokePluginStatus { plugin_id, item_id }
            | ShellAction::InvokePluginTitlebarTool { plugin_id, item_id } => {
                return self.invoke_plugin_item(plugin_id, item_id, cx);
            }
            other => self.shell.apply_action(&other),
        }
        cx.notify();
    }
    fn finish_new_chat(&mut self, nav: bool, w: &mut Window, cx: &mut Context<Self>) {
        close_active_room(self, cx);
        self.workspace.composer.editing_message = None;
        self.workspace.composer.text.clear();
        self.workspace.composer.dismiss_completions();
        self.flush_live_draft(cx);
        self.sync_composer_input(cx);
        if nav && !self.shell.active_nav.is_native() {
            self.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        }
        reply_glue::sync_active(self, cx);
        clarify::clear(self, Some(w), cx);
        self.focus_composer(w, cx);
        cx.notify();
    }
    pub(crate) fn open_agent(
        &mut self,
        prof: String,
        new_chat: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_chat && self.workspace.sidebar.creating_agent_chat.as_ref() == Some(&prof) {
            return;
        }
        let closed = self.workspace.sidebar.close_filter_menu();
        self.cancel_voice();
        close_active_room(self, cx);
        self.group_chats.sidebar.selected_key = None;
        crate::default_agent::note_pick(cx.entity_id(), cx);
        if let Some((cid, target)) = decode_fleet_agent_target(&prof) {
            self.flush_live_draft_now(cx);
            let gen_id = self.live.connection_generation;
            fleet_sidebar_glue::select_fleet_agent(self, cid, target, w, cx);
            if new_chat && self.live.connection_generation != gen_id {
                self.workspace.sidebar.creating_agent_chat = Some(prof);
                self.finish_new_chat(true, w, cx);
            } else if closed {
                cx.notify();
            }
            return;
        }
        if self.is_live_mode() {
            self.flush_live_draft_now(cx);
            let ok = cx.has_global::<Pcg>()
                && cx.update_global::<Pcg, _>(|g, _| g.0.new_agent_tab(&prof));
            if ok {
                self.begin_profile_switch_indicator(&prof, w, cx);
                self.sync_live_after(w, cx);
                if new_chat {
                    self.finish_new_chat(true, w, cx);
                }
            } else if closed {
                cx.notify();
            }
            return;
        }
        if !self.workspace.select_agent(&prof, Some(&mut self.shell)) {
            if closed {
                cx.notify();
            }
            return;
        }
        if new_chat {
            self.workspace.create_new_chat(Some(&mut self.shell));
            return self.finish_new_chat(true, w, cx);
        }
        let sb = &self.workspace.sidebar;
        let p = sb.pinned.first().map(|r| &r.id);
        let id = p.or_else(|| sb.clusters.first().map(|c| &c.parent.id));
        let id = id.cloned();
        let sh = Some(&mut self.shell);
        self.workspace.select_session(id.as_deref(), sh);
        cx.notify();
    }
    pub(crate) fn start_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.sidebar.close_filter_menu();
        self.cancel_voice();
        if self.is_live_mode() {
            if !self.is_live_online(cx) {
                self.push_toast("Connect to a Hermes server first", None, ToastTone::Neutral);
                return cx.notify();
            }
            if crate::default_agent::open_for_new_chat(self, window, cx) {
                return;
            }
            self.flush_live_draft_now(cx);
            cx.update_global::<Pcg, _>(|global, _| global.0.new_tab());
            self.sync_live_after(window, cx);
            self.finish_new_chat(true, window, cx);
        } else {
            self.workspace.create_new_chat(Some(&mut self.shell));
            self.finish_new_chat(true, window, cx);
        }
    }
    /// Switches the active top-level navigation destination and updates the secondary webview slot.
    pub fn navigate_to(&mut self, d: NavDestination, now: Instant, w: &mut Window, cx: &mut C<'_>) {
        let prev_nav = self.shell.active_nav;
        self.shell.select_nav(d);
        self.shell.show_tab_bar = d.is_native();
        browser_pane::on_nav_change(self, d.is_native(), cx);
        clarify::clear_if_stale(self, Some(w), cx);
        find_glue::sync_scope(self, Some(w), cx);
        crate::status_stack_glue::bg_sync::on_sync(self, w, cx);
        if d.is_native() {
            closed_page::close(self, now, cx);
            self.restore_chats_focus(w, cx);
        } else {
            crate::teammate_waits_glue::agent_open::cancel(self, cx);
            close_active_room(self, cx);
            self.open_secondary_route(prev_nav, d, now, w, cx);
        }
        cx.notify();
    }
    /// Takes a removed job out of the lists already on hand.
    pub(crate) fn forget_routine(&mut self, profile: &str, id: &str) {
        if let Some(list) = self.live.cached_routines.get_mut(profile) {
            list.retain(|r| r.id != id);
        }
        if self.workspace.active_profile == profile {
            self.workspace.overview.routines.retain(|r| r.id != id);
        }
    }
    fn set_routine_enabled(&mut self, profile: &str, id: &str, enabled: bool) {
        let set = |l: &mut [RoutineRowModel]| {
            if let Some(r) = l.iter_mut().find(|r| r.id == id) {
                r.enabled = enabled;
            }
        };
        if let Some(l) = self.live.cached_routines.get_mut(profile) {
            set(l);
        }
        if self.workspace.active_profile == profile {
            set(&mut self.workspace.overview.routines);
        }
    }
    fn toggle_overview_routine(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        routine_toggle::toggle_overview_routine(self, id, w, cx);
    }
    pub(crate) fn finish_routine_err(
        &mut self,
        gen_id: u64,
        (prof, id, cur): (&str, &str, bool),
        err: &str,
        cx: &mut C<'_>,
    ) {
        if !self.is_stale_conn(gen_id) {
            self.set_routine_enabled(prof, id, cur);
            let msg = self.sanitize_toast_err(err, cx);
            self.push_toast("Routine update failed", msg, ToastTone::Warning);
            cx.notify();
        }
    }
    /// Evicts a hidden secondary surface once `ttl` has elapsed.
    pub fn evict_secondary_if_idle(&mut self, now: Instant, ttl: Duration, cx: &mut C<'_>) -> bool {
        let evicted = self.secondary.evict_if_idle(now, ttl, cx);
        if evicted {
            cx.notify();
        }
        evicted
    }
    /// Applies a [`SidebarAction`] emitted by the Portal sidebar.
    pub fn handle_sidebar_action(&mut self, action: SidebarAction, w: &mut Window, cx: &mut C<'_>) {
        if !wings_sidebar::row_gestures::press_is_current(&self.workspace.sidebar, &action, w, cx)
            || crate::saved_sidebar::holds(self, &action, cx)
        {
            return;
        }
        let prev_edit = self.active_edit_scope();
        let chat = crate::teammate_waits_glue::agent_open::before_sidebar_action(self, &action, cx);
        self.run_sidebar_action(action, w, cx);
        if chat {
            crate::narrow_glue::chat_chosen(self);
        }
        self.clear_edit_if_scope_changed(&prev_edit);
        reply_glue::sync_active(self, cx);
        browser_pane::sync_scope(self, cx);
        clarify::clear_if_stale(self, Some(w), cx);
        find_glue::sync_scope(self, Some(w), cx);
    }
    fn run_sidebar_action(&mut self, action: SidebarAction, window: &mut Window, cx: &mut C<'_>) {
        use SidebarAction as Sa;
        match action {
            Sa::OpenRecoveryGuide => browser_pane::open_external(self, RECOVERY_GUIDE, cx),
            Sa::SelectAgent(p) => {
                crate::teammate_waits_glue::agent_open::open(self, p, true, window, cx)
            }
            Sa::SelectAgentInNewTab(p) => {
                crate::teammate_waits_glue::agent_open::open(self, p, false, window, cx)
            }
            Sa::NewAgent => {
                self.dismiss_sidebar_menus();
                self.navigate_to(NavDestination::Agents, Instant::now(), window, cx);
            }
            Sa::NewChat => self.start_new_chat(window, cx),
            Sa::NewChatForAgent(p) => {
                let spare = session_actions::agent_menu_glue::spare_tab(self, cx);
                self.open_agent(p, true, window, cx);
                session_actions::agent_menu_glue::drop_spare_tab(self, spare, window, cx);
            }
            Sa::NewChatTabForAgent(p) => self.open_agent(p, true, window, cx),
            Sa::SelectSession(id) => {
                close_active_room(self, cx);
                self.workspace.sidebar.close_filter_menu();
                if self.workspace.active_session_id.as_deref() != Some(id.as_str()) {
                    self.cancel_voice();
                }
                let live = self.is_live_mode() && cx.has_global::<Pcg>();
                if !live || self.connection_mode == ConnectionMode::Connected {
                    perf_log::begin_session_switch(&id);
                }
                if live {
                    self.flush_live_draft_now(cx);
                    let p = crate::chat_search::owner_of(self, &id);
                    let here = self.workspace.active_profile == p;
                    cx.update_global::<Pcg, _>(|g, _| {
                        if g.0.profile() == p || (!g.0.open_agent_session_in_place(&p, &id) && here)
                        {
                            g.0.open_session_in_place(&id);
                        }
                    });
                    return self.sync_live_after(window, cx);
                }
                self.workspace
                    .select_session(Some(&id), Some(&mut self.shell));
                perf_log::finish_session_switch(&id, self.workspace.transcript.messages.len());
                cx.notify();
            }
            Sa::FocusSearch => {
                let changed = self.workspace.sidebar.apply(Sa::FocusSearch);
                if crate::chat_search::input::focus(self, window, cx) || changed {
                    cx.notify();
                }
            }
            Sa::TogglePin(id) => {
                let Some(profile) = self.sidebar_mutation_profile(&id, false, cx) else {
                    return;
                };
                if self.connection_mode == ConnectionMode::Connected {
                    self.toggle_pin_live(&profile, &id, window, cx);
                } else if self.workspace.sidebar.apply(Sa::TogglePin(id)) {
                    cx.notify();
                }
            }
            open @ Sa::OpenUnpinContextMenu { generation, .. } => {
                if self.is_live_mode() && generation != self.live.connection_generation {
                    return;
                }
                crate::export_unopened_glue::clear_menu_owner(cx);
                if self.group_chats.sidebar.dismiss_menu() | self.workspace.sidebar.apply(open) {
                    cx.notify();
                }
            }
            Sa::UnpinOwnedSession {
                session_id,
                owner,
                generation,
            } => crate::tab_menu_glue::owner_collisions::unpin_owned(
                self, session_id, owner, generation, window, cx,
            ),
            Sa::RenameSession(ref id) | Sa::DeleteSession(ref id) => {
                let Some(profile) = self.sidebar_mutation_profile(id, false, cx) else {
                    return;
                };
                let menu = self.is_live_mode() && self.workspace.sidebar.context_menu.is_some();
                if matches!(action, Sa::DeleteSession(_)) {
                    self.begin_delete_session(id, window, cx);
                    if menu && let Some(dialog) = self.delete.as_mut().filter(|d| !d.busy) {
                        dialog.profile = Some(profile);
                    }
                } else if menu {
                    let title = self.session_title_for(id);
                    self.begin_rename_of(id, title, Some(profile), window, cx);
                } else {
                    self.begin_rename_session(id, window, cx);
                }
            }
            Sa::ToggleProject(pid) => {
                let sb = &mut self.workspace.sidebar;
                if sb.apply(Sa::ToggleProject(pid)) {
                    crate::live_client::sync::project_reads::load_open_folders(self, window, cx);
                    cx.notify();
                }
            }
            a if a.is_filter_action() => self.apply_sidebar_filter(a, window, cx),
            SidebarAction::BranchSession(session_id) => {
                crate::workspace::sounds_glue::branch_session_of(self, None, session_id, window, cx)
            }
            other => self.sidebar_extra(other, window, cx),
        }
    }
    /// Applies a [`TranscriptAction`] emitted by the transcript view or hover cards.
    pub fn handle_transcript_action(&mut self, action: TranscriptAction, cx: &mut Context<Self>) {
        if !crate::workspace::workspace_scroll::timeline_glue::actions::intercept(
            self, &action, None, cx,
        ) {
            self.apply_transcript_action(action, None, cx);
        }
    }
    pub(crate) fn handle_transcript_action_in(&mut self, a: Ta, w: &mut Window, cx: &mut C<'_>) {
        if !crate::workspace::workspace_scroll::timeline_glue::actions::intercept(
            self,
            &a,
            Some(w),
            cx,
        ) {
            self.apply_transcript_action(a, Some(w), cx);
        }
    }
    /// Applies a [`ComposerAction`] emitted by the docked composer card.
    pub fn handle_composer_action(&mut self, action: ComposerAction, cx: &mut Context<Self>) {
        self.apply_composer_action(action, None, cx);
    }
    pub(crate) fn handle_composer_action_in(&mut self, a: Ca, w: &mut Window, cx: &mut C<'_>) {
        self.apply_composer_action(a, Some(w), cx);
    }
    fn maybe_load_models_on_open(&self, cx: &mut Context<Self>) {
        if self.connection_mode != ConnectionMode::Connected {
            return;
        }
        let empty = self.workspace.composer.available_models.is_empty();
        let Some(g) = cx.try_global::<Pcg>() else {
            return;
        };
        let c = &g.0;
        if c.phase != Phase::Online || c.models_loading() {
            return;
        }
        let p = &active_model_for(c, c.tabs.get(c.selected)).provider;
        let has = p.is_empty()
            || c.model_catalog
                .iter()
                .any(|x| x.slug.eq_ignore_ascii_case(p))
            || c.models.iter().any(|m| m.provider.eq_ignore_ascii_case(p));
        if empty || !has {
            let (cg, ep) = (self.live.connection_generation, c.sidebar_epoch.as_u128());
            let k = (cg, ep, c.profile().into(), p.to_ascii_lowercase());
            if cx.update_default_global::<ModelPickerLoads, _>(|s, _| {
                if s.0.len() >= 256 {
                    s.0.clear();
                }
                s.0.insert(k)
            }) {
                cx.update_global::<Pcg, _>(|g, _| g.0.load_models());
            }
        }
    }
    fn apply_composer_action(
        &mut self,
        action: Ca,
        mut window: Option<&mut Window>,
        cx: &mut C<'_>,
    ) {
        use ComposerAction as CA;
        match action {
            CA::Submit if self.workspace.composer.editing_message.is_some() => self.submit_edit(cx),
            CA::Submit => tool_card_glue::submit_composer(self, cx),
            CA::AcceptCompletion(i) => _ = accept_completion_and_sync(self, Some(i), false, cx),
            CA::DescendCompletion(i) => _ = accept_completion_and_sync(self, Some(i), true, cx),
            CA::CancelReply => {
                if reply_glue::cancel_reply_and_sync(self, cx) {
                    cx.notify();
                }
            }
            CA::CancelEdit => self.cancel_edit_message(cx),
            CA::JumpToReply(target_id) => reply_glue::jump_to_reply(self, &target_id, cx),
            CA::RetryConnection => {
                session_actions::connection_notice_glue::retry_active_connection(self, window, cx);
            }
            CA::Focus => self.focus_composer_opt(window, cx),
            CA::ToggleMenu(ComposerMenu::Model) => {
                picker_select_glue::toggle_model_menu(self, window, cx);
            }
            CA::RemoveAttachment(id) => self.remove_composer_attachment(id, cx),
            CA::PreviewAttachment(id) => {
                crate::workspace_mutations::paste_image::view_glue::preview(self, &id, window, cx);
            }
            CA::Stop => {
                if self.is_live_mode() && cx.has_global::<Pcg>() {
                    crate::queue_glue::stop_live_turn(self, cx);
                } else {
                    (self.workspace.composer.busy, self.workspace.transcript.busy) = (false, false);
                }
                self.workspace.composer.apply_action(CA::DismissMenu);
                self.workspace.composer.dismiss_completions();
                cx.notify();
            }
            CA::Attach(act) => self.handle_attach_action(act, window, cx),
            CA::AttachFile => {
                self.workspace.composer.apply_action(CA::AttachFile);
                self.open_attachment_picker(cx);
                cx.notify();
            }
            CA::ToggleWakeWord => self.toggle_wake_word(cx),
            CA::ToggleSpeakReplies => self.toggle_speak_replies(cx),
            CA::DropFiles(paths) => self.attach_paths(paths, cx),
            CA::ToggleVoice => crate::voice_ctrl::toggle_voice(self, cx),
            CA::Voice(act) => crate::voice_conv::handle(self, act, cx),
            act if self.handle_status_stack_control_action(&act, window.as_deref_mut(), cx) => {}
            CA::ToggleStatusStack => crate::status_stack_glue::toggle_stack(self, cx),
            act if crate::queue_glue::is_queue_action(&act) => {
                let _ = self.handle_queue_action(act, cx);
            }
            CA::Subagent(act) => crate::subagent_glue::handle(self, act, cx),
            CA::RefreshModels => self.refresh_models(cx),
            CA::AcceptPromptSuggestion | CA::DismissPromptSuggestion => {
                crate::prompt_suggestion_glue::handle_action(self, action, window, cx);
            }
            act @ (CA::OpenVoiceSettings | CA::OpenModelSettings | CA::OpenApprovalSettings) => {
                self.open_composer_settings(act, window, cx);
            }
            CA::SelectModel(id) => {
                let _ = picker_select_glue::select_composer_model_in(self, None, id, window, cx);
            }
            CA::SelectModelFrom { provider, id } => {
                let _ = picker_select_glue::select_composer_model_in(
                    self,
                    Some(provider),
                    id,
                    window,
                    cx,
                );
            }
            CA::SelectActiveModel => {
                if let Some((a, b)) = self.workspace.composer.active_picker_actions() {
                    for act in std::iter::once(a).chain(b) {
                        if !matches!(act, CA::SelectActiveModel) {
                            self.apply_composer_action(act, window.as_deref_mut(), cx);
                        }
                    }
                }
            }
            CA::Picker(_) | CA::ToggleModelFavorite { .. } | CA::ToggleProviderCollapse(_) => {
                let _ = pug::handle_picker_action_in(self, action, window, cx);
            }
            CA::SelectEffort(level) if self.is_live_mode() => {
                let b = self.live.active_effort_binding;
                self.workspace.composer.apply_action(CA::DismissMenu);
                self.workspace.composer.dismiss_completions();
                if let Some(b) = b.filter(|_| cx.has_global::<Pcg>()) {
                    cx.update_global::<Pcg, _>(|g, _| g.0.set_effort(level.wire_name(), b));
                    self.project_client_now(cx);
                }
                cx.notify();
            }
            CA::ToggleOption(opt) if self.is_live_mode() => {
                let b = self.live.active_effort_binding;
                let Some(b) = b.filter(|_| cx.has_global::<Pcg>()) else {
                    return;
                };
                use {EffortOption as EO, OptionToggle as OT};
                match opt {
                    EO::Thinking(on) => cx.update_global::<Pcg, _>(|g, _| {
                        if let Some(lvl) = thinking_effort_for(&g.0, on) {
                            g.0.set_effort(lvl, b);
                        }
                    }),
                    EO::Fast(v) | EO::Ultrafast(v) | EO::Daybreak(v) | EO::ExtendedContext(v) => {
                        let toggle = match opt {
                            EO::Fast(_) => OT::Fast(v),
                            EO::Ultrafast(_) => OT::Ultrafast(v),
                            EO::Daybreak(_) => OT::Daybreak(v),
                            _ => OT::ExtendedContext(v),
                        };
                        cx.update_global::<Pcg, _>(|g, _| g.0.set_model_option(toggle, b));
                    }
                }
                self.project_client_now(cx);
                cx.notify();
            }
            other => {
                let was_model = self.workspace.composer.open_menu == ComposerMenu::Model;
                if self.workspace.composer.apply_action(other) {
                    if was_model && self.workspace.composer.open_menu != ComposerMenu::Model {
                        pug::on_model_picker_close(self, cx);
                        let _ = self.restore_composer_focus_after_picker(window, cx);
                    }
                    cx.notify();
                }
            }
        }
    }
    pub(crate) fn cancel_edit_message(&mut self, cx: &mut C<'_>) {
        if self.workspace.composer.apply_action(Ca::CancelEdit) {
            self.flush_live_draft(cx);
            self.sync_composer_input(cx);
            cx.notify();
        }
    }
    fn submit_edit(&mut self, cx: &mut C<'_>) {
        let inp = self.composer_input.read(cx).text().to_owned();
        let p = prep_edit(&self.workspace.composer, &inp).into_dispatch();
        let Some((id, text)) = p else { return };
        let vid = if self.is_live_mode() {
            let f = |g: &mut Pcg, _: &mut _| dispatch_live_edit(&mut g.0, &id, text);
            let h = cx.has_global::<Pcg>().then(|| cx.update_global(f));
            let Some(v) = h.flatten() else { return };
            Some(v)
        } else {
            let (ws, u) = (&mut self.workspace, MessageRole::User);
            let sid = ws.active_session_id.as_deref();
            let rec = sid.and_then(|s| ws.sessions.get_mut(s));
            let tail = rec.map(|r| &mut r.messages);
            let shown: &mut Vec<_> = &mut ws.transcript.messages;
            for l in [shown].into_iter().chain(tail) {
                if let Some(i) = l.iter().position(|m| m.id == id && m.role == u) {
                    l[i].content.clone_from(&text);
                    l.truncate(i + 1);
                }
            }
            None
        };
        self.workspace.composer.apply_action(Ca::Submit);
        self.workspace.composer.editing_message = None;
        // An edit that was refused is back in the draft.
        let left = vid.and_then(|v| {
            let client = &cx.global::<Pcg>().0;
            Some(client.tabs.get(client.index_of(v)?)?.draft.clone())
        });
        self.set_live_draft_snapshot(vid, left.unwrap_or_default(), cx);
        if vid.is_some() {
            (self.live.last_timeline_rev, self.live.last_projection_key) = (None, None);
            self.project_client_now(cx);
        }
        cx.notify();
    }
}
fn dispatch_live_edit(c: &mut Client, id: &str, text: String) -> Option<u64> {
    let t = c.tabs.get(c.selected)?;
    let vid = (c.phase_for(t) == Phase::Online && !t.retry).then_some(t.view_id)?;
    let r = t.rows();
    let k = r.iter().map(|x| (x.key, x.durable_id, x.role == "user"));
    let ix = find_edit_row(k, id)?;
    c.tabs[c.selected].draft.clear();
    c.edit_message(vid, ix, text, true);
    Some(vid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::{RuntimeOptions, install_test_guards};

    #[gpui::test]
    fn toggle_tab_menu_in_fixture_mode_preserves_palette_commands(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::ToggleTabMenu, w, cx);
            assert!(ws.shell.tab_menu_open);
            ws.handle_shell_action(ShellAction::ToggleTabMenu, w, cx);
            assert!(!ws.shell.tab_menu_open);
            assert!(ws.shell.commands.iter().all(|c| !c.id.starts_with("cmd:")));
            let themes: Vec<&str> = ws
                .shell
                .commands
                .iter()
                .filter(|c| matches!(c.id.as_str(), "toggle-theme" | "cmd:toggle-theme"))
                .map(|c| c.id.as_str())
                .collect();
            assert_eq!(themes, ["toggle-theme"]);
        })
        .unwrap();
    }
}
