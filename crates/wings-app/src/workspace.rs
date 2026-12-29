//! Grand 5-crate Portal composition root view ([`WingsWorkspace`]).
use crate::delete_modal::{DeleteSessionState, finish_live_delete};
use crate::fixture_loader::{LoadedWorkspace, apply_state_preset};
use crate::globals::deep_link::modal::{DeepLinkConfirmState, drain_pending_deep_links};
use crate::globals::{ProtocolClientGlobal, sync_window_appearance};
use crate::live_client::{LiveState, redact_display_url};
use crate::live_project::subagent_sidebar_sync as sss;
use crate::live_project_rows::{format_workspace_branch, with_toast_floor};
use crate::live_rest::delete_session;
use crate::secondary::SecondarySurfaceHost;
use crate::state_presets::scroll_handle_for_preset;
use crate::upstream::GatewayPortalUpstream;
use crate::voice_ctrl::{VoiceController, cancel_if_disconnected};
use crate::workspace_actions::browser_pane as bp;
use crate::workspace_actions::session_actions::image_lightbox as lb;
use crate::workspace_mutations::group_chat_glue as gc;
use crate::workspace_mutations::{guess_mime_for_path, norm_profile, paste_image};
use crate::{RuntimeOptions, clarify_input_glue as clarify, first_run as fr};
use crate::{pin_sync_glue as pins, plugin_overlay as po, prefs};
use crate::{rename_modal::RenameSessionState, status_card::StatusCard};
use gpui::{
    App, AppContext, BorrowAppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, ScrollHandle, Styled, Subscription, Window,
};
use std::path::PathBuf;
use wings_composer::menus::TriggerBounds;
use wings_composer::model::ComposerAction;
use wings_composer::view::render_composer_with_bounds;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_protocol::core::{Attachment, Tab};
use wings_shell::frame::{
    ShellFrame, can_center_landing, center_slot_background, render_landing_stage,
};
use wings_shell::model::{ShellState, ToastTone, action_handler};
use wings_shell::narrow::Side;
use wings_transcript::view::ScrollPillState;
use wings_transcript::{ChipBoundsMap, HoverController};
use wings_ui::Theme;
use wings_ui::scale::design;
#[path = "cached_panes.rs"]
pub(crate) mod cached_panes;
#[cfg(test)]
#[path = "workspace_composition_tests.rs"]
mod composition_tests;
#[path = "draft_store.rs"]
pub(crate) mod draft_store;
#[path = "find_glue.rs"]
pub(crate) mod find_glue;
#[path = "prefs_hydrate.rs"]
pub(crate) mod prefs_hydrate;
#[path = "workspace_preset.rs"]
mod preset;
#[path = "selection_glue.rs"]
pub(crate) mod selection_glue;
#[path = "sounds_glue.rs"]
pub(crate) mod sounds_glue;
#[path = "stage_pill.rs"]
pub(crate) mod stage_pill;
#[path = "workspace_helpers.rs"]
mod workspace_helpers;
#[path = "workspace_panes.rs"]
pub(crate) mod workspace_panes;
#[path = "workspace_scroll.rs"]
pub(crate) mod workspace_scroll;
use workspace_helpers::bind_cb;
pub(crate) use workspace_helpers::resolve_startup_prefs;
use workspace_scroll::timeline_glue as tl;
type Pcg = ProtocolClientGlobal;
type C<'a> = Context<'a, WingsWorkspace>;
pub(crate) const DEFAULT_GATEWAY_URL: &str = "http://127.0.0.1:8642";
const TOKEN_PLACEHOLDER: &str = "Session token (optional for browser sign-in)";
/// Connection lifecycle mode displayed by [`WingsWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionMode {
    Fixture,
    #[default]
    Disconnected,
    Connecting,
    Connected,
}
/// Interactive root GPUI view composing all five Portal hot-path crates.
pub struct WingsWorkspace {
    pub focus: FocusHandle,
    pub theme: Theme,
    pub skin: String,
    pub shell: ShellState,
    pub(crate) dock_simple: bool,
    /// The user's own status bar choice while Simple mode keeps the bar closed.
    pub(crate) user_status_bar: Option<bool>,
    pub(crate) look: crate::theme_glue::agents::WindowLook,
    pub workspace: LoadedWorkspace,
    pub secondary: SecondarySurfaceHost,
    pub options: RuntimeOptions,
    pub connection_mode: ConnectionMode,
    pub gateway_url: Option<String>,
    pub composer_input: Entity<ComposerInput>,
    composer_subscription: Subscription,
    composer_owner: Option<(u64, u64)>,
    composer_queue_edit: Option<String>,
    pub gateway_input: Entity<ComposerInput>,
    pub token_input: Entity<ComposerInput>,
    pub rename_input: Entity<ComposerInput>,
    pub clarify_input: Entity<ComposerInput>,
    pub(crate) clarify_slot: clarify::ClarifySlotState,
    pub(crate) prompts: crate::prompt_glue::Prompts,
    pub(crate) approval: crate::approval_glue::ApprovalGlue,
    pub(crate) suggestion_sync: crate::prompt_suggestion_glue::SuggestionSyncCache,
    pub rename: Option<RenameSessionState>,
    pub(crate) status_card: StatusCard,
    pub delete: Option<DeleteSessionState>,
    pub(crate) deep_link_confirm: Option<DeepLinkConfirmState>,
    /// The wait before held keys show the tab numbers.
    pub(crate) tab_numbers_due: Option<gpui::Task<()>>,
    pub(crate) image_lightbox: lb::ImageLightboxState,
    pub(crate) switcher: crate::session_switcher::Switcher,
    pub transcript_scroll: ScrollHandle,
    pub(crate) transcript_follow: workspace_scroll::TranscriptFollowState,
    pub(crate) transcript_pill: ScrollPillState,
    pub(crate) timeline: tl::TimelineController,
    pub(crate) panes: cached_panes::CachedPanes,
    pub(crate) find: find_glue::FindController,
    pub(crate) browser_pane: bp::BrowserPaneState,
    pub(crate) inline_preview: crate::inline_preview_glue::InlinePreviewState,
    pub(crate) plugin_overlay: crate::plugin_overlay::PluginOverlayState,
    pub trigger_bounds: TriggerBounds,
    pub chip_bounds: ChipBoundsMap,
    pub hover_ctrl: HoverController,
    pub(crate) subagent_hover: sss::SubagentHoverState,
    pub(crate) read_ahead: crate::read_ahead::ReadAhead,
    pub(crate) group_chats: gc::GroupChatController,
    pub voice: VoiceController,
    pub live: LiveState,
    pub first_run: fr::FirstRunState,
    pub(crate) live_draft: Option<(u64, u64, String)>,
    pub(crate) pending_focus_root: bool,
    pub(crate) palette_return_composer: bool,
    pub(crate) palette: crate::palette::PaletteState,
    pub(crate) bridge_pump_started: bool,
    connect_subs_bound: bool,
    pub(crate) auto_opened_connect_settings: bool,
    pub(crate) connect_card_expanded: bool,
    pub(crate) next_toast_id: u64,
    pub(crate) toast_life: crate::toast_life::ToastLife,
    pub(crate) warnings: crate::backend_warnings::Warnings,
    pub(crate) chat_notices: crate::chat_notices::ChatNotices,
    pub(crate) update_host: Option<crate::update_notices::Host>,
    pub(crate) open_failed: Option<crate::open_failed::OpenFailed>,
    pub(crate) next_user_msg_id: u64,
    pub(crate) next_attachment_id: u64,
    pub(crate) window_bounds_settled: bool,
    pub(crate) _subscriptions: Vec<Subscription>,
}
impl WingsWorkspace {
    fn subscribe_composer(input: &Entity<ComposerInput>, cx: &mut C<'_>) -> Subscription {
        cx.subscribe(input, |this, input, event, cx| match event {
            ComposerInputEvent::Changed(text) => {
                input.read(cx).take_pending_change();
                workspace_panes::on_composer_changed(this, text, cx);
            }
            ComposerInputEvent::Submit(text) => {
                this.workspace.composer.text = text.clone();
                this.handle_composer_action(ComposerAction::Submit, cx);
            }
            ComposerInputEvent::Queue(text) => {
                this.workspace.composer.text = text.clone();
                let cp = &this.workspace.composer;
                if cp.busy && cp.queue_ui.editing_id.is_none() {
                    this.handle_composer_action(ComposerAction::QueueDraft, cx);
                }
            }
            ComposerInputEvent::Escape => this.on_composer_escape(cx),
            ComposerInputEvent::FocusChanged(focused) => {
                selection_glue::on_composer_focus(this, *focused, cx);
            }
            ComposerInputEvent::AcceptSuggestion => {
                let _ = crate::prompt_suggestion_glue::accept(this, None, cx);
            }
            ComposerInputEvent::OpenLink(url, out) => bp::open_chip_link(this, url, *out, cx),
            ComposerInputEvent::OpenSession(val) => {
                let _ = crate::content_cards_glue::open_session_ref(this, val, cx);
            }
            ComposerInputEvent::DismissSuggestion => {
                if !this.dismiss_transient_overlays(cx) {
                    let _ = crate::prompt_suggestion_glue::dismiss(this, cx);
                }
            }
        })
    }
    /// Builds a [`WingsWorkspace`] hydrated from `options` (0 webviews created).
    pub fn new_for_options(options: RuntimeOptions, window: &mut Window, cx: &mut C<'_>) -> Self {
        let mut load_error: Option<String> = None;
        let empty = || LoadedWorkspace::empty(options.gateway_url.clone());
        let (workspace, connection_mode) = if let Some(path) = options.fixture_path.as_deref() {
            match LoadedWorkspace::load_from_path(path) {
                Ok(ws) => (ws, ConnectionMode::Fixture),
                Err(err) => {
                    load_error = Some(err);
                    (empty(), ConnectionMode::Disconnected)
                }
            }
        } else if options.fixture_mode {
            (
                LoadedWorkspace::empty(Some("fixture".to_owned())),
                ConnectionMode::Fixture,
            )
        } else {
            // Never claim Connected before `core::Client` receives `Event::Connected`.
            (empty(), ConnectionMode::Disconnected)
        };
        let mut view = Self::from_loaded(workspace, connection_mode, options, cx);
        if let Some(err) = load_error {
            view.push_toast("Fixture load failed", Some(err), ToastTone::Danger);
        }
        view.init_live_session(window, cx);
        view.bind_connect_inputs(window, cx);
        if view.open_startup_connect(window, cx) {
            return view;
        }
        let ready = !view.is_live_mode()
            || matches!(
                view.connection_mode,
                ConnectionMode::Connected | ConnectionMode::Connecting
            );
        if view.deep_link_confirm.is_some() {
            view.restore_root_focus(Some(window), cx);
        } else if ready && (view.options.state_preset.is_none() || view.workspace.composer.focused)
        {
            view.focus_composer(window, cx);
        } else if view.show_connect() && !view.first_run.is_open() {
            let h = view.gateway_input.focus_handle(cx);
            window.focus(&h, cx);
            // Restore after `open_main_window` focuses `ws.focus` when composer is unfocused.
            cx.defer_in(window, move |ws, w, cx| {
                if ws.deep_link_confirm.is_none()
                    && ws.show_connect()
                    && w.focused(cx).as_ref() == Some(&ws.focus)
                {
                    w.focus(&h, cx);
                }
            });
        }
        view
    }
    /// Builds a [`WingsWorkspace`] from an already-loaded [`LoadedWorkspace`].
    pub fn from_loaded(
        mut workspace: LoadedWorkspace,
        connection_mode: ConnectionMode,
        options: RuntimeOptions,
        cx: &mut C<'_>,
    ) -> Self {
        let no_preset = options.state_preset.is_none();
        let (saved_prefs, accent, autopredict, hidden_items) =
            tl::load_startup_bundle(no_preset, &mut workspace.transcript);
        prefs_hydrate::hydrate_shared_prefs(&mut workspace, &options);
        let (skin, mode, collapsed) = resolve_startup_prefs(&options, &saved_prefs);
        let pick = (skin.as_str(), mode);
        let (mut theme, skin) =
            crate::theme_glue::startup_theme(&options, &saved_prefs, pick, accent, cx);
        theme = crate::backdrop::init(theme, no_preset);
        let mut shell = workspace.initial_shell_state(mode);
        saved_prefs.apply_to_shell(&mut shell);
        let dock_simple = crate::interface_mode::dock_order::restore(&mut shell, no_preset, cx);
        if no_preset {
            prefs::apply_hidden_status_items(hidden_items, &mut shell);
            crate::status_order_glue::restore(&mut shell);
        }
        if let Some(c) = collapsed {
            shell.rail_collapsed = c;
        }
        let mut preset_error: Option<String> = None;
        if let Some(state_id) = options.state_preset.as_deref()
            && !apply_state_preset(&mut workspace, &mut theme, &mut shell, state_id)
        {
            preset_error = Some(format!("Unknown state preset '{state_id}'."));
        }
        shell.show_tab_bar = shell.active_nav.is_native();
        theme.set_global(cx);
        sync_window_appearance(theme, cx);
        let initial_placeholder = workspace.composer.effective_placeholder().to_owned();
        let initial_draft = workspace.composer.text.clone();
        let weak_paste = cx.weak_entity();
        let text_paste = weak_paste.clone();
        let composer_input = cx.new(|cx| {
            let mut input = ComposerInput::new(initial_placeholder, false, cx);
            if !initial_draft.is_empty() {
                input.set_text(initial_draft, cx);
            }
            input.set_on_paste_image(move |mime, bytes, cx| {
                let _ = weak_paste.update(cx, |w, cx| {
                    paste_image::stage_pasted_image(w, mime, bytes, cx);
                });
            });
            input.set_on_paste_text(move |text, cx| {
                let taken = text_paste.update(cx, |w, cx| paste_image::text::take(w, text, cx));
                taken.unwrap_or(false)
            });
            input
        });
        let initial_gateway = options.gateway_url.clone().unwrap_or_default();
        let gateway_input = cx.new(|cx| {
            let mut input =
                ComposerInput::new(DEFAULT_GATEWAY_URL, true, cx).with_primary_selection();
            if !initial_gateway.is_empty() {
                input.set_text(initial_gateway, cx);
            }
            input
        });
        let token_input = cx.new(|cx| {
            let mut input =
                ComposerInput::new(TOKEN_PLACEHOLDER, true, cx).with_primary_selection();
            input.set_masked(true);
            input
        });
        let rename_ph = wings_i18n::generated::strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER;
        let rename_input =
            cx.new(|cx| ComposerInput::new(rename_ph, true, cx).with_primary_selection());
        let (clarify_input, sub_clarify) = clarify::init(cx);
        let (find, sub_find) = find_glue::init(cx);
        let saved = options.state_preset.is_none();
        let (prompts, sub_prompts, unpinned) = crate::prompt_glue::init(saved, cx);
        crate::speech_glue::watch_window(cx);
        workspace.transcript.prompt_ui.unpinned = unpinned;
        let composer_subscription = Self::subscribe_composer(&composer_input, cx);
        let sub_rename = cx.subscribe(&rename_input, |this, _, event, cx| match event {
            ComposerInputEvent::Changed(_) => {
                if let Some(state) = this.rename.as_mut()
                    && state.error.take().is_some()
                {
                    cx.notify();
                }
            }
            ComposerInputEvent::Submit(_) => this.confirm_rename_session(cx),
            ComposerInputEvent::Escape => this.cancel_rename_session(None, cx),
            _ => {}
        });
        cx.on_release(|ws, _| ws.secondary.upstream().close_window())
            .detach();
        let upstream = GatewayPortalUpstream::offline();
        let mut live = LiveState::new(upstream.shared_client());
        live.project_cache.saved_projections.attach_app(cx);
        live.composer_autopredict_disabled = !autopredict;
        let mut secondary = SecondarySurfaceHost::new(upstream);
        secondary.skin = skin.clone();
        let (browser_pane, sub_bp) = bp::init(no_preset, cx);
        let (group_chats, sub_gc) = gc::init(cx);
        let sub_scroll = workspace_scroll::observe_clarify(&clarify_input, cx);
        let mut subs = vec![sub_rename, sub_clarify, sub_scroll, sub_bp];
        subs.push(sub_find);
        subs.push(sub_prompts);
        subs.extend(sub_gc);
        let (panes, sub_panes) = cached_panes::CachedPanes::new(cx);
        subs.push(sub_panes);
        let (bot, top) = (workspace.scroll_to_bottom, workspace.scroll_top);
        let mut view = Self {
            focus: cx.focus_handle(),
            theme,
            skin,
            shell,
            dock_simple,
            user_status_bar: None,
            look: Default::default(),
            transcript_scroll: scroll_handle_for_preset(bot, top),
            transcript_follow: workspace_scroll::TranscriptFollowState::default(),
            transcript_pill: ScrollPillState::default(),
            timeline: tl::TimelineController::default(),
            find,
            browser_pane,
            inline_preview: Default::default(),
            plugin_overlay: Default::default(),
            read_ahead: Default::default(),
            subagent_hover: sss::SubagentHoverState::new(workspace.active_session_id.clone()),
            group_chats,
            workspace,
            secondary,
            gateway_url: options.gateway_url.as_deref().map(redact_display_url),
            options,
            connection_mode,
            composer_input,
            composer_subscription,
            composer_owner: None,
            composer_queue_edit: None,
            gateway_input,
            token_input,
            rename_input,
            clarify_input,
            clarify_slot: clarify::ClarifySlotState::default(),
            prompts,
            approval: Default::default(),
            suggestion_sync: Default::default(),
            rename: None,
            status_card: StatusCard::default(),
            delete: None,
            deep_link_confirm: None,
            tab_numbers_due: None,
            image_lightbox: lb::ImageLightboxState::default(),
            switcher: Default::default(),
            trigger_bounds: TriggerBounds::new(),
            chip_bounds: ChipBoundsMap::new(),
            hover_ctrl: HoverController::new(),
            voice: VoiceController::default(),
            live,
            first_run: fr::FirstRunState::new(cx),
            live_draft: None,
            pending_focus_root: false,
            palette_return_composer: false,
            palette: Default::default(),
            bridge_pump_started: false,
            connect_subs_bound: false,
            auto_opened_connect_settings: false,
            connect_card_expanded: false,
            next_toast_id: 1,
            toast_life: Default::default(),
            warnings: Default::default(),
            chat_notices: Default::default(),
            update_host: None,
            open_failed: None,
            next_user_msg_id: 1,
            next_attachment_id: 1,
            window_bounds_settled: false,
            _subscriptions: subs,
            panes,
        };
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(&view, cx);
        if let Some(err) = preset_error {
            view.push_toast("Unknown state preset", Some(err), ToastTone::Warning);
        }
        drain_pending_deep_links(&mut view, cx);
        view
    }
    /// Cancels any active voice recording or in-flight transcription.
    pub fn cancel_voice(&mut self) {
        crate::voice_ctrl::cancel_voice(self);
    }
    pub(crate) fn sync_composer_input(&mut self, cx: &mut C<'_>) {
        workspace_panes::replace_draft(self, cx);
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
    }
    fn bind_connect_inputs(&mut self, win: &Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.connect_subs_bound, true) {
            for inp in [self.gateway_input.clone(), self.token_input.clone()] {
                let sub = cx.subscribe_in(&inp, win, |ws, _, ev, w, cx| match ev {
                    ComposerInputEvent::Submit(_) => ws.connect_from_card(w, cx),
                    ComposerInputEvent::Escape => {
                        ws.live.connect_error = None;
                        ws.restore_root_focus(Some(w), cx);
                        cx.notify();
                    }
                    _ => {}
                });
                self._subscriptions.push(sub);
            }
        }
    }
    /// Confirms the active delete modal in fixture or live mode.
    pub fn confirm_delete_session(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.delete.as_ref().is_none_or(|s| s.busy) {
            return;
        }
        if !self.is_live_mode() {
            if let Some(st) = self.delete.take() {
                let p = st.resolved_profile(&self.workspace.active_profile);
                let prof = p.to_owned();
                self.remove_local_session(&st.session_id, st.profile.as_deref().map(norm_profile));
                self.remove_archive_undo_session(&prof, &st.session_id, cx);
                self.push_toast("Deleted chat", None, ToastTone::Success);
                crate::menu_gate::restore_dialog_opener(self, window, cx);
                cx.notify();
            }
            return;
        }
        let owner = self.delete.as_ref().and_then(|s| s.profile.clone());
        let owner = owner.unwrap_or_default();
        let far = wings_protocol::remote_owner::is_remote(&owner);
        let http = if !far && self.connection_mode != ConnectionMode::Connected {
            Err("Connect to a gateway to delete this chat.")
        } else {
            crate::remote_chats::client_of(self, &owner).ok_or("Gateway HTTP client is not ready.")
        };
        let http = match http {
            Ok(client) => client,
            Err(msg) => {
                if let Some(state) = self.delete.as_mut() {
                    state.error = Some(msg.to_owned());
                }
                cx.notify();
                return;
            }
        };
        let Some(state) = self.delete.as_mut() else {
            return;
        };
        (state.busy, state.error) = (true, None);
        let (sid, a) = (state.session_id.clone(), &self.workspace.active_profile);
        let profile = state.resolved_profile(a).to_owned();
        let generation = self.live.connection_generation;
        let (sid_req, prof_req) = (sid.clone(), profile.clone());
        let (tx, rx) = async_channel::bounded(1);
        let worker = std::thread::Builder::new()
            .name("wings-session-delete".to_owned())
            .spawn(move || {
                let _ = tx.send_blocking(delete_session(&http, &sid_req, &prof_req, false));
            });
        if worker.is_err() {
            let error = "Could not start delete request.";
            (state.busy, state.error) = (false, Some(error.to_owned()));
            cx.notify();
            return;
        }
        let pins = pins::capture_archive_pin_edits(self, &profile, &sid, cx);
        cx.spawn(async move |weak, cx| {
            let res = rx.recv().await.ok();
            let res = cx.update(|cx| pins::settle_deleted(res, &pins, cx));
            let _ = weak.update(cx, |this, cx| {
                finish_live_delete(this, generation, &profile, &sid, res, cx);
            });
        })
        .detach();
        cx.notify();
    }
    pub(crate) fn flush_live_draft(&mut self, cx: &mut C<'_>) {
        draft_store::flush_live_draft(self, false, cx);
    }
    pub(crate) fn set_live_draft_snapshot(&mut self, v: Option<u64>, t: String, cx: &mut C<'_>) {
        draft_store::set_live_draft_snapshot(self, v, t, cx);
    }
    pub(crate) fn sync_live_after(&mut self, w: &mut Window, cx: &mut C<'_>) {
        let prev = self.active_edit_scope();
        self.sync_from_client(w, cx);
        self.clear_edit_if_scope_changed(&prev);
        self.sync_live_draft(cx);
        crate::window_tabs::keep(self, w, cx);
        clarify::clear_if_stale(self, Some(w), cx);
        find_glue::sync_scope(self, Some(w), cx);
        self.sync_inline_preview_scope(cx);
    }
    pub(crate) fn apply_live_session_delete(&mut self, p: &str, sid: &str, cx: &mut C<'_>) {
        self.remove_live_session_from_view(p, sid, cx);
        draft_store::remove_session(self, p, sid, cx);
    }
    /// Both actions close the chat, but an archive can be undone and must keep its draft.
    pub(crate) fn remove_live_session_from_view(&mut self, p: &str, sid: &str, cx: &mut C<'_>) {
        let target = norm_profile(p);
        let is_hit = |t: &Tab| {
            norm_profile(&t.profile) == target && (t.chat.stored == sid || t.chat.id == sid)
        };
        if cx.has_global::<Pcg>()
            && cx.update_global::<Pcg, _>(|g, _| {
                if norm_profile(g.0.profile()) == target {
                    g.0.sessions.retain(|s| s.id != sid);
                    g.0.note_local_edit(sid);
                    let cp = g.0.profile().to_owned();
                    g.0.retire_closed(&cp, &[sid.to_owned()]);
                }
                let active = g.0.tabs.get(g.0.selected).is_some_and(is_hit);
                let vs: Vec<u64> =
                    g.0.tabs
                        .iter()
                        .filter(|t| is_hit(t))
                        .map(|t| t.view_id)
                        .collect();
                for v in vs {
                    if let Some(i) = g.0.index_of(v) {
                        g.0.close_confirmed(i);
                    }
                }
                active
            })
        {
            self.cancel_voice();
        }
        self.workspace.sidebar.fleet.remove_chat(target, sid);
        crate::chat_search::note_removed(self, target, sid, cx);
        let l = &mut self.live;
        l.cached_pinned
            .iter_mut()
            .filter(|(p, _)| norm_profile(p) == target)
            .for_each(|(_, s)| {
                s.remove(sid);
            });
        l.dirty_refresh.session_meta.remove_session(target, sid);
        (l.last_timeline_rev, l.last_projection_key) = (None, None);
        self.remove_local_session(sid, Some(target));
        crate::live_project_rows::sidebar_filter::invalidate_archived_cache_for(&self.live);
        self.project_client_now(cx);
    }
    pub(crate) fn stage_live_attachments(&mut self, vid: u64, ps: Vec<PathBuf>, cx: &mut C<'_>) {
        let files = ps.into_iter().map(Attachment::Path).collect();
        paste_image::stage_live_items(self, vid, files, cx);
    }
    pub(crate) fn sync_live_attachment_chips(&mut self, cx: &mut Context<Self>) -> bool {
        let displayed = draft_store::displayed_view_id(self);
        let Some(chips) = self
            .is_live_mode()
            .then(|| cx.try_global::<ProtocolClientGlobal>())
            .flatten()
            .and_then(|g| crate::live_client::helpers::displayed_tab(&g.0, displayed))
            .map(|t| {
                paste_image::view_glue::attachment_chips_from(t.edit_files(), guess_mime_for_path)
            })
        else {
            paste_image::thumbs::sync_live_previews(None, cx);
            return false;
        };
        paste_image::thumbs::sync_live_previews(displayed, cx);
        let state_changed = paste_image::view_glue::sync_upload_states(self, cx);
        if self.workspace.composer.attachments == chips {
            return state_changed;
        }
        self.workspace.composer.attachments = chips;
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
        true
    }
}
impl Focusable for WingsWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for WingsWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        wings_ui::work::count(|w| w.window_builds += 1);
        wings_ui::tour_marks::begin_frame(window);
        crate::theme_glue::before_paint(self, cx);
        self.ensure_bridge_pump(window, cx);
        self.bind_connect_inputs(window, cx);
        self.sync_auto_connect_settings(window, cx);
        drain_pending_deep_links(self, cx);
        if self.pending_focus_root {
            self.pending_focus_root = false;
            crate::menu_gate::remember_popup_opener(self, window, cx);
            window.focus(&self.focus, cx);
        }
        cancel_if_disconnected(self);
        crate::speech_glue::left_chat(self, cx);
        crate::chat_search::sync_for_render_in(self, window, cx);
        let client = cx.try_global::<ProtocolClientGlobal>().map(|g| &g.0);
        sss::sync_hover_for_render(self, client);
        let _ = self.sync_live_attachment_chips(cx);
        self.sync_live_draft(cx);
        clarify::sync(self, window, cx);
        crate::prompt_glue::sync(self, window, cx);
        find_glue::sync_for_render(self, window, cx);
        workspace_scroll::sync(self, window, cx);
        bp::sync_for_render(self, window, cx);
        self.sync_inline_preview(window, cx);
        crate::secret_prompt_modal::sync(self, window, cx);
        crate::toast_life::sync(self, cx);
        crate::provider_setup::sync(self, window, cx);
        po::sync_after_draw(self, window, cx);
        gc::sync_for_render(self, cx);
        gc::run_asked_edit(self, window, cx);
        let set = |m: &mut wings_transcript::model::TranscriptMessage, r| {
            let changed = m.reactions != r;
            m.reactions = r;
            changed
        };
        self.sync_reactions(|c| c.reactions.take(), set, cx);
        lb::sync_for_render(self, window, cx);
        crate::window_controls_glue::sync(self, window);
        crate::live_project::session_switch::sync_spinner(self, cx);
        let _ = crate::prompt_suggestion_glue::slash_at_glue::sync_completion_catalogs(self);
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
        self.sync_profile_switch_indicator(window, cx);
        crate::narrow_glue::sync(self, window, cx);
        crate::usage_offer::place(self);
        self.sync_account_notifications(cx);
        crate::status_menu::sync(self, cx);
        crate::menu_gate::sync_focus(self, window, cx);
        crate::page_focus::sync(self, window, cx);
        crate::live_client::stream_gate::catch_up(self, window, cx);
        let theme = self.theme;
        crate::backdrop::sync_window(&theme, window, cx);
        let sh = action_handler(bind_cb(cx, Self::handle_shell_action));
        crate::workspace_actions::closed_page::sync(self, cx);
        crate::secondary::reveal::sync_webview_corners(self, cx);
        wings_transcript::view::trim_thumbnails();
        wings_ui::image_memory::free_released(window, cx);
        let covered = workspace_panes::shell_covers_chat(self, &theme);
        let anim_paused = !window.is_visible() || self.image_lightbox.is_open();
        let anim_fps = wings_ui::anim::display_indicator_fps(window.refresh_interval(cx));
        wings_ui::anim::set_window_paused(window, anim_paused, cx);
        let frame = wings_ui::anim::with_scope(anim_paused, anim_fps, || {
            if self.shell.active_nav.is_native() {
                let show_connect = self.show_connect();
                let in_group = !show_connect && gc::has_active_room(self);
                let is_l = crate::live_project::session_switch::is_landing_stage;
                let is_landing = !in_group
                    && is_l(&self.workspace.transcript, show_connect)
                    && !crate::device_consent::asked(self, cx);
                let vh = design(window.viewport_size().height);
                let can_center = can_center_landing(vh, &self.shell);
                let right = self.shell.shows(Side::Right);
                let (sb, ov) = (self.shell.shows(Side::Left), self.shell.overview_open);
                let fp = workspace_panes::VisiblePanes::for_native;
                let panes = fp(sb, ov, is_landing, can_center, show_connect);
                let inp = Some(self.composer_input.clone().into_any_element());
                let cp_cb = workspace_panes::composer_callback(self, cx);
                let cp_view =
                    crate::prompt_suggestion_glue::tab_glue::composer_for_render_checked(self, cx);
                let cp_view = crate::device_consent::make_room(self, cp_view, vh, cx);
                let composer =
                    render_composer_with_bounds(&cp_view, inp, &self.trigger_bounds, &theme, cp_cb);
                let composer = crate::right_panel::files::drag::accept(composer, &theme, cx);
                let stage_bg = center_slot_background(is_landing, &theme);
                let center = if let Some(room) = gc::room_stage(self, in_group, &theme, window, cx)
                {
                    room
                } else if panes.centered_landing {
                    let greeting = po::landing_greeting(self, &theme);
                    let composer = po::measure_composer(composer, po::geometry(self));
                    render_landing_stage(greeting, composer, stage_bg).into_any_element()
                } else {
                    let scroll = if show_connect {
                        workspace_panes::connect_stage(self, stage_bg, cx)
                    } else {
                        let pad = po::bottom_pad(self, !is_landing);
                        cached_panes::chat(self, stage_bg, pad, cx)
                    };
                    let has_grip = crate::status_stack_glue::has_dock(&self.workspace.composer);
                    let (foot, surf_h) = workspace_scroll::dock_foot(
                        composer,
                        stage_bg,
                        has_grip,
                        po::geometry(self),
                    );
                    let foot = self.wrap_dock_foot_with_teammate_waits(foot, stage_bg, &theme, cx);
                    let (p, s) = (self.transcript_pill.clone(), self.transcript_scroll.clone());
                    let dh = self.transcript_follow.dock_height_cell();
                    let foot = workspace_scroll::track_dock_foot(foot, p, s, dh, surf_h);
                    let stage = workspace_panes::chat_stage(stage_bg, covered);
                    let stage = stage
                        .with_dynamic_prepaint_order(|_, _| [1, 0, 2, 3].into_iter().collect())
                        .child(scroll)
                        .child(foot);
                    stage_pill::attach_stage_pill(self, stage, stage_bg, &theme, window, cx)
                        .into_any_element()
                };
                let center = crate::stage_texture::over(center, window, cx);
                let center =
                    workspace_panes::wrap_stage(self, center, stage_bg, &theme, &sh, window, cx);
                let c = &self.workspace.composer;
                let (bg, br) = (c.background_task_count, c.branch_label.as_deref());
                let coding = format_workspace_branch(br).is_some();
                let mut sf =
                    with_toast_floor(ShellFrame::new(), is_landing, bg, coding).landing(is_landing);
                if panes.sidebar {
                    sf = sf.sidebar(cached_panes::sidebar(self, window, cx));
                }
                sf = crate::device_consent::place_toasts(self, sf, window, cx);
                sf = crate::palette::attach_input(self, sf, cx);
                sf = crate::tab_menu_glue::attach_list_input(self, sf, window, cx);
                if right {
                    sf = bp::attach_right_slot(self, sf, panes.overview, &theme, cx);
                }
                if self.shell.status_bar_shown() {
                    sf = sf.status_bar(cached_panes::status_bar(self, window, cx));
                }
                sf.build(&self.shell, center, &theme, &sh)
            } else {
                let dest = self.shell.active_nav;
                let secondary = self
                    .secondary
                    .render_secondary_surface(dest, &theme, &sh, cx);
                let mut frame =
                    crate::device_consent::place_toasts(self, ShellFrame::new(), window, cx);
                frame = crate::palette::attach_input(self, frame, cx);
                frame = crate::secondary::reveal::frame(frame);
                if self.shell.status_bar_shown() {
                    frame = frame.status_bar(cached_panes::status_bar(self, window, cx));
                }
                frame.build(&self.shell, secondary, &theme, &sh)
            }
        });
        let root = workspace_panes::workspace_root(theme.canvas_fill(), covered);
        let root = crate::live_client::helpers::presence_glue::listen(root, cx)
            .text_color(theme.text_primary())
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(workspace_panes::capture_key))
            .capture_key_down(cx.listener(crate::keymap_hooks::terminal_flip))
            .on_key_down(cx.listener(crate::keymap_hooks::bubble_key))
            .child(frame)
            .children(
                self.image_lightbox
                    .open
                    .is_none()
                    .then(crate::wheel_zoom::listener),
            )
            .children(sss::mouse_exit_guard(self, cx));
        let root = selection_glue::attach_actions(crate::menu_bar::attach(self, root, cx), cx);
        let root = find_glue::attach(self, root, &theme, window, cx);
        let root = gc::attach_all_modals(self, root, &theme, cx);
        let root = crate::menu_gate::attach(root, cx);
        let root = crate::folder_picker::attach(self, root, &theme, cx);
        let root = crate::session_switcher::attach(self, root, window, cx);
        let root = fr::finish_render(self, root, &theme, window, cx);
        cached_panes::frame(self, root, cx)
    }
}
