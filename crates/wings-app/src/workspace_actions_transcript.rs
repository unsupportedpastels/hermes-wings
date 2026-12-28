//! Transcript action dispatch extracted from [`super`].

use super::*;
use crate::approval_glue;
use crate::inline_preview_glue::media;
use wings_transcript::model::ApprovalChoice;

impl WingsWorkspace {
    pub(super) fn apply_transcript_action(
        &mut self,
        action: Ta,
        window: Option<&mut Window>,
        cx: &mut C<'_>,
    ) {
        let tracked = clarify::track_transcript_action(&action);
        match action {
            TranscriptAction::HoverPr(key) => {
                let cleared = self.subagent_hover.clear();
                let token = self.hover_ctrl.on_enter();
                self.workspace.transcript.hover_anchor = self
                    .chip_bounds
                    .get_pr(&key)
                    .map(HoverAnchor::Bounds)
                    .unwrap_or_else(|| self.chip_bounds.anchor_for(&key));
                self.request_pr_preview(&key, Some(token), cx);
                let act = TranscriptAction::HoverPr(key);
                if cleared | self.workspace.transcript.apply_action(&act) {
                    cx.notify();
                }
            }
            TranscriptAction::HoverLinear(key) => {
                let cleared = self.subagent_hover.clear();
                let token = self.hover_ctrl.on_enter();
                self.workspace.transcript.hover_anchor = self
                    .chip_bounds
                    .get_linear(&key)
                    .map(HoverAnchor::Bounds)
                    .unwrap_or_else(|| self.chip_bounds.anchor_for(&key));
                self.request_linear_preview(&key, Some(token), cx);
                let act = TranscriptAction::HoverLinear(key);
                if cleared | self.workspace.transcript.apply_action(&act) {
                    cx.notify();
                }
            }
            TranscriptAction::ClearHover => {
                let token = self.hover_ctrl.on_leave();
                cx.spawn(async move |weak, cx| {
                    cx.background_executor()
                        .timer(HoverController::hide_grace())
                        .await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.hover_ctrl.confirm_hide(token) {
                            this.workspace.transcript.clear_hover();
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            TranscriptAction::CopyCode(code) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code));
                let msg = Some("Copied to clipboard.".to_owned());
                self.push_toast("Copied code", msg, ToastTone::Success);
                cx.notify();
            }
            TranscriptAction::OpenUrl(url) => {
                if !crate::live_client::media_fetch::viewport::retry_source(self, &url, cx) {
                    browser_pane::open_link(self, &url, window, cx);
                }
            }
            TranscriptAction::OpenUrlInApp(url) => {
                if let Some(win) = window {
                    image_context_menu::open_in_app(self, &url, win, cx);
                } else {
                    browser_pane::open_link(self, &url, None, cx);
                }
            }
            TranscriptAction::OpenUrlExternal(url) => browser_pane::open_external(self, &url, cx),
            TranscriptAction::CopyResolvedUrl(url) => {
                browser_pane::copy_resolved_url(self, &url, cx);
            }
            TranscriptAction::PickStarter(prompt) => {
                self.workspace.composer.text = prompt;
                self.workspace.composer.focused = true;
                self.flush_live_draft(cx);
                self.sync_composer_input(cx);
                if let Some(win) = window {
                    let handle = self.composer_input.read(cx).focus_handle(cx);
                    win.focus(&handle, cx);
                }
                cx.notify();
            }
            Ta::Approve(id) => approval_glue::answer(self, &id, ApprovalChoice::Once, None, cx),
            Ta::ApproveSession(id) => {
                approval_glue::answer(self, &id, ApprovalChoice::Session, None, cx);
            }
            Ta::Deny(id) => approval_glue::answer(self, &id, ApprovalChoice::Deny, None, cx),
            Ta::ApprovalUi(action) => approval_glue::handle_ui(self, action, window, cx),
            TranscriptAction::AnswerClarify(id, ans) => {
                if !self.is_live_mode() {
                    let sh = Some(&mut self.shell);
                    self.workspace.settle_fixture_prompt("clarify", &id, sh);
                } else if !self.send_live_decision(false, &id, &ans, cx) {
                    let t = wings_i18n::generated::strings::ASSISTANT_CLARIFY_SEND_FAILED;
                    self.push_toast(t, None, ToastTone::Warning);
                    cx.notify();
                    return;
                }
                self.workspace.transcript.clarify_selections.remove(&id);
                for msg in &mut self.workspace.transcript.messages {
                    msg.clarify.take_if(|c| c.id == id);
                }
                self.push_clarify_toast(ans);
                cx.notify();
            }
            TranscriptAction::BranchFrom(msg_id) => {
                if self.is_live_mode() {
                    let row_key = msg_id
                        .strip_prefix("row-")
                        .and_then(|raw| raw.parse::<u64>().ok());
                    let target = row_key.and_then(|key| {
                        let global = cx.try_global::<Pcg>()?;
                        let tab = global.0.tabs.get(global.0.selected)?;
                        if global.0.phase_for(tab) != Phase::Online || tab.retry {
                            return None;
                        }
                        let idx = tab.rows().iter().position(|r| r.key == key)?;
                        Some((tab.view_id, idx))
                    });
                    if let Some((view_id, row_index)) = target {
                        self.flush_live_draft_now(cx);
                        cx.update_global::<Pcg, _>(|global, _| {
                            global.0.branch_from_message(view_id, row_index);
                        });
                        if let Some(win) = window {
                            self.sync_live_after(win, cx);
                        } else {
                            self.project_client_now(cx);
                        }
                        let m = Some(format!("Requested branch from {msg_id}."));
                        self.push_toast("Branching conversation", m, ToastTone::Neutral);
                    } else {
                        let m = Some("Cannot branch this live message yet.".to_owned());
                        self.push_toast("Branch unavailable", m, ToastTone::Neutral);
                    }
                    reply_glue::sync_active(self, cx);
                    cx.notify();
                    return;
                }
                let src = self.workspace.active_session_id.clone();
                let new_id = self.workspace.branch_session(
                    src.as_deref(),
                    Some(&msg_id),
                    Some(&mut self.shell),
                );
                reply_glue::sync_active(self, cx);
                let m = Some(format!("Opened {new_id} from {msg_id}."));
                self.push_toast("Branched conversation", m, ToastTone::Neutral);
                cx.notify();
            }
            TranscriptAction::ScrollToBottom => {
                workspace_scroll::scroll_to_bottom(self);
                cx.notify();
            }
            TranscriptAction::FocusClarifyInput(c, q) => clarify::focus(self, c, q, window, cx),
            TranscriptAction::OpenAttachment(id) => self.open_att(id, window, cx),
            Ta::PlayMedia(item) => _ = window.map(|w| media::play(self, &item, w, cx)),
            Ta::OpenMedia(item) => _ = window.map(|w| media::open(self, &item, w, cx)),
            Ta::SaveMedia(item) => _ = window.map(|w| media::save(self, &item, w, cx)),
            Ta::SaveImage(url, alt) => image_context_menu::save(self, &url, &alt, window, cx),
            Ta::OpenImageMenu(url, alt, at) => image_context_menu::open(self, &url, &alt, at, cx),
            TranscriptAction::JumpToReply(target_id) => {
                reply_glue::jump_to_reply(self, &target_id, cx);
            }
            TranscriptAction::ReplyTo(reply) => {
                reply_glue::start_reply(self, reply, window, cx);
                if self.workspace.composer.pending_reply.is_some() {
                    self.workspace.composer.editing_message = None;
                }
            }
            TranscriptAction::OpenSession(sid) => {
                if let Some(clean) =
                    crate::live_project_rows::subagent_delegate_sync::sanitize_session_id(&sid)
                    && (!self.is_live_mode() || self.is_live_online(cx))
                {
                    let clean = clean.to_owned();
                    let _ = if let Some(win) = window {
                        self.open_in_new_tab(clean, win, cx)
                    } else {
                        self.open_in_new_tab_opt(clean, None, cx)
                    };
                    reply_glue::sync_active(self, cx);
                }
            }
            Ta::React { message_id, emoji } => self.react_to_message(&message_id, &emoji, cx),
            Ta::RetrySessionLoad => {
                session_actions::connection_notice_glue::retry_active_connection(self, window, cx);
            }
            Ta::StartNewSession => {
                if let Some(win) = window {
                    self.start_new_chat(win, cx);
                } else {
                    if self.is_live_mode()
                        && cx.has_global::<crate::globals::ProtocolClientGlobal>()
                    {
                        cx.update_global::<crate::globals::ProtocolClientGlobal, _>(|g, _| {
                            g.0.new_tab();
                        });
                        self.project_client_now(cx);
                    } else {
                        let _ = self.workspace.create_new_chat(Some(&mut self.shell));
                    }
                    cx.notify();
                }
            }
            act @ (Ta::EditMessage(_)
            | Ta::OpenPrompt(_)
            | Ta::SendEdit
            | Ta::CancelEdit
            | Ta::RemoveEditImage(_)
            | Ta::StopTurn
            | Ta::RestorePrompt(_)
            | Ta::CopyResponse(_)
            | Ta::ReadAloud { .. }
            | Ta::Heart(_)
            | Ta::JobsShown(_)
            | Ta::AttachToEdit
            | Ta::UndoJob(_)
            | Ta::TogglePromptPin) => _ = crate::prompt_glue::handle(self, &act, window, cx),
            act @ (Ta::ShowFullOutput(_) | Ta::CopyToolOutput(_)) => {
                crate::tool_output_glue::handle(self, act, cx);
            }
            act @ (Ta::CopySelection(_) | Ta::FocusTranscript) => {
                selection_glue::handle(self, act, window, cx);
            }
            Ta::OpenArtifact { slug, content } => {
                if let Some(window) = window {
                    crate::right_panel::artifacts::open(self, slug, content, window, cx);
                }
            }
            Ta::OpenReview(path) => {
                if let Some(window) = window {
                    crate::right_panel::review::open_at(self, path, window, cx);
                }
            }
            Ta::Connection { op_id, verb } => {
                crate::connection_glue::handle(self, &op_id, verb, window, cx);
            }
            Ta::ErrorCard { id, command } => {
                crate::error_card_glue::handle(self, &id, command, window, cx);
            }
            act @ (Ta::RetryErrorTurn(_)
            | Ta::RegenerateMessage(_)
            | Ta::AnswerThemePick(_)
            | Ta::AnswerSetupBeat(_)) => {
                tool_card_glue::handle(self, act, window, cx);
            }
            other => {
                if self.workspace.transcript.apply_action(&other) {
                    cx.notify();
                }
            }
        }
        clarify::finish_transcript_action(self, tracked, cx);
    }
}
