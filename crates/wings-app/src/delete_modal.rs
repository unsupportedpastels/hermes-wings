//! Deferred confirmation modal for deleting a chat session.

use gpui::{
    Context, Deferred, Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::ButtonVariant::{DangerSolid, Secondary};
use wings_ui::controls::{ButtonSize::Sm, button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::live_rest::SessionMutationError as E;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

const MODAL_MAX_WIDTH: f32 = 420.0;
const MODAL_TOP_OFFSET: f32 = 128.0;
const CONFLICT_MSG: &str = "This chat changed on the server or is pinned.";
const DELETE_MODAL_TITLE: &str = strings::SIDEBAR_ROW_DELETE_TITLE;

/// Active delete confirmation modal state held by [`WingsWorkspace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteSessionState {
    pub session_id: String,
    pub title: String,
    pub profile: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

impl DeleteSessionState {
    /// Creates a new open delete confirmation state for `session_id`.
    pub fn new(session_id: String, title: String) -> Self {
        Self {
            session_id,
            title,
            profile: None,
            busy: false,
            error: None,
        }
    }

    /// Creates a new open delete confirmation state pinned to `profile`.
    pub fn with_profile(session_id: String, title: String, profile: String) -> Self {
        Self {
            profile: Some(profile),
            ..Self::new(session_id, title)
        }
    }

    /// Returns the pinned profile, falling back to `active` when unspecified.
    pub(crate) fn resolved_profile<'a>(&'a self, active: &'a str) -> &'a str {
        self.profile.as_deref().unwrap_or(active)
    }

    /// Returns the confirmation prompt line referencing the session title.
    pub fn prompt_text(&self) -> String {
        match self.title.trim() {
            "" => "Delete this chat? This cannot be undone.".to_owned(),
            t => format!("Delete \u{201c}{t}\u{201d}? This cannot be undone."),
        }
    }
}

fn delete_confirm_button(busy: bool, theme: &Theme) -> Stateful<Div> {
    let lbl = if busy {
        strings::SIDEBAR_ROW_DELETING
    } else {
        strings::COMMON_DELETE
    };
    button("portal-delete-modal-confirm", lbl, DangerSolid, Sm, theme)
        .debug_selector(|| "portal-delete-modal-confirm".to_owned())
}

fn delete_cancel_button(theme: &Theme) -> Stateful<Div> {
    // `28e866ada7` `confirm-dialog.tsx:194` uses `variant={portal ? 'secondary' : 'ghost'}`.
    button(
        "portal-delete-modal-cancel",
        strings::COMMON_CANCEL,
        Secondary,
        Sm,
        theme,
    )
    .debug_selector(|| "portal-delete-modal-cancel".to_owned())
}

fn delete_modal_card(
    state: &DeleteSessionState,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let e = cx.entity();
    let (w_no, w_ok) = (e.downgrade(), e.downgrade());
    let heading = div()
        .debug_selector(|| "portal-delete-modal-title".to_owned())
        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(DELETE_MODAL_TITLE);
    // `28e866ada7` `confirm-dialog.tsx:41-44, 169` omits the corner close button in Portal.
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(Icon::Trash, 15.0, theme.text_danger()))
        .child(heading);

    let body = div()
        .debug_selector(|| "portal-delete-modal-body".to_owned())
        .w_full()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_secondary())
        .child(SharedString::from(state.prompt_text()));

    let mut card = div()
        .id("portal-delete-modal")
        .debug_selector(|| "portal-delete-modal".to_owned())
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
        .child(body);

    if let Some(err) = state.error.as_deref() {
        let banner = div()
            .debug_selector(|| "portal-delete-modal-error".to_owned())
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.badge_error_fill())
            .border_1()
            .border_color(theme.border_danger())
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .text_color(theme.badge_error_ink())
            .child(SharedString::from(err.to_owned()));
        card = card.child(banner);
    }

    let mut no_btn = delete_cancel_button(theme);
    let mut ok_btn = delete_confirm_button(state.busy, theme);
    if state.busy {
        no_btn = no_btn.opacity(theme.opacity_disabled()).cursor_default();
        ok_btn = ok_btn.opacity(theme.opacity_disabled()).cursor_default();
    } else {
        no_btn = no_btn.on_click(move |_, w, cx| {
            let _ = w_no.update(cx, |ws, cx| ws.cancel_delete_session(Some(w), cx));
        });
        ok_btn = ok_btn.on_click(move |_, w, cx| {
            let _ = w_ok.update(cx, |ws, cx| ws.confirm_delete_session(Some(w), cx));
        });
    }
    let actions = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(no_btn)
        .child(ok_btn);
    card.child(actions)
}

/// Renders the transparent click-away backdrop and centered delete-confirmation
/// card as deferred z-order layers.
pub(crate) fn render_delete_modal(
    state: &DeleteSessionState,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let w_bg = cx.entity().downgrade();
    let bg = div()
        .id("portal-delete-modal-backdrop")
        .debug_selector(|| "portal-delete-modal-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.transparent())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            cx.stop_propagation();
            let _ = w_bg.update(cx, |ws, cx| ws.cancel_delete_session(Some(w), cx));
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(MODAL_TOP_OFFSET))
        .px(px(16.0))
        .child(delete_modal_card(state, theme, cx));
    vec![
        deferred_layer(bg, MODAL_BACKDROP),
        deferred_layer(sheet, MODAL_CONTENT),
    ]
}

/// Returns `true` when `state` is an in-flight delete for `session_id`.
pub fn matches_busy(state: &Option<DeleteSessionState>, session_id: &str) -> bool {
    matches!(state, Some(d) if d.session_id == session_id && d.busy)
}

/// Applies a completed live delete unless `generation` is stale.
///
/// On server conflict or failure, keeps the matching open modal visible with
/// `busy = false` and a sanitized inline error so the failure is never hidden,
/// while still surfacing a warning toast.
pub(crate) fn finish_live_delete(
    ws: &mut WingsWorkspace,
    generation: u64,
    profile: &str,
    sid: &str,
    outcome: Option<Result<(), E>>,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.live.connection_generation != generation || !ws.is_live_mode() {
        return;
    }
    let warn = ToastTone::Warning;
    let is_active = matches_busy(&ws.delete, sid)
        && ws.delete.as_ref().is_some_and(|d| {
            d.profile
                .as_deref()
                .is_none_or(|p| norm_profile(p) == norm_profile(profile))
        });
    let (title, body, tone) = match outcome {
        Some(Ok(())) => {
            if is_active {
                ws.delete = None;
                crate::menu_gate::restore_dialog_opener(ws, None, cx);
            }
            ws.apply_live_session_delete(profile, sid, cx);
            ws.remove_archive_undo_session(profile, sid, cx);
            ("Deleted chat", None, ToastTone::Success)
        }
        Some(Err(E::Conflict)) => {
            if is_active && let Some(state) = ws.delete.as_mut() {
                state.busy = false;
                state.error = Some(CONFLICT_MSG.to_owned());
            }
            ("Delete conflict", Some(CONFLICT_MSG.into()), warn)
        }
        Some(Err(E::Failed(e))) => {
            let tok = ws.active_card_token(cx);
            let secret = ws.secondary.active_secret();
            let clean =
                crate::runtime::sanitize_error_message(&e, &[tok.as_str(), secret.as_str()]);
            let msg = if clean.is_empty() {
                "Could not delete this chat.".to_owned()
            } else {
                use wings_protocol::core::plain_reason::{Asked, apply};
                apply(Asked::Change, &clean)
            };
            if is_active && let Some(state) = ws.delete.as_mut() {
                state.busy = false;
                state.error = Some(msg.clone());
            }
            ("Delete failed", Some(msg), warn)
        }
        None => {
            if is_active {
                ws.delete = None;
                crate::menu_gate::restore_dialog_opener(ws, None, cx);
            }
            ("Delete failed", Some("Request cancelled.".into()), warn)
        }
    };
    ws.push_toast(title, body, tone);
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace, workspace::ConnectionMode};
    use gpui::AppContext;

    #[gpui::test]
    fn delete_guard_blocks_stale_gen_and_foreign_modal(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let (mut base, opts) = (LoadedWorkspace::empty(None), RuntimeOptions::default());
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let v = cx.new(|cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
        v.update(cx, |ws, cx| {
            let mut st = DeleteSessionState::new(sid.clone(), "A".into());
            assert!(!matches_busy(&None, &sid) && !matches_busy(&Some(st.clone()), &sid));
            st.busy = true;
            assert!(matches_busy(&Some(st.clone()), &sid) && !matches_busy(&Some(st.clone()), "b"));
            (ws.delete, ws.live.connection_generation) = (Some(st), 2);
            ws.live.last_projection_key = Some(9);
            let has = |w: &WingsWorkspace| w.workspace.sessions.contains_key(&sid);
            finish_live_delete(ws, 1, "default", &sid, Some(Ok(())), cx);
            assert!(ws.delete.is_some() && has(ws) && ws.live.last_projection_key == Some(9));
            ws.delete = Some(DeleteSessionState::new("b".into(), "B".into()));
            finish_live_delete(ws, 2, "default", &sid, Some(Ok(())), cx);
            assert_eq!(ws.delete.as_ref().map(|d| d.session_id.as_str()), Some("b"));
            assert!(!ws.pending_focus_root && !has(ws) && ws.live.last_projection_key.is_none());
            ws.delete.as_mut().expect("modal").busy = true;
            ws.connection_mode = ConnectionMode::Fixture;
            finish_live_delete(ws, 2, "default", "b", Some(Ok(())), cx);
            assert!(matches_busy(&ws.delete, "b"));
            ws.connection_mode = ConnectionMode::Connected;
            finish_live_delete(ws, 2, "default", "b", None, cx);
            assert!(ws.delete.is_none() && ws.pending_focus_root);
        });
    }

    #[gpui::test]
    fn finish_live_delete_shows_sanitized_error_without_closing(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let (mut base, opts) = (LoadedWorkspace::empty(None), RuntimeOptions::default());
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let sid = base.create_new_chat(None);
        let v = cx.new(|cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
        v.update(cx, |ws, cx| {
            ws.live.connection_generation = 4;
            let mut st = DeleteSessionState::new(sid.clone(), "Demo".into());
            st.busy = true;
            ws.delete = Some(st);
            finish_live_delete(ws, 4, "default", &sid, Some(Err(E::Conflict)), cx);
            let open = ws.delete.as_ref().expect("stays open on conflict");
            assert!(!open.busy && open.error.as_deref() == Some(CONFLICT_MSG));
            assert!(ws.workspace.sessions.contains_key(&sid));

            ws.token_input
                .update(cx, |i, cx| i.set_text("tok-del-bare-secret-42", cx));
            ws.delete.as_mut().expect("modal").busy = true;
            let raw =
                E::Failed("failed: Bearer top-secret-token-999 tok-del-bare-secret-42".into());
            finish_live_delete(ws, 4, "default", &sid, Some(Err(raw)), cx);
            let open = ws.delete.as_ref().expect("stays open on failure");
            let err = open.error.as_deref().expect("error banner set");
            assert!(
                !open.busy
                    && !err.contains("top-secret-token-999")
                    && !err.contains("tok-del-bare-secret-42")
                    && err.contains("[redacted]")
            );
            let toast = ws
                .shell
                .toasts
                .iter()
                .rev()
                .find(|t| t.title == "Delete failed")
                .expect("delete failed toast");
            assert!(
                !toast
                    .message
                    .as_deref()
                    .unwrap_or("")
                    .contains("tok-del-bare-secret-42")
            );

            ws.token_input.update(cx, |i, cx| i.clear(cx));
            ws.secondary
                .upstream()
                .set_connection(Some(wings_protocol::api::Connection {
                    url: "http://127.0.0.1:9".into(),
                    token: "tok-del-upstream-secret-77".into(),
                    ..Default::default()
                }));
            ws.delete.as_mut().expect("modal").busy = true;
            finish_live_delete(
                ws,
                4,
                "default",
                &sid,
                Some(Err(E::Failed(
                    "upstream rejected tok-del-upstream-secret-77".into(),
                ))),
                cx,
            );
            let err = ws
                .delete
                .as_ref()
                .and_then(|d| d.error.as_deref())
                .expect("error banner set");
            assert!(!err.contains("tok-del-upstream-secret-77") && err.contains("[redacted]"));
            let toast_msg = ws
                .shell
                .toasts
                .last()
                .and_then(|t| t.message.as_deref())
                .unwrap_or("");
            assert!(
                !toast_msg.contains("tok-del-upstream-secret-77")
                    && toast_msg.contains("[redacted]")
            );

            ws.delete.as_mut().expect("modal").busy = true;
            finish_live_delete(
                ws,
                4,
                "default",
                &sid,
                Some(Err(E::Failed("  ".into()))),
                cx,
            );
            assert_eq!(
                ws.delete.as_ref().and_then(|d| d.error.as_deref()),
                Some("Could not delete this chat.")
            );
        });
    }

    #[gpui::test]
    fn delete_modal_clicks_keep_card_open_cancel_backdrop_and_confirm(
        cx: &mut gpui::TestAppContext,
    ) {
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
        win.update(&mut vcx, |ws, w, cx| ws.begin_delete_session(&s1, w, cx))
            .expect("open delete modal");
        vcx.run_until_parked();

        let card = vcx
            .debug_bounds("portal-delete-modal")
            .expect("card bounds");
        vcx.simulate_click(
            Point::new(card.origin.x + px(12.0), card.origin.y + px(12.0)),
            Modifiers::none(),
        );
        assert!(win.read_with(&vcx, |ws, _| ws.delete.is_some()).unwrap());

        vcx.simulate_click(Point::new(px(4.0), px(4.0)), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_none()
                && ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );

        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_delete_session(&s2, w, cx);
            ws.delete.as_mut().expect("modal").busy = true;
            cx.notify();
        })
        .expect("reopen busy");
        vcx.run_until_parked();
        vcx.simulate_click(Point::new(px(4.0), px(4.0)), Modifiers::none());
        assert!(win.read_with(&vcx, |ws, _| ws.delete.is_some()).unwrap());

        win.update(&mut vcx, |ws, _, cx| {
            ws.delete.as_mut().expect("modal").busy = false;
            cx.notify();
        })
        .expect("clear busy");
        vcx.run_until_parked();
        let ok = vcx
            .debug_bounds("portal-delete-modal-confirm")
            .expect("confirm button");
        vcx.simulate_click(ok.center(), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_none()
                && !ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );
    }

    #[gpui::test]
    fn delete_modal_typography_danger_solid_body_click_and_keys(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, VisualTestContext};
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

        for theme in [Theme::dark(), Theme::light()] {
            let mut ok = delete_confirm_button(false, &theme);
            assert_eq!(ok.style().background, Some(theme.danger_solid().into()));
            assert_eq!(ok.style().text.color, Some(theme.text_on_danger()));
            assert_eq!(ok.style().text.font_weight, Some(Theme::weight_medium()));
        }

        let s1 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_delete_session(&s1, w, cx);
            let st = ws.delete.as_ref().expect("open");
            let mut card = delete_modal_card(st, &ws.theme, cx);
            assert_eq!(
                card.style().text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(card.style().text.font_weight, Some(Theme::weight_regular()));
        })
        .expect("check card typography");
        vcx.run_until_parked();

        // Clicking body text stays open (stop-propagation prevents backdrop cancel).
        let body = vcx
            .debug_bounds("portal-delete-modal-body")
            .expect("body bounds");
        vcx.simulate_click(body.center(), Modifiers::none());
        assert!(win.read_with(&vcx, |ws, _| ws.delete.is_some()).unwrap());

        // Escape cancels via keyboard without deleting.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_none()
                && ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );

        // Enter while busy does not close or delete; Enter when idle confirms.
        let s2 = sid.clone();
        win.update(&mut vcx, |ws, w, cx| {
            ws.begin_delete_session(&s2, w, cx);
            ws.delete.as_mut().expect("open").busy = true;
            cx.notify();
        })
        .expect("reopen busy");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_some()
                && ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );

        win.update(&mut vcx, |ws, _, cx| {
            ws.delete.as_mut().expect("open").busy = false;
            cx.notify();
        })
        .expect("clear busy");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_none()
                && !ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );
    }

    #[gpui::test]
    fn delete_modal_heading_secondary_cancel_and_no_close_button(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, VisualTestContext};
        crate::install_test_guards();
        assert_eq!(DELETE_MODAL_TITLE, strings::SIDEBAR_ROW_DELETE_TITLE);
        assert_eq!(DELETE_MODAL_TITLE, "Delete chat?");
        for theme in [Theme::dark(), Theme::light()] {
            let mut cancel = delete_cancel_button(&theme);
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
        win.update(&mut vcx, |ws, w, cx| ws.begin_delete_session(&s1, w, cx))
            .expect("open delete modal");
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("portal-delete-modal-title").is_some());
        assert!(vcx.debug_bounds("portal-delete-modal-close").is_none());
        let cancel = vcx
            .debug_bounds("portal-delete-modal-cancel")
            .expect("cancel button");
        vcx.simulate_click(cancel.center(), Modifiers::none());
        assert!(
            win.read_with(&vcx, |ws, _| ws.delete.is_none()
                && ws.workspace.sessions.contains_key(&sid))
                .unwrap()
        );
    }

    #[gpui::test]
    fn answer_clarify_clears_clarify_selections_and_preserves_others(
        cx: &mut gpui::TestAppContext,
    ) {
        use wings_transcript::model::{
            ClarifyCardModel, MessageRole, TranscriptAction, TranscriptMessage,
        };
        crate::install_test_guards();
        let (base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let v = cx.new(|cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
        v.update(cx, |ws, cx| {
            for (mid, cid) in [("m1", "c1"), ("m2", "c2"), ("m3", "c3")] {
                ws.workspace.transcript.messages.push(TranscriptMessage {
                    id: mid.into(),
                    role: MessageRole::Assistant,
                    clarify: Some(ClarifyCardModel {
                        id: cid.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                let sel = TranscriptAction::SelectClarify(cid.into(), format!("opt-{cid}"));
                ws.handle_transcript_action(sel, cx);
            }
            let orphan = TranscriptAction::SelectClarify("c4".into(), "opt-c4".into());
            ws.handle_transcript_action(orphan, cx);
            assert_eq!(ws.workspace.transcript.clarify_selections.len(), 4);

            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("c1".into(), "Use REST".into()),
                cx,
            );
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("c2".into(), String::new()),
                cx,
            );
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("c4".into(), "   ".into()),
                cx,
            );

            let sels = &ws.workspace.transcript.clarify_selections;
            assert!(!sels.contains_key("c1") && !sels.contains_key("c2"));
            assert!(!sels.contains_key("c4"));
            assert_eq!(sels.get("c3").map(String::as_str), Some("opt-c3"));
            let msgs = &ws.workspace.transcript.messages;
            assert!(msgs[0].clarify.is_none() && msgs[1].clarify.is_none());
            assert_eq!(msgs[2].clarify.as_ref().map(|c| c.id.as_str()), Some("c3"));
        });
    }

    #[gpui::test]
    fn fixture_confirm_delete_clears_matching_archive_undo_entry(cx: &mut gpui::TestAppContext) {
        use wings_shell::model::ShellAction;
        use wings_sidebar::model::SidebarAction;
        crate::install_test_guards();
        let (mut base, opts) = (
            LoadedWorkspace::empty(Some("fixture".into())),
            RuntimeOptions::default(),
        );
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let s_keep = base.create_new_chat(None);
        let s_del = base.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        win.update(cx, |ws, w, cx| {
            let prof = ws.workspace.active_profile.clone();
            ws.remove_archive_undo_session(&prof, &s_keep, cx);
            ws.remove_archive_undo_session(&prof, &s_del, cx);
            ws.handle_sidebar_action(SidebarAction::ArchiveSession(s_keep.clone()), w, cx);
            ws.handle_sidebar_action(SidebarAction::ArchiveSession(s_del.clone()), w, cx);
            assert!(!ws.workspace.sessions.contains_key(&s_keep));
            assert!(!ws.workspace.sessions.contains_key(&s_del));

            let mut st = DeleteSessionState::new(s_del.clone(), "Delete me".into());
            st.busy = true;
            ws.delete = Some(st);
            ws.confirm_delete_session(Some(w), cx);
            assert!(ws.delete.is_some());

            ws.delete.as_mut().expect("modal").busy = false;
            ws.confirm_delete_session(Some(w), cx);
            assert!(ws.delete.is_none());

            let undo = || ShellAction::RunCommand("cmd:undo-archive".into());
            let restored = |ws: &WingsWorkspace| {
                ws.shell
                    .toasts
                    .iter()
                    .filter(|t| t.title == strings::DESKTOP_RESTORED)
                    .count()
            };
            ws.handle_shell_action(undo(), w, cx);
            assert!(ws.workspace.sessions.contains_key(&s_keep));
            assert!(!ws.workspace.sessions.contains_key(&s_del));
            assert_eq!(restored(ws), 1);

            ws.handle_shell_action(undo(), w, cx);
            assert!(!ws.workspace.sessions.contains_key(&s_del));
            assert_eq!(restored(ws), 1);
        })
        .expect("verify fixture delete clears archive undo");
    }

    #[gpui::test]
    fn from_loaded_redacts_gateway_url_for_display_only(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let raw = "https://u:pw@gw.example.test:8443/api?token=q1#frag";
        let opts = RuntimeOptions {
            gateway_url: Some(raw.into()),
            ..Default::default()
        };
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let v = cx.new(|cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Disconnected,
                opts,
                cx,
            )
        });
        v.read_with(cx, |ws, _| {
            assert_eq!(
                ws.gateway_url.as_deref(),
                Some("https://gw.example.test:8443/api")
            );
            assert_eq!(ws.options.gateway_url.as_deref(), Some(raw));
        });
    }
}

#[cfg(test)]
#[path = "delete_modal_tests.rs"]
mod profile_tests;
