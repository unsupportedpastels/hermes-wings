//! Deferred confirmation modal for inbound plugin install deep links.
//!
//! Displays a redacted summary built strictly from validated [`DeepLinkAction`]
//! fields (never raw URIs, query secrets, or fragments). Confirming queues the
//! action's bridge payload onto [`super::ConfirmedDeepLinks`] and opens
//! [`NavDestination::Plugins`] without directly invoking any plugin installer.

use std::collections::VecDeque;
use std::time::Instant;
use wings_ui::scale::px;

use gpui::{
    BorrowAppContext, Context, Deferred, Div, InteractiveElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::model::NavDestination;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::ButtonVariant::{Primary, Secondary};
use wings_ui::controls::{ButtonSize::Sm, button};
use wings_ui::icon::icon;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::bridge_ops_plugin_install::{DeepLinkAction, PluginInstallLegacyHint};
use crate::workspace::WingsWorkspace;

use super::{ConfirmedDeepLinks, MAX_PENDING_DEEP_LINKS, PendingDeepLinks, parse_deep_link};

const MODAL_MAX_WIDTH: f32 = 420.0;
const MODAL_TOP_OFFSET: f32 = 128.0;
const MAX_WAITING_ITEMS: usize = MAX_PENDING_DEEP_LINKS.saturating_sub(1);

/// Active plugin deep-link confirmation modal state held by [`WingsWorkspace`].
///
/// Stores only validated [`DeepLinkAction`] values (never raw query parameters)
/// plus a bounded FIFO backlog so floods cannot swap out the entry currently
/// under review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepLinkConfirmState {
    current: DeepLinkAction,
    queued: VecDeque<DeepLinkAction>,
}

impl DeepLinkConfirmState {
    /// Creates a new confirmation state displaying `current`.
    pub fn new(current: DeepLinkAction) -> Self {
        Self {
            current,
            queued: VecDeque::new(),
        }
    }

    /// Returns the number of additional validated actions queued behind the active one.
    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    /// Returns a redacted summary built strictly from validated action fields.
    pub fn summary_text(&self) -> String {
        format_action_summary(&self.current)
    }

    fn enqueue(&mut self, action: DeepLinkAction) {
        if self.queued.len() >= MAX_WAITING_ITEMS {
            self.queued.pop_front();
        }
        self.queued.push_back(action);
    }

    fn advance(mut self) -> (DeepLinkAction, Option<Self>) {
        let current = self.current;
        let next = self.queued.pop_front().map(|next_current| Self {
            current: next_current,
            queued: self.queued,
        });
        (current, next)
    }
}

fn format_action_summary(action: &DeepLinkAction) -> String {
    match action {
        DeepLinkAction::PluginCatalogInstall { name, .. } => format!("Catalog plugin: {name}"),
        DeepLinkAction::PluginInstall {
            spec,
            plugin_id,
            enable,
            force,
            legacy_hint,
            ..
        } => {
            let kind = match legacy_hint {
                Some(PluginInstallLegacyHint::Agent) => "Agent plugin",
                Some(PluginInstallLegacyHint::Desktop) => "Desktop plugin",
                None => "Plugin",
            };
            let mut parts = vec![format!("{kind}: github.com/{}/{}", spec.owner, spec.repo)];
            if let Some(git_ref) = &spec.git_ref {
                parts.push(format!("ref: {git_ref}"));
            }
            if let Some(subpath) = &spec.subpath {
                parts.push(format!("path: {subpath}"));
            }
            if let Some(id) = plugin_id {
                parts.push(format!("id: {id}"));
            }
            if *force {
                parts.push("force reinstall".to_owned());
            }
            if !*enable {
                parts.push("disabled after install".to_owned());
            }
            parts.join(" · ")
        }
        DeepLinkAction::Launch { .. } | DeepLinkAction::Ignore => {
            "Plugin install request".to_owned()
        }
    }
}

/// Drains [`PendingDeepLinks`], parses each URI, and queues installable actions
/// into `ws.deep_link_confirm`.
///
/// Returns immediately with zero allocations and zero webview mounts when no
/// pending deep links are queued.
pub(crate) fn drain_pending_deep_links(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let has_pending = cx
        .try_global::<PendingDeepLinks>()
        .is_some_and(|queue| !queue.is_empty());
    if !has_pending {
        return;
    }
    let urls = cx.update_global::<PendingDeepLinks, _>(|queue, _| queue.drain_all());
    let was_none = ws.deep_link_confirm.is_none();
    for url in urls {
        let action = parse_deep_link(&url);
        if action.to_bridge_payload().is_none() {
            continue;
        }
        match ws.deep_link_confirm.as_mut() {
            Some(state) => state.enqueue(action),
            None => ws.deep_link_confirm = Some(DeepLinkConfirmState::new(action)),
        }
    }
    if was_none && ws.deep_link_confirm.is_some() && ws.rename.is_none() && ws.delete.is_none() {
        if ws.shell.command_palette_open {
            ws.close_command_palette(false, None, cx);
        }
        ws.palette_return_composer = false;
        ws.workspace.composer.focused = false;
        ws.workspace.sidebar.search_focused = false;
        ws.pending_focus_root = true;
    }
}

impl ConfirmedDeepLinks {
    pub(super) fn push_for(&mut self, owner: Option<gpui::WindowId>, payload: serde_json::Value) {
        if self.payloads.len() >= super::MAX_CONFIRMED_DEEP_LINKS {
            self.payloads.pop_front();
        }
        self.payloads.push_back((owner, payload));
    }

    pub(crate) fn drain_for(&mut self, window: Option<gpui::WindowId>) -> Vec<serde_json::Value> {
        let mut ready = Vec::new();
        self.payloads.retain_mut(|(owner, value)| {
            if owner.is_some() && *owner != window {
                return true;
            }
            ready.push(value.take());
            false
        });
        ready
    }

    pub(crate) fn forget(&mut self, window: gpui::WindowId) {
        self.payloads.retain(|(owner, _)| *owner != Some(window));
    }
}

/// Confirms the active plugin deep link, appending its bridge payload to
/// [`ConfirmedDeepLinks`], advancing the queue, and navigating to
/// [`NavDestination::Plugins`]. Never invokes the plugin installer directly.
pub(crate) fn confirm_deep_link(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(state) = ws.deep_link_confirm.take() else {
        return;
    };
    let (action, next) = state.advance();
    ws.deep_link_confirm = next;
    if let Some(payload) = action.to_bridge_payload() {
        let owner = window
            .as_ref()
            .map(|w| w.window_handle().window_id())
            .or(ws.secondary.window_id);
        cx.default_global::<ConfirmedDeepLinks>()
            .push_for(owner, payload);
    }
    if let Some(win) = window {
        ws.navigate_to(NavDestination::Plugins, Instant::now(), win, cx);
        // Navigating within an already subscribed document need not signal readiness again.
        crate::live_bridge_helpers::deliver_confirmed_links(&ws.secondary, cx);
        if ws.deep_link_confirm.is_some() {
            ws.restore_root_focus(Some(win), cx);
        }
    } else {
        ws.shell.select_nav(NavDestination::Plugins);
        ws.shell.show_tab_bar = false;
        if ws.deep_link_confirm.is_some() {
            ws.restore_root_focus(None, cx);
        }
    }
    cx.notify();
}

/// Cancels the active plugin deep link, dropping it without queuing a confirmed
/// payload and advancing to the next queued entry if one exists.
pub(crate) fn cancel_deep_link(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(state) = ws.deep_link_confirm.take() else {
        return;
    };
    let (_, next) = state.advance();
    ws.deep_link_confirm = next;
    ws.restore_root_focus(window, cx);
    cx.notify();
}

fn confirm_modal_card(
    state: &DeepLinkConfirmState,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let entity = cx.entity();
    let (w_cancel, w_confirm) = (entity.downgrade(), entity.downgrade());
    let heading = div()
        .debug_selector(|| "portal-deep-link-modal-title".to_owned())
        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(strings::SETTINGS_PLUGINS_INSTALL_MODAL_TITLE);
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(Icon::Plug, 15.0, theme.text_primary()))
        .child(heading);

    let intro = div()
        .w_full()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_secondary())
        .child(strings::SETTINGS_PLUGINS_INSTALL_MODAL_SECURITY_INTRO);

    let summary = div()
        .debug_selector(|| "portal-deep-link-modal-summary".to_owned())
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.badge_neutral_fill())
        .border_1()
        .border_color(theme.border_hairline())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_primary())
        .child(SharedString::from(state.summary_text()));

    let mut card = div()
        .id("portal-deep-link-modal")
        .debug_selector(|| "portal-deep-link-modal".to_owned())
        .w_full()
        .max_w(px(MODAL_MAX_WIDTH))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(intro)
        .child(summary);

    if state.queued_count() > 0 {
        card = card.child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .text_color(theme.text_tertiary())
                .child(SharedString::from(format!(
                    "{} more pending",
                    state.queued_count()
                ))),
        );
    }

    let cancel_btn = button(
        "portal-deep-link-modal-cancel",
        strings::COMMON_CANCEL,
        Secondary,
        Sm,
        theme,
    )
    .debug_selector(|| "portal-deep-link-modal-cancel".to_owned())
    .on_click(move |_, w, cx| {
        let _ = w_cancel.update(cx, |ws, cx| cancel_deep_link(ws, Some(w), cx));
    });
    let confirm_btn = button(
        "portal-deep-link-modal-confirm",
        strings::COMMON_CONFIRM,
        Primary,
        Sm,
        theme,
    )
    .debug_selector(|| "portal-deep-link-modal-confirm".to_owned())
    .on_click(move |_, w, cx| {
        let _ = w_confirm.update(cx, |ws, cx| confirm_deep_link(ws, Some(w), cx));
    });

    card.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(cancel_btn)
            .child(confirm_btn),
    )
}

/// Renders the transparent click-away backdrop and centered deep-link
/// confirmation card as deferred z-order layers.
pub(crate) fn render_deep_link_modal(
    state: &DeepLinkConfirmState,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let w_bg = cx.entity().downgrade();
    let bg = div()
        .id("portal-deep-link-modal-backdrop")
        .debug_selector(|| "portal-deep-link-modal-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.transparent())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            cx.stop_propagation();
            let _ = w_bg.update(cx, |ws, cx| cancel_deep_link(ws, Some(w), cx));
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(MODAL_TOP_OFFSET))
        .px(px(16.0))
        .child(confirm_modal_card(state, theme, cx));
    vec![
        deferred_layer(bg, MODAL_BACKDROP),
        deferred_layer(sheet, MODAL_CONTENT),
    ]
}

#[cfg(test)]
#[path = "deep_link_window_tests.rs"]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{register_globals, webview_count};
    use crate::prompt_suggestion_glue::has_blocking_overlay;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::{
        Focusable, KeyDownEvent, Keystroke, Modifiers, PlatformInput, Point, VisualTestContext,
        WindowHandle,
    };
    use serde_json::json;
    use wings_shell::model::ShellAction;

    fn fixture_opts() -> RuntimeOptions {
        RuntimeOptions {
            fixture_mode: true,
            ..RuntimeOptions::default()
        }
    }

    fn open_fixture_window(
        cx: &mut gpui::TestAppContext,
        base: LoadedWorkspace,
    ) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
        install_test_guards();
        let opts = fixture_opts();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |_, w, _| w.activate_window()).unwrap();
        vcx.run_until_parked();
        (win, vcx)
    }

    fn dispatch_key(vcx: &mut VisualTestContext, key: &str, key_char: Option<&str>, is_held: bool) {
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::none(),
                key: key.to_owned(),
                key_char: key_char.map(str::to_owned),
            },
            is_held,
            prefer_character_input: false,
        };
        let _ = vcx.update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(ev), cx));
        vcx.run_until_parked();
    }

    fn enqueue_and_render(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, u: &str) {
        let url = u.to_owned();
        vcx.update(|_, cx| cx.default_global::<PendingDeepLinks>().push(url));
        win.update(vcx, |_, _, cx| cx.notify()).unwrap();
        vcx.run_until_parked();
    }

    fn summary(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> Option<String> {
        win.read_with(vcx, |ws, _| {
            ws.deep_link_confirm
                .as_ref()
                .map(DeepLinkConfirmState::summary_text)
        })
        .unwrap()
    }

    #[test]
    fn summary_redacts_raw_query_secrets_and_fragments() {
        let uri = "hermes://plugin/install?repo=Owner/Pkg&ref=v1.2.3&subpath=ui&id=pkg-ui&force=1&enable=0&token=topsecret123&api_key=leakme#fragsecret";
        let action = parse_deep_link(uri);
        let state = DeepLinkConfirmState::new(action.clone());
        let summary = state.summary_text();
        assert!(summary.contains("github.com/Owner/Pkg"), "{summary}");
        assert!(summary.contains("ref: v1.2.3"), "{summary}");
        assert!(summary.contains("path: ui"), "{summary}");
        assert!(summary.contains("id: pkg-ui"), "{summary}");
        assert!(summary.contains("force reinstall"), "{summary}");
        assert!(summary.contains("disabled after install"), "{summary}");
        let payload = action.to_bridge_payload().expect("payload").to_string();
        for secret in ["topsecret123", "leakme", "fragsecret", "api_key", "token"] {
            assert!(!summary.contains(secret), "leaked {secret} in {summary}");
            assert!(!payload.contains(secret), "leaked {secret} in {payload}");
        }
    }

    #[gpui::test]
    fn confirm_and_cancel_modal_advance_queue_and_update_globals(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = fixture_opts();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                opts,
                cx,
            )
        });
        cx.run_until_parked();
        assert!(
            win.read_with(cx, |ws, _| ws.deep_link_confirm.is_none())
                .unwrap()
        );
        cx.update(|cx| {
            super::super::dispatch_deep_link(
                "hermes://plugin/install?catalog=Alpha&token=secretA",
                cx,
            );
            super::super::dispatch_deep_link(
                "hermes://plugin-desktop?repo=Owner/Beta&token=secretB",
                cx,
            );
            super::super::dispatch_deep_link(
                "hermes://plugin/install?catalog=Gamma&token=secretC",
                cx,
            );
            assert_eq!(cx.windows().len(), 1);
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();

        // Modal opens on render without mounting webviews or auto-confirming.
        win.read_with(&vcx, |ws, cx| {
            let st = ws.deep_link_confirm.as_ref().expect("modal open");
            assert_eq!(st.summary_text(), "Catalog plugin: Alpha");
            assert!(!st.summary_text().contains("secretA"));
            assert_eq!(st.queued_count(), 2);
            assert_eq!(webview_count(cx), 0);
            assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();

        // Clicking inside card keeps modal open; command palette stays blocked.
        let card = vcx
            .debug_bounds("portal-deep-link-modal")
            .expect("modal bounds");
        vcx.simulate_click(
            Point::new(card.origin.x + px(12.0), card.origin.y + px(12.0)),
            Modifiers::none(),
        );
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::OpenCommandPalette, w, cx);
            assert!(!ws.shell.command_palette_open);
            assert_eq!(
                ws.deep_link_confirm
                    .as_ref()
                    .map(DeepLinkConfirmState::summary_text)
                    .as_deref(),
                Some("Catalog plugin: Alpha")
            );
        })
        .unwrap();

        // Cancel button drops Alpha and advances to Beta.
        let cancel = vcx
            .debug_bounds("portal-deep-link-modal-cancel")
            .expect("cancel bounds");
        vcx.simulate_click(cancel.center(), Modifiers::none());
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, cx| {
            let st = ws.deep_link_confirm.as_ref().expect("Beta open");
            assert_eq!(st.summary_text(), "Desktop plugin: github.com/Owner/Beta");
            assert_eq!(st.queued_count(), 1);
            assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();

        // Confirm button pushes Beta payload, navigates to Plugins, and advances to Gamma.
        let confirm = vcx
            .debug_bounds("portal-deep-link-modal-confirm")
            .expect("confirm bounds");
        vcx.simulate_click(confirm.center(), Modifiers::none());
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, cx| {
            let st = ws.deep_link_confirm.as_ref().expect("Gamma open");
            assert_eq!(st.summary_text(), "Catalog plugin: Gamma");
            assert_eq!(st.queued_count(), 0);
            assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
            let confirmed = cx.global::<ConfirmedDeepLinks>();
            assert_eq!(confirmed.len(), 1);
        })
        .unwrap();

        // Backdrop click drops Gamma and closes modal.
        vcx.simulate_click(Point::new(px(4.0), px(4.0)), Modifiers::none());
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.deep_link_confirm.is_none())
                .unwrap()
        );

        vcx.update(|_, cx| {
            let drained = cx.default_global::<ConfirmedDeepLinks>().drain_all();
            assert_eq!(
                drained,
                vec![json!({
                    "kind": "plugin-desktop",
                    "name": "",
                    "params": {
                        "repo": "https://github.com/Owner/Beta.git",
                        "enable": "1",
                        "force": "0"
                    }
                })]
            );
        });
    }

    #[gpui::test]
    fn keyboard_swallows_enter_and_held_escape_and_flood_keeps_current(
        cx: &mut gpui::TestAppContext,
    ) {
        let (win, mut vcx) = open_fixture_window(cx, LoadedWorkspace::empty(None));
        win.update(&mut vcx, |ws, w, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("keep draft", cx));
            ws.workspace.composer.text = "keep draft".into();
            ws.focus_composer(w, cx);
        })
        .unwrap();
        enqueue_and_render(win, &mut vcx, "hermes://plugin/install?catalog=First");
        for i in 0..(MAX_PENDING_DEEP_LINKS + 5) {
            vcx.update(|_, cx| {
                cx.default_global::<PendingDeepLinks>()
                    .push(format!("hermes://plugin/install?catalog=Item{i}"));
            });
            win.update(&mut vcx, |ws, _, cx| drain_pending_deep_links(ws, cx))
                .unwrap();
        }
        win.update(&mut vcx, |ws, w, cx| {
            let st = ws.deep_link_confirm.as_ref().expect("open");
            assert_eq!(st.summary_text(), "Catalog plugin: First");
            assert_eq!(st.queued_count(), MAX_WAITING_ITEMS);
            assert!(ws.focus.is_focused(w) && !ws.composer_input.focus_handle(cx).is_focused(w));
        })
        .unwrap();

        // Held Escape, bare/held Enter, and printable keys must not confirm, cancel, or leak.
        for (key, ch, held) in [
            ("escape", None, true),
            ("enter", None, false),
            ("enter", None, true),
            ("x", Some("x"), false),
        ] {
            dispatch_key(&mut vcx, key, ch, held);
        }
        win.read_with(&vcx, |ws, cx| {
            let st = ws.deep_link_confirm.as_ref().expect("still open");
            assert_eq!(st.summary_text(), "Catalog plugin: First");
            assert_eq!(st.queued_count(), MAX_WAITING_ITEMS);
            assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
            assert_eq!(ws.workspace.composer.text, "keep draft");
            assert!(ws.workspace.transcript.messages.is_empty());
        })
        .unwrap();

        // Bare Escape cancels First; Enter stays swallowed on Item6; explicit click confirms.
        dispatch_key(&mut vcx, "escape", None, false);
        assert_eq!(summary(win, &vcx).as_deref(), Some("Catalog plugin: Item6"));
        dispatch_key(&mut vcx, "enter", None, false);
        dispatch_key(&mut vcx, "enter", None, true);
        assert_eq!(summary(win, &vcx).as_deref(), Some("Catalog plugin: Item6"));
        assert!(vcx.update(|_, cx| cx.try_global::<ConfirmedDeepLinks>().is_none()));

        let confirm = vcx
            .debug_bounds("portal-deep-link-modal-confirm")
            .expect("confirm bounds");
        vcx.simulate_click(confirm.center(), Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let confirmed = cx.default_global::<ConfirmedDeepLinks>().drain_all();
            assert_eq!(
                confirmed,
                vec![json!({"kind": "plugin", "name": "install", "params": {"catalog": "Item6"}})]
            );
        });
        assert_eq!(summary(win, &vcx).as_deref(), Some("Catalog plugin: Item7"));
        win.update(&mut vcx, |ws, _, cx| {
            assert!(ws.dismiss_transient_overlays(cx));
        })
        .unwrap();
        assert_eq!(summary(win, &vcx).as_deref(), Some("Catalog plugin: Item8"));
    }

    #[gpui::test]
    fn opening_modal_closes_command_palette_and_blocks_focus_restore(
        cx: &mut gpui::TestAppContext,
    ) {
        let (win, mut vcx) = open_fixture_window(cx, LoadedWorkspace::empty(None));
        win.update(&mut vcx, |ws, w, cx| {
            ws.focus_composer(w, cx);
            assert!(!has_blocking_overlay(ws));
            ws.toggle_command_palette(w, cx);
            assert!(ws.shell.command_palette_open && ws.palette_return_composer);
        })
        .unwrap();
        enqueue_and_render(win, &mut vcx, "hermes://plugin/install?catalog=Alpha");
        win.update(&mut vcx, |ws, w, cx| {
            assert!(!ws.shell.command_palette_open && !ws.palette_return_composer);
            assert!(has_blocking_overlay(ws));
            assert!(ws.focus.is_focused(w) && !ws.composer_input.focus_handle(cx).is_focused(w));
            // A stale palette scrim dismiss must not restore composer focus while modal is open.
            ws.palette_return_composer = true;
            ws.handle_shell_action(ShellAction::CloseCommandPalette, w, cx);
            assert!(!ws.palette_return_composer && !ws.workspace.composer.focused);
            assert!(ws.focus.is_focused(w) && !ws.composer_input.focus_handle(cx).is_focused(w));
        })
        .unwrap();
    }

    #[gpui::test]
    fn rename_and_delete_take_precedence_over_deep_link_modal(cx: &mut gpui::TestAppContext) {
        let mut base = LoadedWorkspace::empty(None);
        let sid = base.create_new_chat(None);
        let (win, mut vcx) = open_fixture_window(cx, base);
        let s1 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| ws.begin_rename_session(&s1, w, cx))
            .unwrap();
        vcx.run_until_parked();
        enqueue_and_render(win, &mut vcx, "hermes://plugin/install?catalog=Queued1");
        assert!(vcx.debug_bounds("portal-rename-modal").is_some());
        assert!(vcx.debug_bounds("portal-deep-link-modal").is_none());
        assert!(
            win.update(&mut vcx, |ws, w, cx| {
                ws.rename_input.focus_handle(cx).is_focused(w)
            })
            .unwrap()
        );

        dispatch_key(&mut vcx, "escape", None, false);
        assert!(vcx.debug_bounds("portal-deep-link-modal").is_some());
        assert_eq!(
            summary(win, &vcx).as_deref(),
            Some("Catalog plugin: Queued1")
        );
        win.update(&mut vcx, |ws, w, cx| {
            assert!(ws.rename.is_none() && ws.focus.is_focused(w));
            assert!(!ws.composer_input.focus_handle(cx).is_focused(w));
        })
        .unwrap();

        dispatch_key(&mut vcx, "escape", None, false);
        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| ws.begin_delete_session(&s2, w, cx))
            .unwrap();
        vcx.run_until_parked();
        enqueue_and_render(win, &mut vcx, "hermes://plugin/install?catalog=Queued2");
        assert!(vcx.debug_bounds("portal-delete-modal").is_some());
        assert!(vcx.debug_bounds("portal-deep-link-modal").is_none());

        dispatch_key(&mut vcx, "enter", None, false);
        assert!(vcx.debug_bounds("portal-deep-link-modal").is_some());
        assert_eq!(
            summary(win, &vcx).as_deref(),
            Some("Catalog plugin: Queued2")
        );
        win.update(&mut vcx, |ws, w, cx| {
            assert!(ws.delete.is_none() && !ws.workspace.sessions.contains_key(&sid));
            assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
            assert!(ws.focus.is_focused(w) && !ws.composer_input.focus_handle(cx).is_focused(w));
        })
        .unwrap();
    }

    #[gpui::test]
    fn cold_launch_deferred_connect_focus_does_not_steal_from_modal(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(opts, w, cx);
            assert!(ws.show_connect());
            let action = parse_deep_link("hermes://plugin/install?catalog=Cold");
            ws.deep_link_confirm = Some(DeepLinkConfirmState::new(action));
            ws.restore_root_focus(Some(w), cx);
            ws
        });
        cx.run_until_parked();
        win.update(cx, |ws, w, cx| {
            let gw = ws.gateway_input.focus_handle(cx);
            assert_eq!(w.focused(cx).as_ref(), Some(&ws.focus));
            assert_ne!(w.focused(cx).as_ref(), Some(&gw));
        })
        .unwrap();
    }
}
