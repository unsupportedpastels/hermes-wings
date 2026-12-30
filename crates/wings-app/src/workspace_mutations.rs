//! Draft submission, attachments, session rename/pin, and toast helpers.
use crate::globals::{ProtocolClientGlobal as Pcg, sync_window_appearance};
use crate::live_client::LiveState;
use crate::live_project::{pinned as lp, project_window, subagent_sidebar_sync as sss};
use crate::live_rest::{SessionMutationError as Sme, rename_session};
use crate::pin_sync_glue;
use crate::rename_modal::{
    RenameSessionState, SESSION_PLACEHOLDER, clear_rename_input, validate_session_title,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{bootstrap::resolve_default_fixture_path, fixture_loader::LoadedWorkspace};
use crate::{prefs::UiPrefs, prefs::save_default, runtime::sanitize_error_message};
use gpui::{BorrowAppContext, Context, Focusable, PathPromptOptions, Window};
use std::path::{Path, PathBuf};
use wings_composer::model::{AttachmentChip, ComposerAction, ComposerMenu};
use wings_protocol::core::{Phase, plain_reason as pr};
use wings_protocol::core::{attachment_limit as limit, attachments::MAX_IMAGE};
use wings_shell::model::{ToastItem, ToastTone};
#[cfg(test)]
use wings_sidebar::model::BranchClusterModel as Bc;
use wings_sidebar::model::ChatRowModel;
use wings_tokens::generated::skins::SKIN_NAMES;
use wings_transcript::model::{MessageAttachment, MessageRole, TranscriptMessage};
use wings_ui::ThemeMode;
use wings_webview::guards::real_web_view_denied;
#[path = "agent_order_glue.rs"]
pub(crate) mod agent_order_glue;
#[path = "group_chat_dialog.rs"]
pub(crate) mod group_chat_dialog;
#[path = "group_chat_glue.rs"]
pub(crate) mod group_chat_glue;
#[path = "paste_image.rs"]
pub(crate) mod paste_image;
type C<'a> = Context<'a, WingsWorkspace>;
type Pick = Option<Vec<PathBuf>>;
type Ren<'a> = (&'a str, &'a str, String);
type RenRes = Result<(), Sme>;
impl WingsWorkspace {
    /// The preferences this window would save now.
    pub(crate) fn ui_prefs_snapshot(&self) -> UiPrefs {
        let (skin, dark, system, palette) = self.look.general(&self.skin, &self.theme);
        UiPrefs {
            status_bar_open: self.user_status_bar.or(Some(self.shell.status_bar_open)),
            theme_system: Some(system),
            theme_palette: palette,
            ..UiPrefs::from_shell(skin, dark, &self.shell)
        }
    }
    /// Persists UI preferences outside snapshot state presets and isolation guards.
    pub(crate) fn persist_ui_prefs(&self) {
        if self.options.state_preset.is_none()
            && let Err(err) = save_default(&self.ui_prefs_snapshot())
        {
            eprintln!("hermes-wings: failed to save UI preferences: {err}");
        }
    }
    /// Toggles between Dark and Light Portal themes and updates the global [`wings_ui::Theme`].
    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next =
            [ThemeMode::Dark, ThemeMode::Light][usize::from(self.theme.chosen_mode().is_dark())];
        self.theme = self.theme.with_mode(next);
        self.theme.set_global(cx);
        sync_window_appearance(self.theme, cx);
        self.secondary.sync_theme(self.theme, cx);
        crate::theme_glue::commit(self, cx);
        cx.notify();
    }
    /// Cycles built-in skins (`portal -> noir -> mono -> portal`), syncs, and toasts.
    pub fn cycle_skin(&mut self, cx: &mut Context<Self>) {
        let idx = SKIN_NAMES.iter().position(|n| *n == self.skin).unwrap_or(0);
        let next = SKIN_NAMES[(idx + 1) % SKIN_NAMES.len()];
        self.apply_skin(next, cx);
        self.secondary.sync_theme(self.theme, cx);
        let label = [("portal", "Portal"), ("noir", "Noir"), ("mono", "Mono")]
            .into_iter()
            .find_map(|(k, v)| (k == next).then_some(v))
            .unwrap_or(next);
        self.push_toast(&format!("Skin: {label}"), None, ToastTone::Neutral);
        crate::theme_glue::commit(self, cx);
        cx.notify();
    }
    fn require_attach_view(&mut self, cx: &mut Context<Self>) -> Option<Option<u64>> {
        if !self.is_live_mode() {
            return Some(None);
        }
        let g = cx.try_global::<Pcg>();
        let displayed = crate::workspace::draft_store::displayed_view_id(self);
        let t = g.and_then(|g| {
            crate::live_client::helpers::displayed_tab(&g.0, displayed)
                .filter(|t| g.0.phase_for(t) == Phase::Online && !t.retry)
        });
        let view_id = t.map(|t| t.view_id);
        let msg = "Connect to a gateway to attach files.".to_owned();
        if view_id.is_none() {
            self.push_toast("Attach unavailable", Some(msg), ToastTone::Warning);
            cx.notify();
        }
        view_id.map(Some)
    }
    /// Opens the OS file picker and stages selected paths for the launch view.
    pub(crate) fn open_attachment_picker(&mut self, cx: &mut C<'_>) {
        if !real_web_view_denied() {
            let o = PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: None,
            };
            self.open_attachment_picker_with(
                |cx| {
                    let rx = cx.prompt_for_paths(o);
                    async move { rx.await.ok()?.ok()? }
                },
                cx,
            );
        }
    }
    pub(crate) fn open_attachment_picker_with<F: Future<Output = Pick> + 'static>(
        &mut self,
        open: impl FnOnce(&mut C<'_>) -> F,
        cx: &mut C<'_>,
    ) {
        if let Some(target) = self.require_attach_view(cx) {
            let (gen_id, fut) = (self.live.connection_generation, open(cx));
            cx.spawn(async move |weak, cx| {
                if let Some(ps) = fut.await {
                    let _ = weak.update(cx, |w, cx| match target {
                        Some(id) if !w.is_stale_conn(gen_id) && w.is_view_online(id, cx) => {
                            w.stage_live_attachments(id, ps, cx);
                        }
                        None if !w.is_live_mode() => w.attach_paths(ps, cx),
                        _ => {}
                    });
                }
            })
            .detach();
        }
    }
    /// Stages `paths` live when connected, or appends bounded fixture chips off-thread.
    pub(crate) fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let cp = &mut self.workspace.composer;
        if cp.apply_action(ComposerAction::DropFiles(Vec::new())) {
            cx.notify();
        }
        let ok = !paths.is_empty();
        let Some(target) = ok.then(|| self.require_attach_view(cx)).flatten() else {
            return;
        };
        if let Some(id) = target {
            return self.stage_live_attachments(id, paths, cx);
        }
        let f = |p: PathBuf| inspect_attachment_path(&p).map(|chip| (chip, p));
        cx.spawn(async move |weak, cx| {
            let bg = async move { paths.into_iter().filter_map(f).collect::<Vec<_>>() };
            let pending = cx.background_executor().spawn(bg).await;
            let _ = weak.update(cx, |w, cx| {
                if !w.is_live_mode() && !pending.is_empty() {
                    let owner = cx.entity_id().as_u64();
                    for (mut chip, path) in pending {
                        chip.id = format!("att-{owner}-{}", w.next_attachment_id);
                        w.next_attachment_id += 1;
                        let is_image = chip.is_image;
                        let id = chip.id.clone();
                        w.workspace.composer.attachments.push(chip);
                        if is_image {
                            paste_image::thumbs::schedule_fixture_path(
                                id,
                                path,
                                cx.weak_entity(),
                                cx,
                            );
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
    /// Loads the bundled/local `golden-state.json` fixture in [`ConnectionMode::Fixture`].
    pub fn try_golden_preview(&mut self, cx: &mut Context<Self>) {
        self.try_golden_preview_at(resolve_default_fixture_path().as_deref(), cx);
    }
    fn try_golden_preview_at(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        let Some(path) = path else {
            let msg = Some("No golden-state.json fixture was found.".to_owned());
            self.push_toast("Golden preview unavailable", msg, ToastTone::Warning);
            return cx.notify();
        };
        match LoadedWorkspace::load_from_path(path) {
            Ok(loaded) => {
                if cx.has_global::<Pcg>() {
                    cx.update_global::<Pcg, _>(|g, _| g.0.disconnect());
                }
                self.live.reset_for_offline();
                let _ = self.subagent_hover.clear();
                self.group_chats.reset_for_offline(cx);
                (self.rename, self.delete, self.live_draft) = (None, None, None);
                self.image_lightbox.clear();
                self.rename_input.update(cx, |i, cx| i.clear(cx));
                self.cancel_voice();
                self.secondary.upstream().cancel_pending_connect();
                self.secondary.upstream().set_connection(None);
                self.connection_mode = ConnectionMode::Fixture;
                paste_image::thumbs::clear_chips(&self.workspace.composer.attachments);
                self.workspace = loaded;
                agent_order_glue::sync_agent_order(self);
                self.shell = self.workspace.initial_shell_state(self.theme.mode);
                self.shell.show_tab_bar = self.shell.active_nav.is_native();
                self.sync_composer_input(cx);
                cx.notify();
            }
            Err(err) => {
                self.push_toast("Fixture load failed", Some(err), ToastTone::Danger);
                cx.notify();
            }
        }
    }
    /// Returns `true` when operating against a connected, online live gateway.
    pub(crate) fn is_live_online(&self, cx: &Context<Self>) -> bool {
        let on = cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.home_phase() == Phase::Online);
        self.connection_mode == ConnectionMode::Connected && on
    }
    /// Submits the current composer draft to the live client or local fixture workspace.
    pub fn submit_composer_draft(&mut self, cx: &mut Context<Self>) {
        let input_text = self.composer_input.read(cx).text().to_owned();
        if self.workspace.composer.text.is_empty() && !input_text.is_empty() {
            self.workspace.composer.text = input_text;
        }
        if !self.workspace.composer.can_submit_for(self.is_live_mode()) {
            return;
        }
        if self.is_live_mode() {
            return self.submit_live_draft(cx);
        }
        let text = std::mem::take(&mut self.workspace.composer.text);
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() && self.workspace.composer.attachments.is_empty() {
            return self.sync_composer_input(cx);
        }
        let mut attachments = Vec::new();
        for c in std::mem::take(&mut self.workspace.composer.attachments) {
            let (badge, id, label, is_image) =
                (Some(c.formatted_size()), c.id, c.label, c.is_image);
            attachments.push(MessageAttachment {
                id,
                label,
                is_image,
                badge,
            });
        }
        self.workspace.composer.open_menu = ComposerMenu::None;
        self.sync_composer_input(cx);
        let msg_id = format!("local-msg-{}", self.next_user_msg_id);
        self.next_user_msg_id += 1;
        let msg = TranscriptMessage {
            id: msg_id,
            role: MessageRole::User,
            content: trimmed.clone(),
            timestamp: Some("now".to_owned()),
            attachments,
            ..TranscriptMessage::default()
        };
        if self.workspace.active_session_id.is_none() {
            self.workspace.create_new_chat(Some(&mut self.shell));
        }
        self.workspace.transcript.messages.push(msg.clone());
        if let Some(sid) = self.workspace.active_session_id.clone()
            && let Some(rec) = self.workspace.sessions.get_mut(&sid)
        {
            let auto_title = rec.title == "New chat" && !trimmed.is_empty();
            rec.messages.push(msg);
            if auto_title {
                let title: String = trimmed.chars().take(48).collect();
                self.apply_local_session_title(&sid, &title, None);
            }
        }
        cx.notify();
    }
    /// Opens the deferred rename modal pre-filled with the current title of `session_id`.
    pub fn begin_rename_session(&mut self, sid: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.begin_rename_of(sid, self.session_title_for(sid), None, w, cx);
    }
    /// Opens it for chat `sid` titled `cur` of agent `owner`, or of the agent in front.
    pub(crate) fn begin_rename_of(
        &mut self,
        sid: &str,
        cur: String,
        owner: Option<String>,
        w: &mut Window,
        cx: &mut C<'_>,
    ) {
        if self.delete.as_ref().is_some_and(|d| d.busy) {
            return;
        }
        crate::menu_gate::remember_dialog_opener(self, Some(w), cx);
        self.dismiss_sidebar_menus();
        self.rename_input.update(cx, |i, cx| {
            i.set_placeholder(SESSION_PLACEHOLDER, cx);
            i.set_text(cur.clone(), cx);
            i.select_all();
            cx.notify();
        });
        (self.delete, self.pending_focus_root) = (None, false);
        self.image_lightbox.clear();
        let mut state = RenameSessionState::new(sid.to_owned(), cur);
        state.owner = owner;
        self.rename = Some(state);
        let ws = &mut self.workspace;
        (ws.composer.focused, ws.sidebar.search_focused) = (false, false);
        w.focus(&self.rename_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }
    /// Closes the rename modal without modifying any session title.
    pub fn cancel_rename_session(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            self.rename_input.update(cx, clear_rename_input);
            crate::menu_gate::restore_dialog_opener(self, window, cx);
            cx.notify();
        }
    }
    pub(crate) fn set_rename_error(&mut self, msg: &str, cx: &mut Context<Self>) {
        if let Some(s) = self.rename.as_mut() {
            s.error = Some(msg.to_owned());
        }
        cx.notify();
    }
    /// Validates and submits the active rename modal in fixture or live mode.
    pub fn confirm_rename_session(&mut self, cx: &mut Context<Self>) {
        if crate::server_label::try_confirm_rename(self, cx)
            || crate::create_project_dialog::try_confirm(self, cx)
            || crate::share_project::try_confirm(self, cx)
        {
            return;
        }
        let Some(orig) = self.rename.as_ref().map(|s| s.original_title.clone()) else {
            return;
        };
        let new_title = match validate_session_title(self.rename_input.read(cx).text()) {
            Ok(title) => title,
            Err(msg) => return self.set_rename_error(msg, cx),
        };
        if orig.trim() == new_title {
            return self.cancel_rename_session(None, cx);
        }
        let owner = self.rename.as_ref().and_then(|s| s.owner.clone());
        let http = if !self.is_live_mode() {
            None
        } else if !owner
            .as_deref()
            .is_some_and(wings_protocol::remote_owner::is_remote)
            && self.connection_mode != ConnectionMode::Connected
        {
            return self.set_rename_error("Connect to a gateway to rename this chat.", cx);
        } else {
            match crate::remote_chats::client_of(self, owner.as_deref().unwrap_or_default()) {
                Some(c) => Some(c),
                None => return self.set_rename_error("Gateway HTTP client is not ready.", cx),
            }
        };
        let Some(state) = self.rename.take() else {
            return;
        };
        self.rename_input.update(cx, |i, cx| i.clear(cx));
        crate::menu_gate::restore_dialog_opener(self, None, cx);
        let Some(http) = http else {
            self.apply_local_session_title(&state.session_id, &new_title, None);
            self.push_toast("Renamed chat", Some(new_title), ToastTone::Success);
            return cx.notify();
        };
        let (sid, ws) = (state.session_id, &self.workspace);
        let rec = ws.sessions.get(&sid);
        let here = rec.map_or(&ws.active_profile, |r| &r.profile);
        let profile = owner.unwrap_or_else(|| here.clone());
        let (gen_id, pr) = (self.live.connection_generation, profile.clone());
        let (sr, tr) = (sid.clone(), new_title.clone());
        let (tx, rx) = async_channel::bounded(1);
        let b = std::thread::Builder::new().name("wings-session-rename".into());
        let _ = b.spawn(move || tx.send_blocking(rename_session(&http, &pr, &sr, &tr)));
        cx.spawn(async move |weak, cx| {
            let closed = Sme::Failed("Rename did not complete.".into());
            let res = rx.recv().await.unwrap_or(Err(closed));
            let tgt = (profile.as_str(), sid.as_str(), new_title);
            let _ = weak.update(cx, |t, cx| t.finish_live_rename(gen_id, tgt, res, cx));
        })
        .detach();
        cx.notify();
    }
    fn finish_live_rename(&mut self, g: u64, (p, s, t): Ren<'_>, r: RenRes, cx: &mut C<'_>) {
        if self.live.connection_generation == g && self.is_live_mode() {
            match r {
                Ok(()) => {
                    self.apply_live_session_title(p, s, &t, cx);
                    self.push_toast("Renamed chat", Some(t), ToastTone::Success);
                }
                Err(Sme::Conflict) => {
                    let m = Some("This chat changed on the server. Try again.".into());
                    self.push_toast("Rename conflict", m, ToastTone::Warning);
                }
                Err(Sme::Failed(err)) => {
                    let m = self.sanitize_toast_err(&err, cx).map(|s| pr::change(&s));
                    self.push_toast("Rename failed", m, ToastTone::Warning);
                }
            }
            cx.notify();
        }
    }
    pub(crate) fn session_title_for(&self, sid: &str) -> String {
        if let Some(rec) = self.workspace.sessions.get(sid) {
            return rec.title.clone();
        }
        let sb = &self.workspace.sidebar;
        let cr = sb
            .clusters
            .iter()
            .flat_map(|c| [&c.parent].into_iter().chain(&c.children));
        let pr = sb.projects.iter().flat_map(|p| &p.sessions);
        if let Some(r) = sb.pinned.iter().chain(cr).chain(pr).find(|r| r.id == sid) {
            return r.title.clone();
        }
        if let Some(t) = sss::find_project_cluster_title(&sb.projects, sid) {
            return t.to_owned();
        }
        let t = self.shell.tabs.iter().find(|t| t.id == sid);
        t.map_or_else(String::new, |t| t.title.clone())
    }
    fn apply_local_session_title(&mut self, sid: &str, title: &str, profile: Option<&str>) {
        let hit = |p: &str| profile.is_none_or(|t| norm_profile(p) == t);
        if let Some(rec) = self.workspace.sessions.get_mut(sid)
            && hit(&rec.profile)
        {
            title.clone_into(&mut rec.title);
        }
        if hit(&self.workspace.active_profile) {
            if self.workspace.active_session_id.as_deref() == Some(sid) {
                title.clone_into(&mut self.workspace.transcript.session_title);
            }
            for t in self.shell.tabs.iter_mut().filter(|t| t.id == sid) {
                title.clone_into(&mut t.title);
            }
        }
        self.rename_sidebar_session_for(sid, title, profile);
    }
    pub(crate) fn apply_live_session_title(&mut self, p: &str, s: &str, t: &str, cx: &mut C<'_>) {
        let target = norm_profile(p);
        if cx.has_global::<Pcg>() {
            cx.update_global::<Pcg, _>(|g, _| {
                if norm_profile(g.0.profile()) == target {
                    g.0.note_local_edit(s);
                    g.0.sessions
                        .iter_mut()
                        .filter(|r| r.id == s)
                        .for_each(|r| t.clone_into(&mut r.title));
                }
                for tab in &mut g.0.tabs {
                    let hit = tab.chat.stored == s || tab.chat.id == s;
                    if hit && norm_profile(&tab.profile) == target {
                        t.clone_into(&mut tab.chat.title);
                    }
                }
            });
        }
        for ((p, _), rows) in &mut self.live.cached_project_sessions {
            if norm_profile(p) == target {
                rows.iter_mut()
                    .filter(|r| r.id == s)
                    .for_each(|r| r.title = Some(t.to_owned()));
            }
        }
        self.live
            .dirty_refresh
            .session_meta
            .rename_session(target, s, t);
        if let Some(row) = self.workspace.sidebar.fleet.chat_mut(p, s) {
            t.clone_into(&mut row.title);
        }
        self.apply_local_session_title(s, t, Some(target));
        crate::live_project_rows::sidebar_filter::invalidate_archived_cache_for(&self.live);
        self.project_client_now(cx);
    }
    fn rename_sidebar_session_for(&mut self, sid: &str, title: &str, profile: Option<&str>) {
        agent_order_glue::rename_sidebar_session_for(self, sid, title, profile);
    }
    pub(crate) fn remove_composer_attachment(&mut self, id: String, cx: &mut Context<Self>) {
        if self.is_live_mode() && cx.has_global::<Pcg>() {
            paste_image::view_glue::remove_live_attachment(self, &id, cx);
            return;
        }
        let cp = &mut self.workspace.composer;
        if cp.apply_action(ComposerAction::RemoveAttachment(id)) {
            cx.notify();
        }
    }
    pub(crate) fn sync_live_attachments(&mut self, cx: &mut Context<Self>) {
        if self.is_live_mode() {
            if let Some(msg) = paste_image::view_glue::take_displayed_file_issue(self, cx) {
                self.push_toast("Attachment failed", Some(msg), ToastTone::Warning);
            }
            for msg in paste_image::view_glue::take_displayed_upload_notices(self, cx) {
                self.push_toast("Attachment failed", Some(msg), ToastTone::Warning);
            }
            let _ = self.sync_live_attachment_chips(cx);
        }
    }
    /// A retained listener can run after the list changed, before the next paint. Check the
    /// current window's rows before touching pins, tabs, dialogs, preferences or the gateway.
    /// An unlisted tab can still use its normal command path; a row gesture cannot.
    pub(crate) fn sidebar_mutation_profile(
        &mut self,
        sid: &str,
        require_row: bool,
        cx: &mut C<'_>,
    ) -> Option<String> {
        let target = self.checked_sidebar_target(sid.trim(), require_row, cx);
        if target.is_none() && self.dismiss_sidebar_menus() {
            cx.notify();
        }
        target
    }
    fn checked_sidebar_target(&self, sid: &str, require_row: bool, cx: &C<'_>) -> Option<String> {
        use crate::export_unopened_glue::mutation_menu_owner;
        use wings_protocol::sidebar_model::{
            normalize_pin_connection_id, session_owner_connection,
        };
        let sb = &self.workspace.sidebar;
        let home = normalize_pin_connection_id(Some(&self.workspace.connection_id));
        let aliases = crate::tab_menu_glue::owner_collisions::install_id_map(
            self.live.cached_fleet_roster.as_ref(),
        );
        let here = |connection: Option<&str>| {
            let id = session_owner_connection(connection, Some(home));
            id == home
                || aliases
                    .get(home)
                    .is_some_and(|install| aliases.get(id) == Some(install))
        };
        if !here(sb.connection_id.as_deref())
            || (require_row
                && self.is_live_mode()
                && sb.row_actions.generation != self.live.connection_generation)
        {
            return None;
        }
        let mut profile = None;
        let mut rejected = false;
        let mut lineage = std::collections::HashSet::new();
        // Only retain aliases of matching rows, not an index of the entire sidebar.
        visit_stored_rows(self, |row, agent| {
            if !row.matches_stored_id(sid) {
                return;
            }
            rejected |= !here(row.connection_id.as_deref())
                || profile.is_some_and(|p| p != agent)
                || wings_protocol::remote_owner::is_remote(agent);
            profile = Some(agent);
            lineage.extend(stored_ids(row).filter(|id| *id != sid));
        });
        if !lineage.is_empty() && !rejected {
            visit_stored_rows(self, |row, agent| {
                if (profile != Some(agent) || !here(row.connection_id.as_deref()))
                    && stored_ids(row).any(|id| lineage.contains(id))
                {
                    rejected = true;
                }
            });
        }
        if rejected || require_row && profile.is_none() {
            return None;
        }
        if let Some(menu) = &sb.context_menu {
            let owner = mutation_menu_owner(self, cx)?;
            if menu.session_id != sid
                || !here(owner.connection_id.as_deref())
                || (!owner.is_empty() && profile.is_none())
                || owner
                    .profile
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .is_some_and(|p| Some(p) != profile)
            {
                return None;
            }
        }
        // A command for the current tab is not a click on the only same-ID row in the list.
        if !require_row
            && sb.context_menu.is_none()
            && self.workspace.active_session_id.as_deref() == Some(sid)
        {
            return Some(self.workspace.active_profile.clone());
        }
        Some(profile.unwrap_or(&self.workspace.active_profile).to_owned())
    }
    pub(crate) fn toggle_pin_live(
        &mut self,
        profile: &str,
        sid: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pinned = lp::is_live_session_pinned(self, profile, sid);
        let stale = self
            .workspace
            .sidebar
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.pinned != pinned);
        if self.dismiss_sidebar_menus() {
            cx.notify();
        }
        if !stale {
            self.set_pin(profile, sid, !pinned, w, cx);
        }
    }
    pub(crate) fn set_pin(&mut self, p: &str, s: &str, n: bool, w: &mut Window, cx: &mut C<'_>) {
        pin_sync_glue::set_pin(self, p, s, n, w, cx);
    }
    pub(crate) fn project_client_now(&mut self, cx: &mut Context<Self>) {
        if self.chat_owner.is_some() {
            self.project_bound_pane(cx);
        } else if self.is_live_mode() && cx.has_global::<Pcg>() {
            crate::unsent_glue::touch(cx);
            crate::server_label::sync_live(&mut self.live, self.secondary.upstream());
            agent_order_glue::sync_connection_id(self);
            pin_sync_glue::on_sync(self, cx);
            crate::live_project::live_project_glue::reapply_cached_avatar_assets(&mut self.live);
            crate::window_tabs::before_projection(self, cx);
            let (live, ws, shell) = (&mut self.live, &mut self.workspace, &mut self.shell);
            let phase = cx.update_global::<Pcg, _>(|g, _| {
                let _ = project_window(&mut g.0, live, ws, shell);
                g.0.home_phase()
            });
            self.connection_mode = LiveState::mode_from_phase(phase);
            crate::teammate_waits_glue::agent_open::sync_focus(self, &cx.global::<Pcg>().0);
            crate::interface_mode::follow_simple_mode(self, cx);
            crate::status_card::after_projection(self, cx);
            crate::voice_ctrl::cancel_if_disconnected(self);
            sss::sync_hover_for_render(self, Some(&cx.global::<Pcg>().0));
            group_chat_glue::sync_for_render(self, cx);
            self.sync_live_attachments(cx);
            self.sync_live_draft(cx);
            crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
            crate::app_logos::sync(self, cx);
            crate::workspace::chat_host::sync(self, cx);
        }
    }
    pub(crate) fn handle_sidebar_or_hover(
        &mut self,
        a: wings_sidebar::model::SidebarAction,
        w: &mut Window,
        cx: &mut C<'_>,
    ) {
        use wings_sidebar::model::SidebarAction as Sa;
        // This callback comes from the sidebar, not the tab/command dispatcher. A retained
        // menu listener must not become a command on the active tab after dismissal.
        if self.workspace.sidebar.context_menu.is_none() {
            match &a {
                Sa::TogglePin(_)
                | Sa::RenameSession(_)
                | Sa::DeleteSession(_)
                | Sa::ToggleUnread(_)
                | Sa::UnarchiveSession(_)
                | Sa::SetSessionColor { .. }
                | Sa::MoveSessionToProject { .. } => return,
                Sa::ArchiveSession(id) => {
                    // Alt+Shift, unlike a command, requires a row on the current connection.
                    let Some(profile) = self.checked_sidebar_target(id, true, cx) else {
                        return;
                    };
                    if self.workspace.active_session_id.as_ref() == Some(id)
                        && norm_profile(&profile) != norm_profile(&self.workspace.active_profile)
                    {
                        return;
                    }
                }
                _ => {}
            }
        }
        group_chat_glue::dispatch_sidebar_or_hover(self, a, w, cx);
    }
    pub(crate) fn sanitize_toast_err(&self, err: &str, cx: &Context<Self>) -> Option<String> {
        let (a, b) = (self.active_card_token(cx), self.secondary.active_secret());
        let err = wings_protocol::error_size::readable(err);
        Some(sanitize_error_message(err, &[&a, &b])).filter(|s| !s.is_empty())
    }
    pub(crate) fn push_toast(&mut self, title: &str, message: Option<String>, tone: ToastTone) {
        let toast = ToastItem::new(format!("toast-{}", self.next_toast_id), title, tone);
        self.next_toast_id += 1;
        self.shell
            .push_toast(crate::toast_errors::explain(toast, message));
    }
}
fn stored_ids(row: &ChatRowModel) -> impl Iterator<Item = &str> {
    std::iter::once(row.id.as_str())
        .chain(row.lineage_root_id.as_deref())
        .chain(row.lineage_ids.iter().map(String::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// Match the sidebar's pre-windowing collision pool, including collapsed rows and search hits.
fn visit_stored_rows<'a>(ws: &'a WingsWorkspace, mut visit: impl FnMut(&'a ChatRowModel, &'a str)) {
    use wings_protocol::core::model_label::fold_model_search;
    let sb = &ws.workspace.sidebar;
    let needle = fold_model_search(sb.search_query.trim());
    let matches_profile = |profile: &str| {
        if needle.is_empty() {
            profile
                .to_lowercase()
                .contains(&sb.search_query.trim().to_lowercase())
        } else {
            fold_model_search(profile).contains(&needle)
        }
    };
    let searching = sb.is_searching();
    let mut messaging = false;
    let mut feed = |row: &'a ChatRowModel, fallback: &'a str, search_hit: bool| {
        if !search_hit && sb.filter.hide_messaging && !messaging {
            messaging = wings_protocol::sidebar_model::is_messaging_source(&row.source);
        }
        if row.source.trim().eq_ignore_ascii_case("subagent") {
            return;
        }
        let profile = row
            .profile
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(fallback);
        if (row.archived || search_hit) && !sb.filter.matches_row(row, searching, messaging) {
            return;
        }
        if row.archived
            && !search_hit
            && searching
            && !row.matches_query(&sb.search_query)
            && !matches_profile(profile)
        {
            return;
        }
        visit(row, profile);
    };
    crate::export_unopened_glue::for_each_sidebar_row_with_fallback(ws, |r, p| feed(r, p, false));
    if searching {
        for r in &sb.chat_list.search.rows {
            feed(r, "default", true);
        }
    }
}

pub(crate) fn norm_profile(p: &str) -> &str {
    let t = p.trim();
    if t.is_empty() { "default" } else { t }
}
fn inspect_attachment_path(path: &Path) -> Option<AttachmentChip> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then_some(())?;
    let label = path.file_name()?.to_string_lossy().into_owned();
    if label.trim().is_empty() || label.len() > 255 || label.contains(char::is_control) {
        return None;
    }
    let mime = guess_mime_for_path(path);
    let img = matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    );
    let cap = [limit::max_bytes(), limit::image_bytes(MAX_IMAGE)][usize::from(img)];
    let (id, is_image, size_bytes) = (String::new(), mime.starts_with("image/"), meta.len());
    let chip = AttachmentChip {
        id,
        label,
        is_image,
        size_bytes,
        mime: mime.into(),
    };
    (size_bytes <= cap as u64).then_some(chip)
}
pub(crate) fn guess_mime_for_path(path: &Path) -> &'static str {
    const TABLE: &str = "png=image/png|jpg=image/jpeg|jpeg=image/jpeg|gif=image/gif|\
webp=image/webp|bmp=image/bmp|svg=image/svg+xml|pdf=application/pdf|md=text/markdown|\
markdown=text/markdown|csv=text/csv|json=application/json|yaml=application/yaml|\
yml=application/yaml|xml=application/xml|html=text/html|htm=text/html|css=text/css|\
zip=application/zip|tar=application/x-tar|gz=application/gzip|mp3=audio/mpeg|\
wav=audio/wav|mp4=video/mp4|mov=video/quicktime|txt=text/plain|log=text/plain|\
rs=text/plain|py=text/plain|ts=text/plain|tsx=text/plain|js=text/plain|mjs=text/plain|\
sh=text/plain|toml=text/plain";
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "application/octet-stream";
    };
    TABLE
        .split('|')
        .filter_map(|p| p.split_once('='))
        .find_map(|(k, v)| k.eq_ignore_ascii_case(ext).then_some(v))
        .unwrap_or("application/octet-stream")
}
#[cfg(test)]
#[path = "workspace_mutations_tests.rs"]
mod tests;
