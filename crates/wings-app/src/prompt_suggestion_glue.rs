//! Wiring between [`wings_protocol::core::chat::prompt_suggestion::PromptSuggestionTrack`],
//! [`wings_composer::model::ComposerState`], [`wings_composer::ComposerInput`], and
//! [`WingsWorkspace`].

use std::borrow::Cow;
#[cfg(test)]
use std::cell::Cell;

use gpui::{BorrowAppContext, Context, Window};
use wings_composer::history_ghost::history_ghost_disabled;
use wings_composer::model::{
    ComposerAction, ComposerMenu, ComposerState, DEFAULT_PORTAL_PLACEHOLDER,
};
use wings_protocol::core::{Client, Phase, Tab};

use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::workspace::WingsWorkspace;

#[path = "prompt_ghost_cache.rs"]
mod ghost_cache;
#[path = "slash_at_glue.rs"]
pub(crate) mod slash_at_glue;

#[path = "prompt_suggestion_tab.rs"]
pub(crate) mod tab_glue;

/// Nine independent block conditions that suppress an offered prompt suggestion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SuggestionBlockFlags {
    pub(crate) awaiting_input: bool,
    pub(crate) blocking_prompt: bool,
    pub(crate) compacting: bool,
    pub(crate) voice_busy: bool,
    pub(crate) input_disabled: bool,
    pub(crate) queue_edit: bool,
    pub(crate) session_loading: bool,
    pub(crate) voice_conversation_active: bool,
    pub(crate) autopredict_disabled: bool,
}

impl SuggestionBlockFlags {
    /// Returns `true` when any block condition suppresses the suggestion.
    pub(crate) const fn any(self) -> bool {
        self.awaiting_input
            || self.blocking_prompt
            || self.compacting
            || self.voice_busy
            || self.input_disabled
            || self.queue_edit
            || self.session_loading
            || self.voice_conversation_active
            || self.autopredict_disabled
    }
}

pub(crate) use tab_glue::block_flags;

/// Projects `tab`'s active prompt suggestion into `cp.prompt_suggestion`.
///
/// Passes `has_draft = false` intentionally so typing across a projection tick and
/// backspacing back to `""` immediately restores the ghost via `active_prompt_suggestion`.
pub(crate) fn project_tab_suggestion(
    client: &Client,
    tab: &Tab,
    live: &LiveState,
    cp: &mut ComposerState,
) {
    let c = &tab.chat;
    let busy = c.busy || c.queued > 0 || c.queued_submission || tab.creating.is_some();
    let blocked = block_flags(client, tab, live, cp).any();
    let next = c.prompt_suggestion.offered(false, busy, blocked);
    if cp.prompt_suggestion.as_deref() != next {
        cp.prompt_suggestion = next.map(str::to_owned);
    }
    slash_at_glue::project_completion_catalogs(client, tab, cp);
}

/// Returns `true` when a modal, transient popover/menu, inline clarify slot, connect card, or
/// non-native route must suppress prompt-suggestion display and keyboard acceptance/dismissal.
pub(crate) fn has_blocking_overlay(ws: &WingsWorkspace) -> bool {
    let (sh, st) = (&ws.shell, &ws.workspace);
    ws.live.secret_prompts.is_open()
        || ws.rename.is_some()
        || ws.delete.is_some()
        || ws.deep_link_confirm.is_some()
        || ws.image_lightbox.is_open()
        || ws.show_connect()
        || ws.clarify_slot.target.is_some()
        || !sh.active_nav.is_native()
        || sh.command_palette_open
        || sh.status_bar_menu.is_some()
        || sh.context_usage_panel.is_some()
        || sh.notifications_open
        || sh.guidance.open.is_some()
        || sh.tab_menu_open
        || st.composer.open_menu != ComposerMenu::None
        || st.sidebar.context_menu.is_some()
        || st.sidebar.gateway_menu.is_some()
        || st.sidebar.filter.menu_open
        || (sh.sidebar_open && st.sidebar.search_focused)
}

/// Returns the composer snapshot for rendering, hiding `prompt_suggestion` and disabling the
/// inline history ghost behind blocking overlays without discarding the underlying offer.
pub(crate) fn composer_for_render(ws: &WingsWorkspace) -> Cow<'_, ComposerState> {
    let cp = &ws.workspace.composer;
    if has_blocking_overlay(ws)
        && (cp.prompt_suggestion.is_some()
            || !cp.history_ghost_disabled
            || cp.completion_open
            || (!cp.help_hidden && cp.text == "?"))
    {
        let mut masked = cp.clone();
        masked.prompt_suggestion = None;
        masked.history_ghost_disabled = true;
        masked.completion_open = false;
        masked.help_hidden = true;
        Cow::Owned(masked)
    } else {
        Cow::Borrowed(cp)
    }
}

pub(crate) use slash_at_glue::{SuggestionSyncCache, trimmed_user_messages};

#[cfg(test)]
std::thread_local! {
    static COMPOSER_INPUT_UPDATES: Cell<usize> = const { Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn take_composer_input_update_count() -> usize {
    COMPOSER_INPUT_UPDATES.with(|c| c.replace(0))
}

/// Syncs `composer_input`'s placeholder text, prompt-suggestion flag, and session-local plus
/// shared history ghost candidates from `ws`, skipping redundant `Entity::update` calls and
/// allocations when unchanged.
pub(crate) fn sync_composer_input_suggestion(
    ws: &WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) {
    crate::starter_lines::sync(ws, cx);
    let cp = &ws.workspace.composer;
    let blocked = has_blocking_overlay(ws);
    let active = !blocked && cp.active_prompt_suggestion().is_some();
    let placeholder = if active {
        cp.effective_placeholder()
    } else if !cp.placeholder.is_empty() {
        cp.placeholder.as_str()
    } else {
        DEFAULT_PORTAL_PLACEHOLDER
    };
    let input_disabled = ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() && {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        let vid = crate::workspace::draft_store::displayed_view_id(ws);
        crate::live_client::helpers::displayed_tab(c, vid).map_or(c.phase != Phase::Online, |t| {
            c.phase_for(t) != Phase::Online || t.retry
        })
    };
    let ghost_enabled =
        !blocked && !history_ghost_disabled(input_disabled, !ws.live.composer_autopredict_disabled);
    let completion_open = !blocked && cp.completion_open && !cp.completion_items.is_empty();
    let (input_id, allowed, has_draft, effective_active, actual_active, actual_completion) = {
        let input = ws.composer_input.read(cx);
        let allowed = !input.is_single_line() && !input.is_masked();
        let empty = input.is_empty();
        let ready = empty && input.marked_range().is_none();
        // `suggest_from_history` returns `None` on a blank draft; wait for text before deriving
        // the history slice, and keep the derived slice across empty clears while unchanged.
        let has_draft = !cp.text.trim().is_empty() || !empty;
        (
            ws.composer_input.entity_id(),
            allowed,
            has_draft,
            active && allowed && ready && !completion_open,
            input.prompt_suggestion_active(),
            input.completion_open(),
        )
    };
    let allow_ghost = ghost_enabled && allowed;
    let effective_ghost = allow_ghost && has_draft;
    let shared_stamp = (allow_ghost && ws.is_live_mode())
        .then(|| {
            ws.live
                .prompt_history
                .scope_stamp(&ws.workspace.connection_id, &ws.workspace.active_profile)
        })
        .flatten();
    let (placeholder_changed, active_changed, ghost_changed, ghost_data_same, prev_completion_open) = {
        let cache = ws.suggestion_sync.0.borrow();
        let prev_ghost = cache.as_ref().map(|p| &p.ghost);
        let data_same =
            ghost_cache::data_matches(prev_ghost, ws, allow_ghost, has_draft, shared_stamp);
        match cache.as_ref() {
            Some(prev) if prev.input_id == input_id => (
                prev.placeholder != placeholder,
                prev.active != effective_active || actual_active != effective_active,
                prev.ghost_enabled != effective_ghost || !data_same,
                data_same,
                prev.completion_open,
            ),
            _ => (true, true, true, data_same, false),
        }
    };
    let completion_changed =
        prev_completion_open != completion_open || actual_completion != completion_open;
    if !placeholder_changed && !active_changed && !ghost_changed && !completion_changed {
        return;
    }
    let next_placeholder = placeholder_changed.then(|| placeholder.to_owned());
    let next_ghost = ghost_changed
        .then(|| ghost_cache::resolve(ws, allow_ghost, has_draft, ghost_data_same, shared_stamp));
    #[cfg(test)]
    COMPOSER_INPUT_UPDATES.with(|c| c.set(c.get() + 1));
    ws.composer_input.update(cx, |input, cx| {
        if let Some(next_ph) = next_placeholder {
            input.set_placeholder(next_ph, cx);
        }
        if active_changed {
            input.set_prompt_suggestion(effective_active, cx);
        }
        if let Some(ref ghost) = next_ghost {
            input.set_history_ghost_shared(
                effective_ghost,
                std::sync::Arc::clone(&ghost.entries),
                cx,
            );
        }
        if completion_changed {
            slash_at_glue::sync_input_completion(
                &cp.text,
                cp.pending_completion_caret,
                prev_completion_open,
                completion_open,
                input,
                cx,
            );
        }
    });
    let mut cache = ws.suggestion_sync.0.borrow_mut();
    match &mut *cache {
        Some(prev) if prev.input_id == input_id => {
            if placeholder_changed {
                prev.placeholder.clear();
                prev.placeholder.push_str(placeholder);
            }
            (prev.active, prev.completion_open) = (effective_active, completion_open);
            if let Some(ghost) = next_ghost {
                prev.ghost_enabled = effective_ghost;
                prev.ghost = ghost;
            }
        }
        slot => {
            *slot = Some(slash_at_glue::SyncedComposerInput {
                input_id,
                placeholder: placeholder.to_owned(),
                active: effective_active,
                ghost_enabled: effective_ghost,
                ghost: next_ghost.unwrap_or_default(),
                completion_open,
            });
        }
    }
}

/// Accepts the active prompt suggestion into `composer_input` as an undoable edit without sending.
pub(crate) fn accept(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if has_blocking_overlay(ws) {
        return false;
    }
    let Some(text) = ws
        .workspace
        .composer
        .active_prompt_suggestion()
        .map(str::to_owned)
    else {
        return false;
    };
    let ready = {
        let input = ws.composer_input.read(cx);
        input.is_empty() && input.marked_range().is_none()
    };
    if !ready {
        return false;
    }
    let inserted = ws.composer_input.update(cx, |input, cx| {
        input.insert_undoable(&text, window.as_deref(), cx)
    });
    if !inserted {
        return false;
    }
    ws.workspace.composer.text = ws.composer_input.read(cx).text().to_owned();
    ws.flush_live_draft(cx);
    sync_composer_input_suggestion(ws, cx);
    ws.focus_composer_opt(window, cx);
    cx.notify();
    true
}

/// Dismisses the active prompt suggestion on the selected live tab and clears projected state.
pub(crate) fn dismiss(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    if has_blocking_overlay(ws) {
        sync_composer_input_suggestion(ws, cx);
        return false;
    }
    let offered = ws.workspace.composer.active_prompt_suggestion().is_some();
    let mut changed = false;
    if offered && ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        changed |= cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs
                .get_mut(g.0.selected)
                .is_some_and(|tab| tab.chat.prompt_suggestion.dismiss())
        });
    }
    if offered {
        changed |= ws.workspace.composer.prompt_suggestion.take().is_some();
    }
    sync_composer_input_suggestion(ws, cx);
    if changed {
        cx.notify();
    }
    changed
}

/// Applies an optional `composerAutopredict` write from guest UI preferences without emitting theme
/// change notifications.
pub(crate) fn apply_autopredict_pref(
    ws: &mut WingsWorkspace,
    auto: Option<bool>,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(enabled) = auto {
        let prev = std::mem::replace(&mut ws.live.composer_autopredict_disabled, !enabled);
        if prev != !enabled {
            on_autopredict_changed(ws, enabled, cx);
        }
    }
}

/// Updates projected suggestion state immediately when `composerAutopredict` toggles.
pub(crate) fn on_autopredict_changed(
    ws: &mut WingsWorkspace,
    enabled: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    if !enabled {
        ws.workspace.composer.prompt_suggestion = None;
    } else if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        if let Some(tab) = client.tabs.get(client.selected) {
            project_tab_suggestion(client, tab, &ws.live, &mut ws.workspace.composer);
        } else {
            ws.workspace.composer.prompt_suggestion = None;
        }
    }
    let _ = slash_at_glue::sync_completion_catalogs(ws);
    sync_composer_input_suggestion(ws, cx);
    cx.notify();
}

/// Dispatches prompt-suggestion [`ComposerAction`] variants to [`accept`] or [`dismiss`].
pub(crate) fn handle_action(
    ws: &mut WingsWorkspace,
    action: ComposerAction,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        ComposerAction::AcceptPromptSuggestion => {
            let _ = accept(ws, window, cx);
        }
        ComposerAction::DismissPromptSuggestion => {
            let _ = dismiss(ws, cx);
        }
        ComposerAction::AcceptCompletion(idx) => {
            let _ = slash_at_glue::accept_completion_and_sync(ws, Some(idx), false, cx);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Focusable, KeyDownEvent, Keystroke, Modifiers, PlatformInput, TestAppContext,
        VisualTestContext, WindowHandle,
    };
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::Command;
    use wings_protocol::core::{Client, Phase};
    use wings_shell::model::ShellAction;

    use super::sync_composer_input_suggestion;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    fn key_down(key: &str, modifiers: Modifiers) -> PlatformInput {
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        })
    }

    fn seed_window(
        cx: &mut TestAppContext,
    ) -> (
        WindowHandle<WingsWorkspace>,
        VisualTestContext,
        UnboundedReceiver<Command>,
    ) {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.stored = "sess-1".into();
        client.tabs[0].chat.subscription = "sub-1".into();
        let ps = &mut client.tabs[0].chat.prompt_suggestion;
        ps.note_start(&json!({ "turn_id": "t1" }));
        ps.note_complete();
        ps.note_suggestion(&json!({ "turn_id": "t1", "text": "Run checks" }));
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            sync_composer_input_suggestion(ws, cx);
            ws.focus_composer(w, cx);
            cx.notify();
        })
        .expect("seed workspace");
        vcx.run_until_parked();
        (win, vcx, rx)
    }

    fn has_hint(vcx: &mut VisualTestContext) -> bool {
        vcx.debug_bounds("composer-prompt-suggestion-hint")
            .is_some()
    }

    fn is_composer_focused(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) -> bool {
        win.update(vcx, |ws, w, cx| {
            ws.composer_input.focus_handle(cx).is_focused(w) && ws.workspace.composer.focused
        })
        .expect("read composer focus")
    }

    fn press_key(vcx: &mut VisualTestContext, key: &str, modifiers: Modifiers) {
        let _ = vcx.update(|w, c| w.dispatch_event(key_down(key, modifiers), c));
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn command_palette_dismiss_restores_composer_focus_and_tab_accept(cx: &mut TestAppContext) {
        let (win, mut vcx, _rx) = seed_window(cx);
        let cmd = vcx.update(|_, cx| Modifiers::secondary_key(cx));
        assert!(has_hint(&mut vcx) && is_composer_focused(win, &mut vcx));

        press_key(&mut vcx, "k", cmd);
        let open = win
            .read_with(&vcx, |ws, _| {
                (ws.shell.command_palette_open, ws.palette_return_composer)
            })
            .expect("read palette open");
        assert_eq!(open, (true, true));
        assert!(!has_hint(&mut vcx) && !is_composer_focused(win, &mut vcx));
        press_key(&mut vcx, "tab", Modifiers::none());
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.text.clone())
                .expect("read draft"),
            ""
        );

        // Escape restores composer focus and hint visibility.
        press_key(&mut vcx, "escape", Modifiers::none());
        assert!(is_composer_focused(win, &mut vcx) && has_hint(&mut vcx));

        // Cmd+K toggle-off, backdrop click and menu toggle all restore focus.
        press_key(&mut vcx, "k", cmd);
        press_key(&mut vcx, "k", cmd);
        assert!(is_composer_focused(win, &mut vcx) && has_hint(&mut vcx));

        press_key(&mut vcx, "k", cmd);
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::CloseCommandPalette, w, cx);
        })
        .expect("backdrop close");
        vcx.run_until_parked();
        assert!(is_composer_focused(win, &mut vcx) && has_hint(&mut vcx));

        press_key(&mut vcx, "k", cmd);
        win.update(&mut vcx, |ws, _, _| {
            ws.shell.command_query = "zzz-none".into();
        })
        .expect("set unmatched query");
        press_key(&mut vcx, "enter", Modifiers::none());
        assert!(!is_composer_focused(win, &mut vcx), "nothing to run");
        press_key(&mut vcx, "escape", Modifiers::none());
        assert!(is_composer_focused(win, &mut vcx) && has_hint(&mut vcx));
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.shell.command_query.clone())
                .expect("read query"),
            ""
        );

        win.update(&mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx))
            .expect("toggle open");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx))
            .expect("toggle close");
        vcx.run_until_parked();
        assert!(is_composer_focused(win, &mut vcx) && has_hint(&mut vcx));

        // Pressing Tab without manually refocusing accepts the offered draft.
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.text.clone())
                .expect("read accepted draft"),
            "Run checks"
        );
    }

    #[gpui::test]
    fn command_palette_escape_does_not_steal_focus_when_unfocused(cx: &mut TestAppContext) {
        let (win, mut vcx, _rx) = seed_window(cx);
        let cmd = vcx.update(|_, cx| Modifiers::secondary_key(cx));
        win.update(&mut vcx, |ws, w, cx| {
            ws.workspace.composer.focused = false;
            ws.restore_root_focus(Some(w), cx);
            cx.notify();
        })
        .expect("focus root");
        vcx.run_until_parked();

        press_key(&mut vcx, "k", cmd);
        assert_eq!(
            win.read_with(&vcx, |ws, _| {
                (ws.shell.command_palette_open, ws.palette_return_composer)
            })
            .expect("read palette state"),
            (true, false)
        );
        press_key(&mut vcx, "escape", Modifiers::none());
        let state = win
            .update(&mut vcx, |ws, w, cx| {
                (
                    ws.shell.command_palette_open,
                    ws.composer_input.focus_handle(cx).is_focused(w),
                    ws.workspace.composer.focused,
                    ws.focus.is_focused(w),
                )
            })
            .expect("read focus after escape");
        assert_eq!(state, (false, false, false, true));
    }

    #[gpui::test]
    fn command_palette_run_command_and_dismiss_overlays_clear_restore(cx: &mut TestAppContext) {
        let (win, mut vcx, _rx) = seed_window(cx);
        let cmd = vcx.update(|_, cx| Modifiers::secondary_key(cx));

        press_key(&mut vcx, "k", cmd);
        win.update(&mut vcx, |ws, w, cx| {
            assert!(ws.palette_return_composer);
            ws.handle_shell_action(ShellAction::RunCommand("toggle-overview".into()), w, cx);
        })
        .expect("run command");
        vcx.run_until_parked();
        let after_run = win
            .update(&mut vcx, |ws, w, cx| {
                (
                    ws.shell.command_palette_open,
                    ws.palette_return_composer,
                    ws.composer_input.focus_handle(cx).is_focused(w),
                    ws.workspace.composer.focused,
                    ws.focus.is_focused(w),
                )
            })
            .expect("read after run");
        assert_eq!(after_run, (false, false, false, false, true));

        // Re-open from root and escape: cleared flag must not restore composer focus.
        press_key(&mut vcx, "k", cmd);
        press_key(&mut vcx, "escape", Modifiers::none());
        assert!(!is_composer_focused(win, &mut vcx));

        // dismiss_transient_overlays clears palette_return_composer without restoring focus.
        win.update(&mut vcx, |ws, w, cx| ws.focus_composer(w, cx))
            .expect("refocus composer");
        vcx.run_until_parked();
        press_key(&mut vcx, "k", cmd);
        let dismissed = win
            .update(&mut vcx, |ws, w, cx| {
                assert!(ws.palette_return_composer);
                let ok = ws.dismiss_transient_overlays(cx);
                (
                    ok,
                    ws.shell.command_palette_open,
                    ws.palette_return_composer,
                    ws.composer_input.focus_handle(cx).is_focused(w),
                )
            })
            .expect("dismiss overlays");
        assert_eq!(dismissed, (true, false, false, false));
    }

    #[gpui::test]
    fn history_ghost_disabled_and_deep_link_confirm_overlay_blocking(cx: &mut TestAppContext) {
        use std::borrow::Cow;
        use wings_transcript::model::{MessageRole, TranscriptMessage};

        let (win, mut vcx, _rx) = seed_window(cx);
        let confirm = crate::globals::deep_link::modal::DeepLinkConfirmState::new(
            crate::globals::deep_link::parse_deep_link("hermes://plugin/install?repo=Owner/Pkg"),
        );
        win.update(&mut vcx, |ws, w, cx| {
            ws.workspace.composer.prompt_suggestion = None;
            ws.workspace.composer.history_ghost_disabled = false;
            assert!(!super::has_blocking_overlay(ws));
            assert!(matches!(super::composer_for_render(ws), Cow::Borrowed(_)));

            ws.deep_link_confirm = Some(confirm.clone());
            assert!(super::has_blocking_overlay(ws));
            let masked = super::composer_for_render(ws);
            assert!(matches!(masked, Cow::Owned(_)) && masked.history_ghost_disabled);

            ws.workspace.composer.history_ghost_disabled = true;
            assert!(matches!(super::composer_for_render(ws), Cow::Borrowed(_)));

            ws.workspace.composer.history_ghost_disabled = false;
            ws.deep_link_confirm = None;
            ws.workspace.transcript.messages = vec![TranscriptMessage {
                id: "m-1".into(),
                role: MessageRole::User,
                content: "deploy release candidate".into(),
                ..TranscriptMessage::default()
            }]
            .into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("deploy rel", cx));
            ws.workspace.composer.text = "deploy rel".into();
            ws.flush_live_draft(cx);
            ws.focus_composer(w, cx);
            sync_composer_input_suggestion(ws, cx);
            cx.notify();
        })
        .expect("seed history ghost");
        vcx.update(|w, a| {
            w.refresh();
            w.draw(a).clear(a);
        });
        vcx.run_until_parked();
        let suffix = |v: &VisualTestContext| {
            win.read_with(v, |ws, cx| {
                ws.composer_input
                    .read(cx)
                    .history_ghost_suffix()
                    .map(str::to_owned)
            })
            .expect("read suffix")
        };
        assert_eq!(suffix(&vcx).as_deref(), Some("ease candidate"));

        win.update(&mut vcx, |ws, _, cx| {
            ws.deep_link_confirm = Some(confirm);
            sync_composer_input_suggestion(ws, cx);
        })
        .expect("block with deep link confirm");
        assert_eq!(suffix(&vcx), None);
    }

    #[gpui::test]
    fn sync_composer_input_suggestion_skips_noop_updates(cx: &mut TestAppContext) {
        use wings_transcript::model::{MessageRole, TranscriptMessage};

        let (win, mut vcx, _rx) = seed_window(cx);
        let msg = |id: &str, role: MessageRole, content: &str| TranscriptMessage {
            id: id.into(),
            role,
            content: content.into(),
            ..TranscriptMessage::default()
        };
        let confirm = crate::globals::deep_link::modal::DeepLinkConfirmState::new(
            crate::globals::deep_link::parse_deep_link("hermes://plugin/install?repo=Owner/Pkg"),
        );

        win.update(&mut vcx, |ws, _, cx| {
            let _ = super::take_composer_input_update_count();
            sync_composer_input_suggestion(ws, cx);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);

            // Typing first char clears active prompt suggestion + placeholder -> 1 update.
            ws.workspace.composer.text = "a".into();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);

            // Subsequent mid-sentence edit keeps placeholder, active, and ghost identical -> 0.
            ws.workspace.composer.text = "ab".into();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);

            // Changing explicit placeholder triggers 1 update; repeat triggers 0.
            ws.workspace.composer.placeholder = "Ask Alpha anything".into();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);

            // Adding a user message triggers 1 update; repeat and assistant message trigger 0.
            ws.workspace
                .transcript
                .messages
                .push(msg("u-1", MessageRole::User, "deploy staging"));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);
            ws.workspace
                .transcript
                .messages
                .push(msg("a-1", MessageRole::Assistant, "done"));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);

            // Mutating a user message in place refreshes history ghost.
            ws.workspace.transcript.messages[0].content = "deploy prod".into();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);

            // Blocking overlay disables history ghost once; repeated syncs skip; unblocking restores.
            ws.deep_link_confirm = Some(confirm);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);
            ws.deep_link_confirm = None;
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);

            // Autopredict toggle updates once.
            ws.live.composer_autopredict_disabled = true;
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 1);
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(super::take_composer_input_update_count(), 0);
        })
        .expect("verify noop suggestion syncs");
    }
}
