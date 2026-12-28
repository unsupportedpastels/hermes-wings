//! Host-side lifecycle wiring for the inline Clarify "Other" [`ComposerInput`] slot.

use gpui::{App, AppContext, Context, Div, Entity, Focusable, IntoElement, Subscription, Window};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_protocol::core::ClarifyQuestionItem;
use wings_transcript::clarify_slot::{
    ClarifyInputSlot, clarify_submit_answer, next_unanswered_single_qid,
    sync_single_other_selection,
};
use wings_transcript::model::{ClarifyCardModel, TranscriptAction};
use wings_ui::Theme;

use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type C<'a> = Context<'a, Ws>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClarifyContext {
    conn_gen: u64,
    profile: String,
    session_id: Option<String>,
    tab_id: Option<String>,
    nav_native: bool,
}

impl ClarifyContext {
    fn capture(ws: &Ws) -> Self {
        Self {
            conn_gen: ws.live.connection_generation,
            profile: ws.workspace.active_profile.clone(),
            session_id: ws.workspace.active_session_id.clone(),
            tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
            nav_native: ws.shell.active_nav.is_native(),
        }
    }
}

/// Active target and focus bookkeeping for [`WingsWorkspace::clarify_input`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClarifySlotState {
    pub(crate) target: Option<(String, String)>,
    pub(crate) cursor: Option<(String, usize, usize)>,
    context: Option<ClarifyContext>,
    pending_focus: bool,
}

/// Lightweight token captured before dispatching a [`TranscriptAction`] so post-dispatch
/// cleanup stays outside the `AnswerClarify` match arm.
pub(crate) enum TrackedClarifyAction {
    None,
    Answered(String),
    Selected(String),
}

pub(crate) fn init(cx: &mut C<'_>) -> (Entity<ComposerInput>, Subscription) {
    let input = cx.new(|cx| ComposerInput::new("", false, cx));
    let sub = cx.subscribe(&input, |this, _, event, cx| {
        handle_event(this, event, cx);
    });
    (input, sub)
}

fn find_card<'a>(ws: &'a Ws, card_id: &str) -> Option<&'a ClarifyCardModel> {
    ws.workspace
        .transcript
        .messages
        .iter()
        .filter_map(|m| m.clarify.as_ref())
        .find(|c| c.id == card_id)
}

fn find_question<'a>(
    ws: &'a Ws,
    card_id: &str,
    qid: &str,
) -> Option<(&'a ClarifyCardModel, &'a ClarifyQuestionItem)> {
    let card = find_card(ws, card_id)?;
    let q = card.questions.iter().find(|q| q.qid == qid)?;
    Some((card, q))
}

pub(crate) fn deactivate(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    if ws.clarify_slot.target.take().is_none() {
        return;
    }
    ws.clarify_slot.context = None;
    ws.clarify_slot.pending_focus = false;
    ws.restore_root_focus(window, cx);
    cx.notify();
}

/// Activates and focuses the inline clarify input for `(card_id, qid)` when that card is
/// mounted in the active transcript.
pub(crate) fn focus(
    ws: &mut Ws,
    card_id: String,
    qid: String,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    let Some((card, q)) = find_question(ws, &card_id, &qid) else {
        return;
    };
    let (open_ended, multi, batch) = (
        q.choices.is_empty(),
        q.multi_select,
        card.questions.len() > 1,
    );
    let same = ws
        .clarify_slot
        .target
        .as_ref()
        .is_some_and(|(c, cur)| c == &card_id && cur == &qid);
    if !same {
        let placeholder = if open_ended {
            strings::ASSISTANT_CLARIFY_PLACEHOLDER
        } else {
            strings::ASSISTANT_CLARIFY_OTHER
        };
        let existing = ws
            .workspace
            .transcript
            .clarify_drafts
            .get(&(card_id.clone(), qid.clone()))
            .cloned()
            .unwrap_or_default();
        // pending.tsx:287-296,355-358: focusing single-select Other clears any prior preset
        // pick even when the draft is empty or whitespace-only.
        if !multi {
            sync_single_other_selection(
                &mut ws.workspace.transcript,
                &card_id,
                &qid,
                &existing,
                batch,
            );
        }
        ws.clarify_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, cx);
            input.set_text(existing, cx);
        });
        ws.clarify_slot.target = Some((card_id, qid));
        ws.clarify_slot.context = Some(ClarifyContext::capture(ws));
    }
    ws.pending_focus_root = false;
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    if let Some(win) = window {
        ws.clarify_slot.pending_focus = false;
        let handle = ws.clarify_input.read(cx).focus_handle(cx);
        win.focus(&handle, cx);
    } else {
        ws.clarify_slot.pending_focus = true;
    }
    cx.notify();
}

pub(crate) fn apply_draft_change(ws: &mut Ws, card_id: &str, qid: &str, text: &str) {
    let Some((card, q)) = find_question(ws, card_id, qid) else {
        return;
    };
    let (multi, batch) = (q.multi_select, card.questions.len() > 1);
    let key = (card_id.to_owned(), qid.to_owned());
    if text.is_empty() {
        ws.workspace.transcript.clarify_drafts.remove(&key);
    } else {
        ws.workspace
            .transcript
            .clarify_drafts
            .insert(key, text.to_owned());
    }
    if !multi {
        sync_single_other_selection(&mut ws.workspace.transcript, card_id, qid, text, batch);
    }
}

fn handle_event(ws: &mut Ws, event: &ComposerInputEvent, cx: &mut C<'_>) {
    match event {
        ComposerInputEvent::Changed(text) => {
            let Some((card_id, qid)) = ws.clarify_slot.target.clone() else {
                return;
            };
            apply_draft_change(ws, &card_id, &qid, text);
            cx.notify();
        }
        ComposerInputEvent::Submit(text) => {
            let Some((card_id, qid)) = ws.clarify_slot.target.clone() else {
                return;
            };
            if text.trim().is_empty() {
                return;
            }
            apply_draft_change(ws, &card_id, &qid, text);
            let Some(model) = find_card(ws, &card_id).cloned() else {
                clear(ws, None, cx);
                return;
            };
            let selected = ws
                .workspace
                .transcript
                .clarify_selections
                .get(&card_id)
                .map(String::as_str);
            let drafts = &ws.workspace.transcript.clarify_drafts;
            if let Some(next_qid) = next_unanswered_single_qid(&model, selected, drafts, &qid) {
                let open_ended = model
                    .questions
                    .iter()
                    .find(|q| q.qid == next_qid)
                    .is_some_and(|q| q.choices.is_empty());
                if open_ended {
                    focus(ws, card_id, next_qid.to_owned(), None, cx);
                } else {
                    deactivate(ws, None, cx);
                }
                return;
            }
            if let Some(answer) = clarify_submit_answer(&model, selected, drafts) {
                deactivate(ws, None, cx);
                ws.handle_transcript_action(TranscriptAction::AnswerClarify(card_id, answer), cx);
            }
        }
        ComposerInputEvent::Escape => deactivate(ws, None, cx),
        ComposerInputEvent::FocusChanged(false) => {
            if ws.clarify_slot.target.is_some() && !ws.clarify_slot.pending_focus {
                ws.clarify_slot.target = None;
                ws.clarify_slot.context = None;
                cx.notify();
            }
        }
        ComposerInputEvent::FocusChanged(true) => {}
        ComposerInputEvent::Queue(text) => crate::clarify_keys::submit_from_input(ws, text, cx),
        ComposerInputEvent::AcceptSuggestion
        | ComposerInputEvent::DismissSuggestion
        | ComposerInputEvent::OpenLink(..)
        | ComposerInputEvent::OpenSession(_) => {}
    }
}

/// Clears any active clarify slot and empties the shared input buffer without stealing
/// focus from another newly focused input.
pub(crate) fn clear(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    crate::workspace_actions::session_actions::image_lightbox::clear_if_stale(ws);
    let was_active = ws.clarify_slot.target.take().is_some();
    ws.clarify_slot.context = None;
    ws.clarify_slot.pending_focus = false;
    if !was_active {
        return;
    }
    let input_focused = window
        .as_deref()
        .is_some_and(|w| ws.clarify_input.read(cx).focus_handle(cx).is_focused(w));
    ws.clarify_input.update(cx, |input, cx| input.clear(cx));
    if input_focused {
        ws.restore_root_focus(window, cx);
    }
    cx.notify();
}

/// Clears the active slot when the active tab, session, profile, navigation destination,
/// connection generation, or mounted clarify question no longer matches.
pub(crate) fn clear_if_stale(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    crate::workspace_mutations::agent_order_glue::sync_agent_order(ws);
    crate::workspace::workspace_scroll::window_glue::sync_for_render(ws, cx);
    crate::workspace_actions::session_actions::image_lightbox::clear_if_stale(ws);
    let Some((cid, qid)) = ws.clarify_slot.target.as_ref() else {
        return;
    };
    let ctx_ok = ws
        .clarify_slot
        .context
        .as_ref()
        .is_some_and(|ctx| *ctx == ClarifyContext::capture(ws));
    if !ctx_ok || find_question(ws, cid, qid).is_none() {
        clear(ws, window, cx);
    }
}

/// Reconciles the slot on render and flushes any deferred focus grant.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    clear_if_stale(ws, Some(window), cx);
    crate::approval_glue::sync_for_render(ws, window, cx);
    if ws.clarify_slot.pending_focus && ws.clarify_slot.target.is_some() {
        ws.clarify_slot.pending_focus = false;
        ws.pending_focus_root = false;
        let handle = ws.clarify_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }
}

pub(crate) fn track_transcript_action(action: &TranscriptAction) -> TrackedClarifyAction {
    match action {
        TranscriptAction::AnswerClarify(id, _) => TrackedClarifyAction::Answered(id.clone()),
        TranscriptAction::SelectClarify(id, _) => TrackedClarifyAction::Selected(id.clone()),
        _ => TrackedClarifyAction::None,
    }
}

pub(crate) fn finish_transcript_action(ws: &mut Ws, tracked: TrackedClarifyAction, cx: &mut C<'_>) {
    crate::workspace_actions::session_actions::image_lightbox::clear_if_stale(ws);
    match tracked {
        TrackedClarifyAction::None => {}
        TrackedClarifyAction::Answered(id) => {
            if find_card(ws, &id).is_some() {
                return;
            }
            ws.workspace
                .transcript
                .clarify_drafts
                .retain(|(cid, _), _| cid != &id);
            let matched = ws
                .clarify_slot
                .target
                .as_ref()
                .is_some_and(|(cid, _)| cid == &id);
            if matched {
                deactivate(ws, None, cx);
            }
            if ws.clarify_slot.target.is_none() {
                ws.clarify_input.update(cx, |input, cx| input.clear(cx));
            }
            crate::clarify_keys::clear_cursor_for(ws, &id);
        }
        TrackedClarifyAction::Selected(id) => {
            let Some((cid, qid)) = ws.clarify_slot.target.clone() else {
                return;
            };
            if cid == id && find_question(ws, &cid, &qid).is_some_and(|(_, q)| !q.multi_select) {
                deactivate(ws, None, cx);
            }
        }
    }
}

pub(crate) fn render_transcript(
    ws: &Ws,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let slot = ws
        .clarify_slot
        .target
        .as_ref()
        .map(|(card_id, qid)| ClarifyInputSlot {
            card_id: card_id.clone(),
            qid: qid.clone(),
            element: ws.clarify_input.clone().into_any_element(),
        });
    crate::clarify_keys::with_render_cursor(ws, || {
        crate::workspace::workspace_scroll::window_glue::render_transcript(
            ws, slot, theme, on_action,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::{TestAppContext, VisualTestContext};
    use wings_shell::model::{ShellAction, TabItem};
    use wings_sidebar::model::SidebarAction;
    use wings_transcript::model::{MessageRole, TranscriptMessage};

    fn fixture_opts() -> RuntimeOptions {
        RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        }
    }

    fn mount_clarify(ws: &mut Ws, card_id: &str, questions: Vec<ClarifyQuestionItem>) {
        ws.workspace.active_session_id = Some("chat-1".into());
        ws.shell.tabs = vec![TabItem::new("chat-1", "One"), TabItem::new("chat-2", "Two")];
        ws.shell.select_tab("chat-1");
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            clarify: Some(ClarifyCardModel {
                id: card_id.into(),
                prompt: "Pick".into(),
                questions,
            }),
            ..Default::default()
        }]
        .into();
    }

    fn choice_q(qid: &str) -> ClarifyQuestionItem {
        ClarifyQuestionItem {
            qid: qid.into(),
            question: "Transport?".into(),
            choices: vec!["REST".into(), "GraphQL".into()],
            multi_select: false,
        }
    }

    fn open_q(qid: &str) -> ClarifyQuestionItem {
        ClarifyQuestionItem {
            qid: qid.into(),
            question: "Details?".into(),
            choices: Vec::new(),
            multi_select: false,
        }
    }

    #[gpui::test]
    fn resting_state_and_activation_focus_multiline_input(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let ok = win.update(&mut vcx, |ws, w, cx| {
            mount_clarify(ws, "c1", vec![choice_q("q1"), open_q("q2")]);
            assert!(!ws.clarify_input.read(cx).is_single_line());
            assert!(ws.clarify_slot.target.is_none());
            assert!(!ws.clarify_input.read(cx).focus_handle(cx).is_focused(w));
            let _ = render_transcript(ws, &ws.theme, |_, _, _| {}).into_any_element();

            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            assert_eq!(ws.clarify_slot.target, Some(("c1".into(), "q1".into())));
            assert!(ws.clarify_input.read(cx).focus_handle(cx).is_focused(w));
            let _ = render_transcript(ws, &ws.theme, |_, _, _| {}).into_any_element();

            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("missing".into(), "q1".into()),
                w,
                cx,
            );
            assert_eq!(ws.clarify_slot.target, Some(("c1".into(), "q1".into())));
        });
        assert!(ok.is_ok());
    }

    #[gpui::test]
    fn escape_cancels_slot_and_preserves_draft(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let ok = win.update(&mut vcx, |ws, w, cx| {
            mount_clarify(ws, "c1", vec![choice_q("q1")]);
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.clarify_input.update(cx, |i, cx| {
                i.set_text("  keep me  ", cx);
                cx.emit(ComposerInputEvent::Changed("  keep me  ".into()));
                cx.emit(ComposerInputEvent::Escape);
            });
        });
        assert!(ok.is_ok());
        vcx.run_until_parked();
        let ok = win.update(&mut vcx, |ws, w, cx| {
            assert!(ws.clarify_slot.target.is_none());
            assert!(!ws.clarify_input.read(cx).focus_handle(cx).is_focused(w));
            assert!(ws.focus.is_focused(w));
            assert_eq!(
                ws.workspace
                    .transcript
                    .clarify_drafts
                    .get(&("c1".into(), "q1".into()))
                    .map(String::as_str),
                Some("  keep me  ")
            );
            assert!(ws.workspace.transcript.messages[0].clarify.is_some());
            assert!(ws.shell.toasts.is_empty());

            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            assert_eq!(ws.clarify_input.read(cx).text(), "  keep me  ");
        });
        assert!(ok.is_ok());
    }

    #[gpui::test]
    fn enter_submits_trimmed_text_and_ignores_blank(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let ok = win.update(&mut vcx, |ws, w, cx| {
            mount_clarify(ws, "c1", vec![choice_q("q1")]);
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.clarify_input.update(cx, |_, cx| {
                cx.emit(ComposerInputEvent::Submit("   \n\t ".into()));
            });
            assert_eq!(ws.clarify_slot.target, Some(("c1".into(), "q1".into())));
            assert!(ws.workspace.transcript.messages[0].clarify.is_some());
            assert!(ws.shell.toasts.is_empty());

            ws.clarify_input.update(cx, |i, cx| {
                i.set_text("  Use gRPC  ", cx);
                cx.emit(ComposerInputEvent::Submit("  Use gRPC  ".into()));
            });
        });
        assert!(ok.is_ok());
        vcx.run_until_parked();
        let ok = win.update(&mut vcx, |ws, _w, cx| {
            assert!(ws.clarify_slot.target.is_none());
            assert!(ws.clarify_input.read(cx).is_empty());
            assert!(ws.workspace.transcript.messages[0].clarify.is_none());
            assert!(ws.workspace.transcript.clarify_drafts.is_empty());
            let toast = ws.shell.toasts.last();
            assert_eq!(toast.map(|t| t.title.as_str()), Some("Answer sent"));
            assert_eq!(toast.and_then(|t| t.message.as_deref()), Some("Use gRPC"));
        });
        assert!(ok.is_ok());
    }

    #[gpui::test]
    fn tab_switch_session_switch_and_answer_clear_slot(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let ok = win.update(&mut vcx, |ws, w, cx| {
            mount_clarify(ws, "c1", vec![choice_q("q1")]);
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.clarify_input.update(cx, |i, cx| i.set_text("draft", cx));
            ws.handle_shell_action(ShellAction::SelectTab("chat-2".into()), w, cx);
            assert!(ws.clarify_slot.target.is_none());
            assert!(ws.clarify_input.read(cx).is_empty());

            mount_clarify(ws, "c1", vec![choice_q("q1")]);
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.handle_sidebar_action(SidebarAction::SelectSession("chat-2".into()), w, cx);
            assert!(ws.clarify_slot.target.is_none());

            mount_clarify(ws, "c1", vec![choice_q("q1")]);
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.workspace
                .transcript
                .clarify_drafts
                .insert(("c1".into(), "q1".into()), "draft".into());
            ws.handle_transcript_action_in(
                TranscriptAction::AnswerClarify("c1".into(), "REST".into()),
                w,
                cx,
            );
            assert!(ws.clarify_slot.target.is_none());
            assert!(ws.clarify_input.read(cx).is_empty());
            assert!(ws.workspace.transcript.clarify_drafts.is_empty());
        });
        assert!(ok.is_ok());
    }

    #[gpui::test]
    fn refocusing_saved_draft_deselects_preset_choice(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let ok = win.update(&mut vcx, |ws, w, cx| {
            let model = ClarifyCardModel {
                id: "c1".into(),
                prompt: "Pick".into(),
                questions: vec![choice_q("q1")],
            };
            mount_clarify(ws, "c1", model.questions.clone());
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.clarify_input.update(cx, |i, cx| {
                i.set_text("  custom  ", cx);
                cx.emit(ComposerInputEvent::Changed("  custom  ".into()));
            });
        });
        assert!(ok.is_ok());
        vcx.run_until_parked();
        let ok = win.update(&mut vcx, |ws, w, cx| {
            let model = ClarifyCardModel {
                id: "c1".into(),
                prompt: "Pick".into(),
                questions: vec![choice_q("q1")],
            };
            assert_eq!(
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("c1")
                    .map(String::as_str),
                Some("custom")
            );
            ws.handle_transcript_action_in(
                TranscriptAction::SelectClarify("c1".into(), "REST".into()),
                w,
                cx,
            );
            assert!(ws.clarify_slot.target.is_none());
            assert_eq!(
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("c1")
                    .map(String::as_str),
                Some("REST")
            );
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            assert_eq!(ws.clarify_input.read(cx).text(), "  custom  ");
            let sel = ws
                .workspace
                .transcript
                .clarify_selections
                .get("c1")
                .map(String::as_str);
            assert_eq!(sel, Some("custom"));
            assert_eq!(
                clarify_submit_answer(&model, sel, &ws.workspace.transcript.clarify_drafts),
                Some("custom".into())
            );
            // Whitespace-only draft still clears the active preset on refocus (pending.tsx:287-296).
            ws.workspace
                .transcript
                .clarify_drafts
                .insert(("c1".into(), "q1".into()), "   ".into());
            ws.handle_transcript_action_in(
                TranscriptAction::SelectClarify("c1".into(), "REST".into()),
                w,
                cx,
            );
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            assert_eq!(ws.clarify_input.read(cx).text(), "   ");
            let sel = ws
                .workspace
                .transcript
                .clarify_selections
                .get("c1")
                .map(String::as_str);
            assert_eq!(sel, None);
            assert_eq!(
                clarify_submit_answer(&model, sel, &ws.workspace.transcript.clarify_drafts),
                None
            );
        });
        assert!(ok.is_ok());
    }

    #[gpui::test]
    fn empty_other_focus_clears_single_select_and_preserves_multi_select(cx: &mut TestAppContext) {
        use ComposerInputEvent as Ev;
        use TranscriptAction as Ta;
        install_test_guards();
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(fixture_opts(), w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let sel = |ws: &Ws, id: &str| ws.workspace.transcript.clarify_selections.get(id).cloned();
        let ans = |ws: &Ws, m: &ClarifyCardModel| {
            let s = sel(ws, &m.id);
            clarify_submit_answer(m, s.as_deref(), &ws.workspace.transcript.clarify_drafts)
        };
        let run = |v: &mut VisualTestContext, a: Ta| {
            assert!(
                win.update(v, |ws, w, cx| ws.handle_transcript_action_in(a, w, cx))
                    .is_ok()
            );
        };
        let emit = |v: &mut VisualTestContext, ev: Ev, set: Option<&str>| {
            let txt = set.map(str::to_owned);
            assert!(
                win.update(v, |ws, _, cx| ws.clarify_input.update(cx, |i, cx| {
                    if let Some(t) = txt {
                        i.set_text(t, cx);
                    }
                    cx.emit(ev);
                }))
                .is_ok()
            );
            v.run_until_parked();
        };
        let card = |id: &str, questions| ClarifyCardModel {
            id: id.into(),
            prompt: "P".into(),
            questions,
        };
        let (single, batch) = (
            card("c1", vec![choice_q("q1")]),
            card("b1", vec![choice_q("q1"), choice_q("q2")]),
        );
        let mut mq = choice_q("q1");
        mq.multi_select = true;
        let multi = card("m1", vec![mq]);
        let mount = |v: &mut VisualTestContext, m: &ClarifyCardModel| {
            assert!(
                win.update(v, |ws, _, _| mount_clarify(ws, &m.id, m.questions.clone()))
                    .is_ok()
            );
        };
        let state = |v: &mut VisualTestContext, m: &ClarifyCardModel| {
            win.update(v, |ws, _, _| {
                (ws.clarify_slot.target.clone(), sel(ws, &m.id), ans(ws, m))
            })
            .unwrap()
        };
        // (a) Single-select: focusing empty Other clears A and disables submit.
        mount(&mut vcx, &single);
        run(&mut vcx, Ta::SelectClarify("c1".into(), "REST".into()));
        assert_eq!(state(&mut vcx, &single).1.as_deref(), Some("REST"));
        run(&mut vcx, Ta::FocusClarifyInput("c1".into(), "q1".into()));
        assert_eq!(
            state(&mut vcx, &single),
            (Some(("c1".into(), "q1".into())), None, None)
        );
        emit(&mut vcx, Ev::Submit(String::new()), None);
        assert!(
            win.update(&mut vcx, |ws, _, _| assert!(
                ws.workspace.transcript.messages[0].clarify.is_some() && ws.shell.toasts.is_empty()
            ))
            .is_ok()
        );
        // (c) Typing selects Other; (d) clearing, blur, and Escape keep A cleared.
        emit(&mut vcx, Ev::Changed("gRPC".into()), Some("gRPC"));
        assert_eq!(
            state(&mut vcx, &single),
            (
                Some(("c1".into(), "q1".into())),
                Some("gRPC".into()),
                Some("gRPC".into())
            )
        );
        emit(&mut vcx, Ev::Changed(String::new()), Some(""));
        assert_eq!(
            state(&mut vcx, &single),
            (Some(("c1".into(), "q1".into())), None, None)
        );
        assert!(
            win.update(&mut vcx, |ws, _, _| assert!(
                ws.workspace.transcript.clarify_drafts.is_empty()
            ))
            .is_ok()
        );
        emit(&mut vcx, Ev::FocusChanged(false), None);
        assert_eq!(state(&mut vcx, &single), (None, None, None));
        run(&mut vcx, Ta::SelectClarify("c1".into(), "REST".into()));
        run(&mut vcx, Ta::FocusClarifyInput("c1".into(), "q1".into()));
        emit(&mut vcx, Ev::Escape, None);
        assert_eq!(state(&mut vcx, &single), (None, None, None));
        // Batch: focusing empty Other on q1 clears only q1, keeping q2.
        mount(&mut vcx, &batch);
        run(
            &mut vcx,
            Ta::SelectClarify("b1".into(), "\x1es:2:q1REST".into()),
        );
        run(
            &mut vcx,
            Ta::SelectClarify("b1".into(), "\x1es:2:q2GraphQL".into()),
        );
        run(&mut vcx, Ta::FocusClarifyInput("b1".into(), "q1".into()));
        assert_eq!(
            state(&mut vcx, &batch).2.as_deref(),
            Some("{\"q2\":\"GraphQL\"}")
        );
        // (e) Multi-select preserves existing choice across empty focus, type, and clear.
        mount(&mut vcx, &multi);
        run(&mut vcx, Ta::SelectClarify("m1".into(), "REST".into()));
        run(&mut vcx, Ta::FocusClarifyInput("m1".into(), "q1".into()));
        assert_eq!(state(&mut vcx, &multi).2.as_deref(), Some("[\"REST\"]"));
        emit(&mut vcx, Ev::Changed("gRPC".into()), Some("gRPC"));
        assert_eq!(
            state(&mut vcx, &multi).2.as_deref(),
            Some("[\"REST\",\"gRPC\"]")
        );
        emit(&mut vcx, Ev::Changed(String::new()), Some(""));
        assert_eq!(state(&mut vcx, &multi).2.as_deref(), Some("[\"REST\"]"));
    }
}
