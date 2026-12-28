//! Lightweight deferred modal for renaming a chat session.
//!
//! Uses [`wings_ui::z_order::deferred_layer`] with [`z_order::MODAL_BACKDROP`]
//! (transparent click-away) and [`z_order::MODAL_CONTENT`], hosting a
//! single-line [`wings_composer::ComposerInput`] styled strictly with `Theme`
//! tokens.

use gpui::{
    Context, Deferred, Div, Entity, Focusable, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
};
use wings_composer::ComposerInput;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::z_order;

use crate::workspace::WingsWorkspace;

/// Maximum permitted session title length in Unicode scalar values.
pub const MAX_SESSION_TITLE_CHARS: usize = 200;

/// Default placeholder restored when reopening or closing a session rename modal.
pub(crate) const SESSION_PLACEHOLDER: &str = strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER;

/// Clears the shared rename input and restores the default session placeholder.
pub(crate) fn clear_rename_input(input: &mut ComposerInput, cx: &mut Context<ComposerInput>) {
    input.clear(cx);
    input.set_placeholder(SESSION_PLACEHOLDER, cx);
}

const EMPTY_TITLE_ERR: &str = "Title cannot be empty.";
const TOO_LONG_TITLE_ERR: &str = "Title must be 200 characters or fewer.";
const SERVER_RENAME_TITLE: &str = "Server display name";
const SERVER_RENAME_HELPER: &str = "Shown instead of the server address. Leave blank to reset.";
const RENAME_MODAL_MAX_WIDTH: f32 = 420.0;
const RENAME_MODAL_TOP_OFFSET: f32 = 128.0;
const FIELD_MIN_HEIGHT: f32 = 34.0;

/// Target server metadata for the server display-name variant of [`RenameSessionState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenameServerTarget {
    pub(crate) url: String,
    pub(crate) connection_id: Option<String>,
    pub(crate) profile: String,
    pub(crate) default_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RenameKind {
    Session,
    Server(RenameServerTarget),
    Project(crate::create_project_dialog::CreateProject),
    Share(crate::share_project::ShareProject),
}

/// Active inline rename modal state held by [`WingsWorkspace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameSessionState {
    pub session_id: String,
    pub original_title: String,
    pub error: Option<String>,
    pub(crate) kind: RenameKind,
    /// Agent the chat belongs to when it is not the one in front.
    pub(crate) owner: Option<String>,
}

impl RenameSessionState {
    /// Creates a new open rename modal state for `session_id`.
    pub fn new(session_id: String, original_title: String) -> Self {
        Self {
            session_id,
            original_title,
            error: None,
            kind: RenameKind::Session,
            owner: None,
        }
    }

    /// Creates a new open rename modal state targeting a server display name.
    pub(crate) fn new_server(target: RenameServerTarget, current_label: String) -> Self {
        Self {
            session_id: String::new(),
            original_title: current_label,
            error: None,
            kind: RenameKind::Server(target),
            owner: None,
        }
    }

    pub(crate) const fn is_server(&self) -> bool {
        matches!(self.kind, RenameKind::Server(_))
    }

    pub(crate) const fn server_target(&self) -> Option<&RenameServerTarget> {
        match &self.kind {
            RenameKind::Server(target) => Some(target),
            RenameKind::Session | RenameKind::Project(_) | RenameKind::Share(_) => None,
        }
    }
}

/// Strips control, bidi, and zero-width characters and collapses whitespace to single spaces.
pub(crate) fn normalize_single_line_text(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .filter_map(|c| match c {
            '\r' | '\n' | '\t' => Some(' '),
            '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Validates and normalizes a proposed session title (`1..=MAX_SESSION_TITLE_CHARS`).
pub fn validate_session_title(raw: &str) -> Result<String, &'static str> {
    let normalized = normalize_single_line_text(raw);
    if normalized.is_empty() {
        return Err(EMPTY_TITLE_ERR);
    }
    if normalized.chars().count() > MAX_SESSION_TITLE_CHARS {
        return Err(TOO_LONG_TITLE_ERR);
    }
    Ok(normalized)
}

fn rename_cancel_button(theme: &Theme) -> Stateful<Div> {
    // `28e866ada7` `portal-controls.css:164-177` restyles dialog-footer ghost
    // buttons (including Rename chat) as bordered secondary controls.
    button(
        "portal-rename-modal-cancel",
        strings::COMMON_CANCEL,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-rename-modal-cancel".to_owned())
}

fn rename_modal_card(
    state: &RenameSessionState,
    input: &Entity<ComposerInput>,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let weak_close = cx.entity().downgrade();
    let weak_cancel = cx.entity().downgrade();
    let weak_save = cx.entity().downgrade();
    let input_for_click = input.clone();

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::Pencil, 15.0, theme.text_secondary()))
                .child(
                    div()
                        .debug_selector(|| "portal-rename-modal-title".to_owned())
                        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                        .font_weight(Theme::weight_semibold())
                        .text_color(theme.text_primary())
                        .child(if state.is_server() {
                            SERVER_RENAME_TITLE
                        } else {
                            strings::SIDEBAR_ROW_RENAME_TITLE
                        }),
                ),
        )
        .child(
            // `28e866ada7` `session-actions-menu.tsx:1075` keeps `DialogContent`'s
            // default corner close button (`dialog.tsx:97`, `showCloseButton = true`).
            icon_button("portal-rename-modal-close", Icon::Close, 14.0, 24.0, theme)
                .debug_selector(|| "portal-rename-modal-close".to_owned())
                .on_click(move |_, window, cx| {
                    let _ = weak_close.update(cx, |this, cx| {
                        this.cancel_rename_session(Some(window), cx);
                    });
                }),
        );

    let field = div()
        .debug_selector(|| "portal-rename-modal-field".to_owned())
        .w_full()
        .min_w_0()
        .min_h(px(FIELD_MIN_HEIGHT))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .cursor_text()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(if state.error.is_some() {
            theme.border_danger()
        } else {
            theme.border_field()
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&input_for_click.read(cx).focus_handle(cx), cx);
            cx.stop_propagation();
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .child(input.clone().into_any_element()),
        );

    let mut card = div()
        .id("portal-rename-modal")
        .debug_selector(|| "portal-rename-modal".to_owned())
        .w_full()
        .max_w(px(RENAME_MODAL_MAX_WIDTH))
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(header)
        .child(field);

    if state.is_server() {
        card = card.child(
            div()
                .debug_selector(|| "portal-rename-modal-helper".to_owned())
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .text_color(theme.text_tertiary())
                .child(SERVER_RENAME_HELPER),
        );
    }

    if let Some(err) = state.error.as_deref() {
        card = card.child(
            div()
                .debug_selector(|| "portal-rename-modal-error".to_owned())
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.badge_error_fill())
                .border_1()
                .border_color(theme.border_danger())
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.badge_error_ink())
                .child(SharedString::from(err.to_owned())),
        );
    }

    let mut save_btn = button(
        "portal-rename-modal-save",
        strings::COMMON_SAVE,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-rename-modal-save".to_owned());
    let save_disabled = matches!(
        state.error.as_deref(),
        Some(EMPTY_TITLE_ERR | TOO_LONG_TITLE_ERR | crate::server_label::TOO_LONG_SERVER_LABEL_ERR)
    );
    if save_disabled {
        save_btn = save_btn.opacity(theme.opacity_disabled()).cursor_default();
    } else {
        save_btn = save_btn.on_click(move |_, _, cx| {
            let _ = weak_save.update(cx, |this, cx| {
                this.confirm_rename_session(cx);
            });
        });
    }

    let actions = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(rename_cancel_button(theme).on_click(move |_, window, cx| {
            let _ = weak_cancel.update(cx, |this, cx| {
                this.cancel_rename_session(Some(window), cx);
            });
        }))
        .child(save_btn);

    card.child(actions)
}

/// Renders the transparent click-away backdrop and centered rename card as
/// deferred z-order layers.
pub(crate) fn render_rename_modal(
    ws: &WingsWorkspace,
    state: &RenameSessionState,
    input: &Entity<ComposerInput>,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let weak_bg = cx.entity().downgrade();
    let backdrop = z_order::deferred_layer(
        div()
            .id("portal-rename-modal-backdrop")
            .debug_selector(|| "portal-rename-modal-backdrop".to_owned())
            .absolute()
            .inset_0()
            .bg(theme.transparent())
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                let _ = weak_bg.update(cx, |this, cx| {
                    this.cancel_rename_session(Some(window), cx);
                });
            }),
        z_order::MODAL_BACKDROP,
    );

    let modal = z_order::deferred_layer(
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(RENAME_MODAL_TOP_OFFSET))
            .px(px(16.0))
            .child(match &state.kind {
                RenameKind::Project(form) => {
                    crate::create_project_dialog::card(ws, form, input, theme, cx)
                }
                RenameKind::Share(share) => crate::share_project::card(share, theme, cx),
                _ => rename_modal_card(state, input, theme, cx),
            }),
        z_order::MODAL_CONTENT,
    );

    vec![backdrop, modal]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_session_title_strips_controls_and_collapses_whitespace() {
        crate::install_test_guards();
        assert_eq!(
            validate_session_title("Hello\n\tWorld\x07"),
            Ok("Hello World".to_owned())
        );
        assert_eq!(
            validate_session_title("  Foo\r\n   Bar  "),
            Ok("Foo Bar".to_owned())
        );
        assert_eq!(
            validate_session_title("\r\n\t\x00\x07\u{0085}"),
            Err("Title cannot be empty.")
        );
        let exact = "é".repeat(MAX_SESSION_TITLE_CHARS);
        assert_eq!(
            validate_session_title(&format!("  {exact}\n\x07 ")),
            Ok(exact)
        );
        assert_eq!(
            validate_session_title(&"x".repeat(MAX_SESSION_TITLE_CHARS + 1)),
            Err("Title must be 200 characters or fewer.")
        );
    }

    #[test]
    fn validate_session_title_maps_tabs_and_strips_bidi_and_zero_width() {
        crate::install_test_guards();
        assert_eq!(validate_session_title("a\tb"), Ok("a b".to_owned()));
        assert_eq!(
            validate_session_title("hi\u{202E}there\u{FEFF}"),
            Ok("hithere".to_owned())
        );
        assert_eq!(
            validate_session_title("\u{061C}\u{200B}ok\u{200F}\u{202A}\u{2066}!\u{2069}"),
            Ok("ok!".to_owned())
        );
        assert_eq!(
            validate_session_title("\u{200B}\u{202E}\u{FEFF}\u{061C}\u{2066}"),
            Err("Title cannot be empty.")
        );
    }

    #[gpui::test]
    fn rename_modal_focuses_ignores_card_click_blocks_blank_and_cancels_backdrop(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace, workspace::ConnectionMode};
        use gpui::{Focusable, Modifiers, Point, VisualTestContext};
        crate::install_test_guards();
        let (mut base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let s1 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| ws.begin_rename_session(&s1, w, cx))
            .expect("open rename modal");
        vcx.run_until_parked();

        win.update(&mut vcx, |ws, w, cx| {
            let input = ws.rename_input.read(cx);
            assert!(input.focus_handle(cx).is_focused(w));
            assert_eq!(input.text(), "New chat");
            assert_eq!(input.selected_range(), 0.."New chat".len());
            assert!(ws.token_input.read(cx).is_masked());
        })
        .expect("check focus");

        let card = vcx
            .debug_bounds("portal-rename-modal")
            .expect("card bounds");
        vcx.simulate_click(
            Point::new(card.origin.x + px(12.0), card.origin.y + px(12.0)),
            Modifiers::none(),
        );
        assert!(win.read_with(&vcx, |ws, _| ws.rename.is_some()).unwrap());

        win.update(&mut vcx, |ws, _, cx| {
            ws.rename_input.update(cx, |i, cx| i.set_text("   ", cx));
        })
        .expect("set blank");
        let save = vcx
            .debug_bounds("portal-rename-modal-save")
            .expect("save button");
        vcx.simulate_click(save.center(), Modifiers::none());
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws
                .rename
                .as_ref()
                .is_some_and(|r| r.error.is_some())
                && ws.workspace.sessions[&sid].title == "New chat")
                .unwrap()
        );
        // Save stays disabled while the validation error is shown.
        vcx.simulate_click(save.center(), Modifiers::none());
        assert!(win.read_with(&vcx, |ws, _| ws.rename.is_some()).unwrap());

        // Backdrop click cancels without modifying and restores root focus.
        vcx.simulate_click(Point::new(px(4.0), px(4.0)), Modifiers::none());
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, w, _| {
            assert!(ws.rename.is_none());
            assert!(ws.focus.is_focused(w));
            assert_eq!(ws.workspace.sessions[&sid].title, "New chat");
        })
        .expect("check cancel");

        // Valid name saves cleanly via Save button.
        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_rename_session(&s2, w, cx);
            ws.rename_input
                .update(cx, |i, cx| i.set_text("Sprint 42", cx));
            cx.notify();
        })
        .expect("reopen rename");
        vcx.run_until_parked();
        let save2 = vcx
            .debug_bounds("portal-rename-modal-save")
            .expect("save button");
        vcx.simulate_click(save2.center(), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.rename.is_none()
                && ws.workspace.sessions[&sid].title == "Sprint 42")
                .unwrap()
        );
    }

    #[gpui::test]
    fn rename_modal_typography_field_focus_and_keyboard_editing(cx: &mut gpui::TestAppContext) {
        use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace, workspace::ConnectionMode};
        use gpui::{Modifiers, Point, VisualTestContext};
        crate::install_test_guards();
        let (mut base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let s1 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_rename_session(&s1, w, cx);
            let st = ws.rename.as_ref().expect("open");
            let mut card = rename_modal_card(st, &ws.rename_input, &ws.theme, cx);
            assert_eq!(
                card.style().text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(card.style().text.font_weight, Some(Theme::weight_regular()));
            // Move focus to root to verify clicking the field wrapper restores input focus.
            w.focus(&ws.focus, cx);
            assert!(!ws.rename_input.read(cx).focus_handle(cx).is_focused(w));
        })
        .expect("check card typography");
        vcx.run_until_parked();

        // Clicking title text stays open (stop-propagation).
        let title = vcx
            .debug_bounds("portal-rename-modal-title")
            .expect("title bounds");
        vcx.simulate_click(title.center(), Modifiers::none());
        assert!(win.read_with(&vcx, |ws, _| ws.rename.is_some()).unwrap());

        // Clicking field left padding focuses rename_input so the caret paints.
        let field = vcx
            .debug_bounds("portal-rename-modal-field")
            .expect("field bounds");
        vcx.simulate_click(
            Point::new(field.origin.x + px(3.0), field.center().y),
            Modifiers::none(),
        );
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, w, cx| {
            assert!(ws.rename_input.read(cx).focus_handle(cx).is_focused(w));
        })
        .expect("field padding focuses input");

        // Collapse selection to end, then Cmd/Ctrl+A selects all and Backspace clears to caret 0.
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, cx| {
            let input = ws.rename_input.read(cx);
            assert!(input.selected_range().is_empty());
            assert_eq!(input.cursor_offset(), "New chat".len());
        })
        .expect("caret at end");

        vcx.simulate_keystrokes("secondary-a");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, cx| {
            assert_eq!(
                ws.rename_input.read(cx).selected_range(),
                0.."New chat".len()
            );
        })
        .expect("select all");

        vcx.simulate_keystrokes("backspace");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, cx| {
            let input = ws.rename_input.read(cx);
            assert_eq!(input.text(), "");
            assert_eq!(input.cursor_offset(), 0);
            assert!(input.selected_range().is_empty());
        })
        .expect("cleared with caret at 0");

        // Enter on blank shows validation error without closing; Escape cancels and restores focus.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws
                .rename
                .as_ref()
                .and_then(|r| r.error.as_deref())
                == Some(EMPTY_TITLE_ERR))
                .unwrap()
        );
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, w, _| {
            assert!(ws.rename.is_none());
            assert!(ws.focus.is_focused(w));
        })
        .expect("escape closes and restores focus");

        // Reopen, edit text, and Enter submits.
        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_rename_session(&s2, w, cx);
            ws.rename_input
                .update(cx, |i, cx| i.set_text("  Beta  ", cx));
        })
        .expect("reopen with padded text");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.rename.is_none()
                && ws.workspace.sessions[&sid].title == "Beta")
                .unwrap()
        );
    }

    #[gpui::test]
    fn rename_modal_secondary_cancel_and_keeps_close_button(cx: &mut gpui::TestAppContext) {
        use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace, workspace::ConnectionMode};
        use gpui::{Modifiers, VisualTestContext};
        crate::install_test_guards();
        assert_eq!(strings::SIDEBAR_ROW_RENAME_TITLE, "Rename chat");
        for theme in [Theme::dark(), Theme::light()] {
            let mut cancel = rename_cancel_button(&theme);
            assert_eq!(cancel.style().background, Some(theme.control().into()));
            assert_eq!(cancel.style().border_color, Some(theme.border_control()));
            assert_eq!(cancel.style().border_widths.top, Some(px(1.0).into()));
            assert_eq!(cancel.style().text.color, Some(theme.text_primary()));
        }

        let (mut base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let s1 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| ws.begin_rename_session(&s1, w, cx))
            .expect("open rename modal");
        vcx.run_until_parked();
        let close = vcx
            .debug_bounds("portal-rename-modal-close")
            .expect("corner close button stays present");
        vcx.simulate_click(close.center(), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.rename.is_none()
                && ws.workspace.sessions[&sid].title == "New chat")
                .unwrap()
        );

        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| ws.begin_rename_session(&s2, w, cx))
            .expect("reopen rename modal");
        vcx.run_until_parked();
        let cancel = vcx
            .debug_bounds("portal-rename-modal-cancel")
            .expect("cancel button");
        vcx.simulate_click(cancel.center(), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.rename.is_none()
                && ws.workspace.sessions[&sid].title == "New chat")
                .unwrap()
        );
    }

    #[gpui::test]
    fn rename_dialog_input_uses_primary_selection_only_when_focused(cx: &mut gpui::TestAppContext) {
        use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace, workspace::ConnectionMode};
        use gpui::{AppContext, VisualTestContext};
        crate::install_test_guards();
        let (mut base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let any = win.into();
        let mut vcx = VisualTestContext::from_window(any, cx);
        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.begin_rename_session(&sid, w, cx);
        })
        .expect("open rename modal");
        vcx.run_until_parked();
        let want_bg = win
            .read_with(&vcx, |ws, _| ws.theme.input_selection().0)
            .unwrap();
        let has_primary = |vcx: &mut VisualTestContext| {
            let (quads, scale) = vcx
                .update_window(any, |_, w, cx| {
                    w.refresh();
                    w.draw(cx).clear(cx);
                    (w.painted_quads(), w.scale_factor())
                })
                .unwrap();
            let field_bounds = vcx
                .debug_bounds("portal-rename-modal-field")
                .expect("rename field bounds")
                .scale(scale);
            quads
                .into_iter()
                .any(|q| q.background == want_bg.into() && field_bounds.intersects(&q.bounds))
        };
        assert!(
            has_primary(&mut vcx),
            "focused rename input must paint input_selection bg"
        );
        vcx.update_window(any, |_, w, cx| w.blur(cx)).unwrap();
        vcx.run_until_parked();
        assert!(
            !has_primary(&mut vcx),
            "blurred rename input must hide selection bg"
        );
    }
}
