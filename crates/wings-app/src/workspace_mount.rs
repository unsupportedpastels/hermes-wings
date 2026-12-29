//! Window startup and chat mounting meet here, after preferences and window
//! services have been resolved. A child subscribes only to its own editors.
use super::*;

pub(super) struct Setup {
    pub(super) workspace: LoadedWorkspace,
    pub(super) shell: ShellState,
    pub(super) theme: Theme,
    pub(super) skin: String,
    pub(super) options: RuntimeOptions,
    pub(super) connection_mode: ConnectionMode,
    pub(super) dock_simple: bool,
    pub(super) autopredict: bool,
}
struct Services {
    gateway_input: Entity<ComposerInput>,
    token_input: Entity<ComposerInput>,
    rename_input: Entity<ComposerInput>,
    browser_pane: bp::BrowserPaneState,
    group_chats: gc::GroupChatController,
    secondary: SecondarySurfaceHost,
    first_run: fr::FirstRunState,
    subs: Vec<Subscription>,
}
impl Services {
    fn window(options: &RuntimeOptions, cx: &mut C<'_>) -> Self {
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
        crate::speech_glue::watch_window(cx);
        let (browser_pane, sub_bp) = bp::init(options.state_preset.is_none(), cx);
        let (group_chats, sub_gc) = gc::init(cx);
        let mut subs = vec![sub_rename, sub_bp];
        subs.extend(sub_gc);
        Self {
            gateway_input,
            token_input,
            rename_input,
            browser_pane,
            group_chats,
            secondary: SecondarySurfaceHost::new(upstream),
            first_run: fr::FirstRunState::new(cx),
            subs,
        }
    }
    fn pane(root: &WingsWorkspace) -> Self {
        Self {
            gateway_input: root.gateway_input.clone(),
            token_input: root.token_input.clone(),
            rename_input: root.rename_input.clone(),
            browser_pane: bp::inactive(&root.browser_pane),
            group_chats: root.group_chats.inactive(),
            secondary: SecondarySurfaceHost::with_upstream(root.secondary.upstream_arc()),
            first_run: root.first_run.inactive(),
            subs: Vec::new(),
        }
    }
}
impl WingsWorkspace {
    pub(super) fn new_pane(root: &Self, owner: chat_host::Owner, cx: &mut C<'_>) -> Self {
        let setup = Setup {
            workspace: LoadedWorkspace::empty(None),
            shell: ShellState::default(),
            theme: root.theme,
            skin: root.skin.clone(),
            options: RuntimeOptions {
                state_preset: root.options.state_preset.clone(),
                ..Default::default()
            },
            connection_mode: root.connection_mode,
            dock_simple: root.dock_simple,
            autopredict: !root.live.composer_autopredict_disabled,
        };
        let mut pane = Self::assemble(setup, Some((root, owner)), cx);
        pane.live.multi_window_pinned = true;
        pane.live.connection_generation = root.live.connection_generation;
        pane.workspace.transcript.prompt_ui.unpinned = root.workspace.transcript.prompt_ui.unpinned;
        pane
    }
    pub(super) fn assemble(
        setup: Setup,
        pane: Option<(&Self, chat_host::Owner)>,
        cx: &mut C<'_>,
    ) -> Self {
        let Setup {
            mut workspace,
            shell,
            theme,
            skin,
            options,
            connection_mode,
            dock_simple,
            autopredict,
        } = setup;
        let services = match pane.as_ref() {
            Some((root, _)) => Services::pane(root),
            None => Services::window(&options, cx),
        };
        let Services {
            gateway_input,
            token_input,
            rename_input,
            browser_pane,
            group_chats,
            mut secondary,
            first_run,
            mut subs,
        } = services;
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
                    if w.chat_current(cx) {
                        paste_image::stage_pasted_image(w, mime, bytes, cx);
                    }
                });
            });
            input.set_on_paste_text(move |text, cx| {
                let taken = text_paste.update(cx, |w, cx| {
                    !w.chat_current(cx) || paste_image::text::take(w, text, cx)
                });
                taken.unwrap_or(false)
            });
            input
        });
        let (clarify_input, sub_clarify) = clarify::init(cx);
        let (find, sub_find) = find_glue::init(cx);
        let saved = pane.is_none() && options.state_preset.is_none();
        let (prompts, sub_prompts, unpinned) = crate::prompt_glue::init(saved, cx);
        workspace.transcript.prompt_ui.unpinned = unpinned;
        let composer_subscription = Self::subscribe_composer(&composer_input, cx);
        let mut live = LiveState::new(secondary.upstream().shared_client());
        live.project_cache.saved_projections.attach_app(cx);
        live.composer_autopredict_disabled = !autopredict;
        secondary.skin = skin.clone();
        let sub_scroll = workspace_scroll::observe_clarify(&clarify_input, cx);
        let (panes, sub_panes) = cached_panes::CachedPanes::new(cx);
        subs.extend([sub_clarify, sub_scroll, sub_find, sub_prompts, sub_panes]);
        let (bot, top) = (workspace.scroll_to_bottom, workspace.scroll_top);
        Self {
            focus: cx.focus_handle(),
            chat_owner: pane.map(|(_, owner)| Box::new(owner)),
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
            first_run,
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
        }
    }
}
