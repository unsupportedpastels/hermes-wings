//! Global keyboard shortcuts and focused-input routing for
//! [`crate::workspace::WingsWorkspace`].
//!
//! Unbound printable keys and unfocused pastes pressed on chat chrome route into
//! the active composer via [`crate::workspace::selection_glue::composer_focus`]
//! (matching Hermes Desktop's `composer-focus-keys.ts` and `paste-to-focus.ts`);
//! real editing stays in focused [`wings_composer::ComposerInput`] entities, and
//! dialogs, menus, overlays, embedded pages, terminal, and other focused controls
//! keep their keys.
use crate::globals::{ProtocolClientGlobal, deep_link::modal as deep_link_modal};
use crate::workspace::{WingsWorkspace, find_glue as find, selection_glue as sel};
use crate::workspace_actions::session_actions::image_lightbox;
use crate::workspace_mutations::group_chat_glue as group_chat;
use gpui::{Context, Focusable, KeyDownEvent, Modifiers, Window};
use std::time::Instant;
use wings_composer::model::{ComposerAction, ComposerMenu, PickerAction};
use wings_protocol::core::Phase;
use wings_shell::model::{NavDestination, ShellAction, ToastTone};
use wings_shell::narrow::Side;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::LinkHoverState;

pub(crate) const fn primary_cmd_mod(m: Modifiers, is_macos: bool) -> bool {
    if is_macos {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    }
}
impl WingsWorkspace {
    pub(crate) fn focus_composer_opt(&mut self, w: Option<&mut Window>, cx: &mut Context<Self>) {
        sel::composer_focus::focus_active(self, w, cx);
    }
    pub(crate) fn restore_root_focus(&mut self, w: Option<&mut Window>, cx: &mut Context<Self>) {
        if let Some(win) = w {
            self.pending_focus_root = false;
            crate::focus_return::note_root_focus(self, win, cx);
            let root = self.focus.clone();
            win.focus(&root, cx);
        } else {
            self.pending_focus_root = true;
        }
    }
    pub(crate) fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.command_palette_open {
            return self.close_command_palette(true, Some(window), cx);
        } else if self.rename.is_some()
            || self.delete.is_some()
            || self.deep_link_confirm.is_some()
            || self.image_lightbox.is_open()
        {
            return;
        } else {
            self.palette_return_composer = self.composer_input.focus_handle(cx).is_focused(window);
            self.shell.apply_action(&ShellAction::OpenCommandPalette);
            crate::palette::opened(self, window, cx);
            self.workspace.composer.focused = false;
        }
        cx.notify();
    }
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if crate::narrow_glue::toggle(self, Side::Left, cx) {
            return;
        }
        self.shell.apply_action(&ShellAction::ToggleSidebar);
        if !self.shell.sidebar_open {
            self.workspace.sidebar.apply(SidebarAction::BlurSearch);
        }
        self.persist_ui_prefs();
        cx.notify();
    }
    pub(crate) fn toggle_overview(&mut self, cx: &mut Context<Self>) {
        if crate::narrow_glue::toggle(self, Side::Right, cx)
            || crate::right_panel::toggle_panel(self, cx)
        {
            return;
        }
        self.shell.apply_action(&ShellAction::ToggleOverview);
        cx.notify();
    }
    pub(crate) fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dest = if self.shell.active_nav == NavDestination::Settings {
            NavDestination::Chats
        } else {
            NavDestination::Settings
        };
        self.navigate_to(dest, Instant::now(), window, cx);
    }
    /// Handles global keyboard shortcuts and active overlay/search text entry.
    pub fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = ks.modifiers;
        let is_macos = cfg!(target_os = "macos");
        let cmd_mod = primary_cmd_mod(m, is_macos);
        let no_mod = !m.platform && !m.control && !m.alt && !m.function;
        let plain = no_mod && !m.shift;
        let key = ks.key.as_str();
        if self.open_failed.is_some() {
            if plain && key == "escape" {
                crate::open_failed::close(self, window, cx);
            }
            return;
        }
        if crate::secret_prompt_modal::handle_key(self, event, window, cx)
            || crate::first_run::handle_key_down(self, event, window, cx)
            || crate::folder_picker::handle_key(self, event, window, cx)
            || crate::status_menu::handle_key(self, event, window, cx)
            || crate::status_order_glue::handle_key(self, event, window, cx)
        {
            return;
        }
        if self.handle_composer_modal_key(event, window, cx) {
            return;
        }
        if self.rename.is_some() {
            if plain {
                match key {
                    "escape" => self.cancel_rename_session(Some(window), cx),
                    "enter" => self.confirm_rename_session(cx),
                    _ => {}
                }
            }
            return;
        }
        if self.delete.is_some() {
            if plain {
                match key {
                    "escape" => self.cancel_delete_session(Some(window), cx),
                    "enter" => self.confirm_delete_session(Some(window), cx),
                    _ => {}
                }
            }
            return;
        }
        if self.deep_link_confirm.is_some() {
            if plain && key == "escape" && !event.is_held {
                deep_link_modal::cancel_deep_link(self, Some(window), cx);
            }
            return;
        }
        if self.image_lightbox.is_open() {
            if plain && key == "escape" && !event.is_held {
                image_lightbox::close(self, Some(window), cx);
                if !self.image_lightbox.is_open() {
                    crate::menu_gate::restore_focus_if_clear(self, window, cx);
                }
                cx.stop_propagation();
            } else if self.image_lightbox.menu.is_some() {
                crate::menu_gate::try_menu_nav_key(self, event, window, cx);
            } else {
                image_lightbox::handle_key(self, event, window, cx);
            }
            return;
        }
        if crate::tab_menu_glue::list_key(self, ks, window, cx) {
            return;
        }
        if self.shell.command_palette_open {
            return crate::palette::key(self, ks, window, cx);
        }
        if self.split_rebinding(cx) {
            // No key belongs to the dormant flat composer during a rebind.
            cx.stop_propagation();
            return;
        }
        if key == "escape" && plain {
            if event.is_held && self.showing_split() {
                return;
            }
            return self.handle_escape(event.is_held, window, cx);
        }
        let popup_open = crate::menu_gate::any_popup_open(self, window, cx);
        if crate::menu_gate::try_menu_nav_key(self, event, window, cx)
            || (!popup_open
                && self.front_pane(cx).is_none()
                && crate::clarify_keys::handle_key(self, event, window, cx))
        {
            return;
        }
        if self.chat_owner.is_none()
            && crate::workspace_keys_extra::try_key(self, event, window, cx)
        {
            return;
        }
        let in_room = group_chat::has_active_room(self);
        let fixed = cmd_mod && m.shift && !m.alt && !m.function && self.guarded_shortcut_clear();
        if fixed && !event.is_held {
            if key.eq_ignore_ascii_case("k") && !in_room {
                if self
                    .on_front(cx, crate::queue_glue::drain_next_queued_shortcut)
                    .is_none()
                {
                    crate::queue_glue::drain_next_queued_shortcut(self, cx);
                }
                return;
            } else if key.eq_ignore_ascii_case("o") && self.workspace.sidebar.project_menu.is_none()
            {
                return crate::workspace_actions::browser_pane::open_current_external(self, cx);
            }
        }
        let sh = &self.shell;
        let pop = sh.status_bar_menu.is_some() || sh.context_usage_panel.is_some();
        if !sh.active_nav.is_native() || sh.notifications_open || pop {
            return;
        }
        if self.workspace.composer.open_menu == ComposerMenu::Model && !in_room {
            if self.trigger_bounds.model_search_focused(window, cx) {
                return;
            }
            return self.handle_model_picker_key(ks, window, cx);
        }
        let bare_cmd = cmd_mod && !m.alt && !m.shift && !m.function;
        if bare_cmd && key.eq_ignore_ascii_case("l") {
            if !popup_open
                && self
                    .on_front(cx, |chat, cx| chat.focus_composer_opt(Some(window), cx))
                    .is_some()
            {
                return;
            }
            if self.shell.active_nav == NavDestination::Chats
                && self.composer_menu_clear()
                && !self.connect_input_focused(window, cx)
            {
                self.focus_composer_opt(Some(window), cx);
            }
            return;
        }
        if self.workspace.sidebar.project_menu.is_some() {
            return;
        }
        if !popup_open
            && !self.workspace.sidebar.search_focused
            && !self.switcher.is_active()
            && !crate::narrow_glue::overview_sheet(self)
            && !crate::menu_gate::any_blocking_surface(self, window, cx)
            && self
                .on_front(cx, |chat, cx| chat.handle_key_down(event, window, cx))
                .is_some()
        {
            return;
        }
        if !popup_open && find::try_key(self, event, window, cx) {
            return;
        }
        if self.shell.shows(Side::Left) && self.workspace.sidebar.search_focused {
            let input_focused = crate::chat_search::input::is_focused(self, window, cx);
            if crate::chat_search::handle_key(self, ks, window, cx)
                || (input_focused && crate::chat_search::input::is_list_nav_key(ks))
            {
                cx.stop_propagation();
            } else if !input_focused {
                self.handle_filter_key(ks, true, cx);
            }
        } else if bare_cmd
            && !event.is_held
            && (sel::try_key(self, key, window, cx)
                || (!popup_open
                    && key.eq_ignore_ascii_case("v")
                    && sel::composer_focus::try_paste_key(self, window, cx)))
        {
        } else if key == "tab" && self.focus.is_focused(window) && !popup_open {
            wings_sidebar::agents::agent_card::walk_focus(event, window, cx);
        } else if key == "tab" && no_mod && self.composer_menu_clear() {
            if m.shift {
                window.focus_prev(cx);
            } else if !crate::prompt_suggestion_glue::tab_glue::handle_fallback_tab(
                self, window, cx,
            ) {
                window.focus_next(cx);
            }
        } else if sel::composer_focus::try_type_key(self, event, is_macos, window, cx) {
        }
    }
    fn handle_model_picker_key(
        &mut self,
        ks: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (m, key) = (ks.modifiers, ks.key.as_str());
        if !m.platform && !m.control && !m.alt && !m.function {
            let sel = self.workspace.composer.model_filter_selected;
            let act = match key {
                "up" if !m.shift => Some(ComposerAction::MoveModelCursor(-1)),
                "down" if !m.shift => Some(ComposerAction::MoveModelCursor(1)),
                "enter" if m.shift => {
                    Some(ComposerAction::Picker(PickerAction::ToggleActiveFavorite))
                }
                "enter" if !m.shift => Some(ComposerAction::SelectActiveModel),
                "right" if !m.shift && !sel => {
                    Some(ComposerAction::Picker(PickerAction::OpenActiveSubmenu))
                }
                "left" if !m.shift => Some(ComposerAction::Picker(PickerAction::CloseSubmenu)),
                _ => None,
            };
            if let Some(action) = act {
                return self.handle_composer_action_in(action, window, cx);
            }
        }
        self.handle_filter_key(ks, false, cx);
    }
    fn handle_filter_key(
        &mut self,
        ks: &gpui::Keystroke,
        is_sidebar_search: bool,
        cx: &mut Context<Self>,
    ) {
        let m = ks.modifiers;
        let no_mod = !m.platform && !m.control && !m.alt && !m.function;
        let key = ks.key.as_str();
        if key == "backspace" && no_mod {
            let changed = if is_sidebar_search {
                let mut next = self.workspace.sidebar.search_query.clone();
                next.pop().is_some() && self.workspace.sidebar.apply(SidebarAction::SetSearch(next))
            } else {
                let mut next = self.workspace.composer.model_filter.clone();
                next.pop().is_some()
                    && self
                        .workspace
                        .composer
                        .apply_action(ComposerAction::SetModelFilter(next))
            };
            if changed {
                cx.notify();
            }
            return;
        }
        let text = ks
            .key_char
            .as_deref()
            .or_else(|| (key == "space").then_some(" "));
        if no_mod
            && let Some(text) = text
            && !text.is_empty()
            && !text.chars().all(char::is_control)
        {
            let changed = if is_sidebar_search {
                let mut next = self.workspace.sidebar.search_query.clone();
                next.push_str(text);
                self.workspace.sidebar.apply(SidebarAction::SetSearch(next))
            } else {
                let mut next = self.workspace.composer.model_filter.clone();
                next.push_str(text);
                self.workspace
                    .composer
                    .apply_action(ComposerAction::SetModelFilter(next))
            };
            if changed {
                cx.notify();
            }
        }
    }
    pub(crate) fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let ordered = self.shell.visual_tabs();
        let len = ordered.len();
        if len <= 1 {
            return;
        }
        let current = ordered.iter().position(|t| t.active).unwrap_or(0);
        let next = if delta < 0 {
            (current + len - 1) % len
        } else {
            (current + 1) % len
        };
        let id = ordered[next].id.clone();
        self.handle_shell_action(ShellAction::SelectTab(id), window, cx);
    }
    pub(crate) fn open_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Leave `Cmd+Shift+F` to secondary pages (and keep it unreserved on
        // `NativeView`), and avoid hijacking typing while the model picker popover is open.
        if self.shell.active_nav != NavDestination::Chats
            || self.workspace.composer.open_menu == ComposerMenu::Model
        {
            return;
        }
        if !crate::narrow_glue::open_sidebar(self) {
            self.shell.sidebar_open = true;
        }
        self.workspace.sidebar.apply(SidebarAction::FocusSearch);
        if self.workspace.sidebar.search_focused {
            crate::chat_search::input::focus(self, window, cx);
        }
        cx.notify();
    }
    pub(crate) fn guarded_shortcut_clear(&self) -> bool {
        let sh = &self.shell;
        sh.active_nav.is_native()
            && !sh.notifications_open
            && sh.status_bar_menu.is_none()
            && sh.context_usage_panel.is_none()
            && self.composer_menu_clear()
    }
    fn composer_menu_clear(&self) -> bool {
        !self.show_connect() && !crate::menu_gate::any_workspace_popup_open(self)
    }
    pub(crate) fn connect_input_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.gateway_input.focus_handle(cx).is_focused(window)
            || self.token_input.focus_handle(cx).is_focused(window)
    }
    /// Focused-composer Escape matching Desktop `composer/index.tsx:429-464,1439-1443`
    /// and Wings' group-chat composer (`group_chat_room.rs:354`): dismisses transient UI,
    /// queued edit, and pending reply first; halts the running turn only when none apply.
    pub(crate) fn on_composer_escape(&mut self, cx: &mut Context<Self>) {
        if group_chat::dismiss_or_transient(self, cx) {
            return;
        }
        if !group_chat::has_active_room(self) && self.can_escape_cancel_turn_common(cx) {
            self.handle_composer_action(ComposerAction::Stop, cx);
        }
    }
    fn can_escape_cancel_turn_common(&self, cx: &Context<Self>) -> bool {
        let uploading_send = self.is_live_mode()
            && cx
                .try_global::<crate::globals::ProtocolClientGlobal>()
                .and_then(|g| {
                    crate::live_client::helpers::displayed_tab(
                        &g.0,
                        crate::workspace::draft_store::displayed_view_id(self),
                    )
                })
                .is_some_and(|t| t.files.is_sending());
        if self.shell.active_nav != NavDestination::Chats
            || self.show_connect()
            || !(self.workspace.composer.busy || self.workspace.transcript.busy || uploading_send)
            || self.voice.is_busy()
            || self.workspace.composer.voice_active
            || self.workspace.composer.transcribing
            || self.clarify_slot.target.is_some()
            || self.workspace.sidebar.search_focused
        {
            return false;
        }
        if self
            .workspace
            .transcript
            .messages
            .iter()
            .any(|m| m.approval.is_some() || m.clarify.is_some())
        {
            return false;
        }
        if !self.is_live_mode() {
            return true;
        }
        let Some(global) = cx.try_global::<ProtocolClientGlobal>() else {
            return false;
        };
        let client = &global.0;
        let displayed = crate::workspace::draft_store::displayed_view_id(self);
        let Some(tab) = crate::live_client::helpers::displayed_tab(client, displayed) else {
            return false;
        };
        client.phase_for(tab) == Phase::Online
            && (tab.chat.busy || uploading_send)
            && tab.chat.questions.is_empty()
            && !tab.attention()
            && !client.opening_tab(tab.view_id)
            && !tab.history.is_loading()
    }
    fn can_escape_cancel_turn(&self, window: &Window, cx: &Context<Self>) -> bool {
        let inputs = [
            &self.composer_input,
            &self.rename_input,
            &self.gateway_input,
            &self.token_input,
            &self.clarify_input,
            &self.prompts.input,
            &self.find.input,
        ];
        if inputs.iter().any(|i| i.focus_handle(cx).is_focused(window))
            || crate::chat_search::input::is_focused(self, window, cx)
            || (self.workspace.composer.focused && !self.focus.is_focused(window))
            || self.trigger_bounds.steer_input_focused(window, cx)
        {
            return false;
        }
        self.can_escape_cancel_turn_common(cx)
    }
    pub(crate) fn dismiss_transient_overlays(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dismiss_composer_modal(None, cx) {
            return true;
        }
        if self.rename.is_some() {
            self.cancel_rename_session(None, cx);
            return true;
        }
        if self.delete.is_some() {
            self.cancel_delete_session(None, cx);
            return true;
        }
        if self.deep_link_confirm.is_some() {
            deep_link_modal::cancel_deep_link(self, None, cx);
            return true;
        }
        if self.image_lightbox.is_open() {
            image_lightbox::close(self, None, cx);
            return true;
        }
        if crate::workspace::stage_pill::menu::dismiss(self, cx) {
            return true;
        }
        // What the chat still holds behind a page is not on screen, and stays.
        let chat_shown = self.shell.active_nav.is_native();
        if chat_shown && self.dismiss_inline_preview(cx) {
            return true;
        }
        if self.shell.command_palette_open {
            self.close_command_palette(false, None, cx);
        } else if self.shell.status_bar_menu.take().is_some()
            || self.shell.context_usage_panel.take().is_some()
        {
            self.shell.chip_menu = None;
        } else if self.shell.guidance.open.is_some() {
            self.close_guidance(cx);
        } else if self.shell.notifications_open {
            self.shell.notifications_open = false;
        } else if self.workspace.composer.open_menu != ComposerMenu::None {
            self.dismiss_open_composer_menu(cx);
        } else if self.workspace.sidebar.context_menu.is_some()
            || self.workspace.sidebar.active_submenu.is_some()
            || self.workspace.sidebar.fleet.menu_chat.is_some()
            || self.workspace.sidebar.project_menu.is_some()
            || self.workspace.sidebar.gateway_menu.is_some()
        {
            self.workspace.sidebar.dismiss_context_menu();
        } else if self.shell.empty_menu.is_some() {
            self.shell.empty_menu = None;
        } else if self.shell.tab_context_menu.is_some() || self.shell.tab_chat.open.is_some() {
            self.shell.apply_action(&ShellAction::DismissTabMenu);
        } else if self.workspace.sidebar.filter.menu_open {
            self.workspace.sidebar.filter.menu_open = false;
        } else if self.shell.tab_menu_open {
            self.shell.tab_menu_open = false;
            self.shell.tab_list = None;
        } else if crate::menu_gate::dismiss_extra_menus(self)
            || crate::menu_gate::dismiss_chat_popup(self, cx)
        {
        } else if self.workspace.sidebar.search_focused
            && (self.shell.sidebar_open || self.shell.shows(Side::Left))
        {
            self.workspace.sidebar.escape_search();
        } else if self.voice.capturing() {
            crate::voice_ctrl::cancel_dictation(self, cx);
        } else if chat_shown && (sel::dismiss(self) || self.subagent_hover.clear()) {
        } else if chat_shown && self.workspace.transcript.active_hover != LinkHoverState::None {
            self.hover_ctrl.cancel();
            self.workspace.transcript.clear_hover();
        } else if self.shell.active_nav == NavDestination::Chats
            && !self.show_connect()
            && self.clarify_slot.target.is_none()
            && !self.voice.is_busy()
            && !self.workspace.composer.voice_active
            && !self.workspace.composer.transcribing
        {
            if crate::live_client::helpers::cancel_pending_confirmation(self, cx) {
            } else if crate::queue_glue::cancel_queued_edit_if_active(self, cx)
                || find::dismiss(self, cx)
            {
                return true;
            } else if self.workspace.composer.editing_message.is_some() {
                self.cancel_edit_message(cx);
                return true;
            } else if self.workspace.composer.pending_reply.is_some()
                && crate::workspace_actions::reply_glue::cancel_reply_and_sync(self, cx)
            {
            } else {
                return false;
            }
        } else {
            return find::dismiss(self, cx);
        }
        cx.notify();
        true
    }
    pub(crate) fn handle_escape(
        &mut self,
        is_held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::menu_gate::dismiss_window_menus(window, cx) {
            crate::menu_gate::restore_focus_if_clear(self, window, cx);
            cx.notify();
            return;
        }
        let was_model = self.workspace.composer.open_menu == ComposerMenu::Model;
        let was_search = self.workspace.sidebar.search_focused;
        if self.dismiss_transient_overlays(cx) {
            if was_model && self.workspace.composer.open_menu != ComposerMenu::Model {
                let _ = self.restore_composer_focus_after_picker(Some(window), cx);
            }
            if was_search
                && !self.workspace.sidebar.search_focused
                && !self.workspace.sidebar.is_search_visible()
                && (!self.shell.active_nav.is_native()
                    || self.show_connect()
                    || !wings_sidebar::focus_search_toggle(window, cx))
            {
                self.restore_root_focus(Some(window), cx);
            }
            crate::menu_gate::restore_focus_if_clear(self, window, cx);
            find::flush_pending_focus(self, window, cx);
            return;
        }
        if !self.shell.active_nav.is_native() {
            if crate::page_focus::is_waiting(self)
                || (self.shell.active_plugin_route.is_none()
                    && crate::menu_gate::is_overlay_destination(self.shell.active_nav))
            {
                self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
            }
            return;
        }
        if crate::narrow_glue::escape(self, cx) {
            return;
        }
        // An open group hides the chat behind it: Escape is the group's.
        if group_chat::has_active_room(self) {
            if !is_held {
                group_chat::stop_on_escape(self, cx);
            }
            return;
        }
        if self
            .on_front(cx, |chat, cx| chat.handle_escape(is_held, window, cx))
            .is_some()
        {
            return;
        }
        if !is_held && self.can_escape_cancel_turn(window, cx) {
            self.handle_composer_action_in(ComposerAction::Stop, window, cx);
        }
    }
    pub(crate) fn run_command(
        &mut self,
        cmd_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        if let Some(profile) = cmd_id.strip_prefix("agent:") {
            self.handle_sidebar_action(SidebarAction::SelectAgent(profile.to_owned()), window, cx);
            return;
        }
        if let Some(rest) = cmd_id.strip_prefix(crate::notice_actions::COMMAND_PREFIX) {
            return crate::notice_actions::run(self, rest, window, cx);
        }
        if cmd_id.starts_with(crate::update_notices::COMMAND_PREFIX) {
            return crate::update_notices::run(self, window, cx);
        }
        if let Some(verb) = cmd_id.strip_prefix(crate::backend_warnings::COMMAND_PREFIX) {
            return crate::backend_warnings::run(self, verb, window, cx);
        }
        if let Some(verb) = cmd_id.strip_prefix(crate::crash_notice::COMMAND_PREFIX) {
            return crate::crash_notice::run(self, verb, cx);
        }
        use crate::right_panel::files::export;
        if let Some(rest) = cmd_id.strip_prefix(export::COMMAND_PREFIX) {
            return export::run_command(self, rest, window, cx);
        }
        if let Some(rest) = cmd_id.strip_prefix(crate::voice_start::COMMAND_PREFIX) {
            return crate::voice_start::run(self, rest, cx);
        }
        match cmd_id {
            "new-chat" => return self.start_new_chat(window, cx),
            "toggle-sidebar" => return self.toggle_sidebar(cx),
            "toggle-overview" => return self.toggle_overview(cx),
            "toggle-rail" => {
                self.shell.apply_action(&ShellAction::ToggleRail);
                self.persist_ui_prefs();
            }
            "toggle-theme" => return self.toggle_theme(cx),
            "switch-skin" => return self.cycle_skin(cx),
            "open-settings" => return self.navigate_to(NavDestination::Settings, now, window, cx),
            "open-market" => return self.navigate_to(NavDestination::Market, now, window, cx),
            "open-routines" => return self.navigate_to(NavDestination::Routines, now, window, cx),
            "open-library" => return self.navigate_to(NavDestination::Library, now, window, cx),
            _ => {
                let msg = Some(format!("Unknown command '{cmd_id}'."));
                self.push_toast("Command", msg, ToastTone::Neutral);
            }
        }
        cx.notify();
    }
}
#[cfg(test)]
fn active_model_action(cp: &wings_composer::model::ComposerState) -> Option<ComposerAction> {
    let (provider, id) = cp.active_model_selection()?;
    Some(match provider {
        Some(provider) => ComposerAction::SelectModelFrom { provider, id },
        None => ComposerAction::SelectModel(id),
    })
}
#[cfg(test)]
#[path = "workspace_keys_tests.rs"]
mod key_tests;
#[cfg(test)]
#[path = "workspace_keys_parity_tests.rs"]
mod parity_tests;
#[cfg(test)]
#[path = "workspace_keys_inline_tests.rs"]
mod tests;

#[cfg(test)]
mod external_link_hotkey_tests {
    use crate::bootstrap::install_app_menus;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::workspace_actions::browser_pane::{hotkey_tests::take_external_opens, open_link};
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::{Focusable, KeyDownEvent, Keystroke, VisualTestContext};

    #[gpui::test]
    fn mod_shift_o_opens_active_browser_url_and_stays_conflict_free(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let _ = take_external_opens();
        let os = cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            install_app_menus(cx);
            let km = cx.key_bindings();
            let ks = Keystroke::parse_with_os("secondary-shift-o", cx.platform_info().os).unwrap();
            assert!(
                km.borrow()
                    .all_bindings_for_input(&[ks])
                    .into_iter()
                    .all(|b| b.predicate().is_some())
            );
            cx.platform_info().os
        });
        let win = cx.add_window(|_, cx| {
            let mut l = LoadedWorkspace::empty(Some("fixture".into()));
            l.create_new_chat(None);
            WingsWorkspace::from_loaded(l, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let send = |c: &mut VisualTestContext, spec: &str| {
            let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
            c.dispatch_keystroke(win.into(), ks);
            c.run_until_parked();
        };
        let url = "https://example.com/hotkey-doc";
        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            w.focus(&ws.focus.clone(), cx);
            open_link(ws, url, Some(w), cx);
            assert!(take_external_opens().is_empty());
        })
        .unwrap();
        let ov0 = win.read_with(&vcx, |ws, _| ws.shell.overview_open).unwrap();
        send(&mut vcx, "secondary-shift-o");
        assert_eq!(take_external_opens(), vec![url]);
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.shell.overview_open).unwrap(),
            ov0
        );
        // Works when composer or browser address bar holds focus.
        for focus_url in [false, true] {
            win.update(&mut vcx, |ws, w, cx| {
                let h = if focus_url {
                    ws.browser_pane.url_input.focus_handle(cx)
                } else {
                    ws.composer_input.focus_handle(cx)
                };
                w.focus(&h, cx);
            })
            .unwrap();
            send(&mut vcx, "secondary-shift-o");
            assert_eq!(take_external_opens(), vec![url], "focus_url={focus_url}");
        }
        // Ignores key repeat, bare/extra modifiers, and opposite-OS primary modifier.
        let other = if cfg!(target_os = "macos") {
            "ctrl-shift-o"
        } else {
            "cmd-shift-o"
        };
        for spec in [other, "secondary-o", "secondary-alt-shift-o"] {
            send(&mut vcx, spec);
            assert!(take_external_opens().is_empty(), "spec={spec}");
        }
        win.update(&mut vcx, |ws, w, cx| {
            let ev = KeyDownEvent {
                keystroke: Keystroke::parse_with_os("secondary-shift-o", os).unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            ws.handle_key_down(&ev, w, cx);
        })
        .unwrap();
        assert!(take_external_opens().is_empty());
    }
}
