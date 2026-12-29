//! A leaf is not a second app window. Route local controls to the owner
//! recorded by its mount and defer window effects to the real window.
use super::*;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use wings_composer::attach_menu::AttachAction;
use wings_composer::model::StatusAction;
use wings_transcript::model::ApprovalUiAction;

impl WingsWorkspace {
    /// Synchronous commands may use the selected slot internally. Pin that
    /// cursor for this call only. Never fall back when the view is retired.
    pub(crate) fn chat_action(&mut self, cx: &mut C<'_>, run: impl FnOnce(&mut Self, &mut C<'_>)) {
        let Some(owner) = self.chat_owner.as_ref() else {
            return run(self, cx);
        };
        let view = owner.view;
        if !self.chat_current(cx) {
            return;
        }
        let Some(prev) =
            cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, view).map(|(_, p)| p))
        else {
            return;
        };
        run(self, cx);
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }

    /// Handle a sheet, navigation or a right-panel request only in the
    /// originating window and only if the origin is still the front chat.
    pub(crate) fn window_action(
        &self,
        w: &mut Window,
        cx: &mut C<'_>,
        run: impl FnOnce(&mut Self, &mut Window, &mut C<'_>) + 'static,
    ) {
        let Some(owner) = self.chat_owner.clone() else {
            return;
        };
        w.defer(cx, move |w, cx| {
            let _ = owner.window.update(cx, |root, cx| {
                root.dispatch_from_editor(&owner, cx, |ws, cx| run(ws, w, cx))
            });
        });
    }

    pub(crate) fn input_window_action(
        &mut self,
        cx: &mut C<'_>,
        run: impl FnOnce(&mut Self, &mut C<'_>) + 'static,
    ) {
        let Some(owner) = self.chat_owner.clone() else {
            return run(self, cx);
        };
        cx.defer(move |cx| {
            let _ = owner
                .window
                .update(cx, |root, cx| root.dispatch_from_editor(&owner, cx, run));
        });
    }

    fn dispatch_from_editor(
        &mut self,
        owner: &crate::workspace::chat_host::Owner,
        cx: &mut C<'_>,
        run: impl FnOnce(&mut Self, &mut C<'_>),
    ) {
        if !owner.current(self.live.connection_generation, cx)
            || !self.shell.active_nav.is_native()
            || self.front_chat() != Some(owner.view)
            || crate::workspace_mutations::group_chat_glue::has_active_room(self)
            || self.show_connect()
        {
            return;
        }
        let Some(prev) = cx
            .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, owner.view).map(|(_, p)| p))
        else {
            return;
        };
        run(self, cx);
        if prev.is_some() {
            cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
        }
    }

    /// A sheet outlives the click that presented it. A selected socket is
    /// not its owner, and a remounted editor is not its original caller.
    pub(crate) fn with_sheet_chat<R>(
        &mut self,
        editor: Option<gpui::EntityId>,
        cx: &mut C<'_>,
        run: impl FnOnce(&mut Self, &mut C<'_>) -> R,
    ) -> Option<R> {
        match editor {
            Some(id) if self.front_editor_id() == Some(id) => self.on_front(cx, run),
            None if !self.showing_split() => Some(run(self, cx)),
            _ => None,
        }
    }

    /// Applies a transcript command to this editor's chat.
    pub fn handle_transcript_action(&mut self, action: Ta, cx: &mut C<'_>) {
        self.transcript_action(action, None, cx);
    }
    pub(crate) fn handle_transcript_action_in(&mut self, a: Ta, w: &mut Window, cx: &mut C<'_>) {
        self.transcript_action(a, Some(w), cx);
    }
    fn transcript_action(&mut self, a: Ta, w: Option<&mut Window>, cx: &mut C<'_>) {
        use wings_protocol::core::error_surface::ErrorAction;
        use wings_transcript::connection_card::ConnectionVerb as V;
        use wings_transcript::error_card_model::ErrorCommand;
        if self.chat_owner.is_some()
            && matches!(
                &a,
                Ta::OpenUrl(_)
                    | Ta::OpenUrlInApp(_)
                    | Ta::OpenUrlExternal(_)
                    | Ta::CopyResolvedUrl(_)
                    | Ta::OpenAttachment(_)
                    | Ta::OpenImageMenu(..)
                    | Ta::SaveImage(..)
                    | Ta::PlayMedia(_)
                    | Ta::OpenMedia(_)
                    | Ta::SaveMedia(_)
                    | Ta::OpenSession(_)
                    | Ta::RestorePrompt(_)
                    | Ta::StartNewSession
                    | Ta::OpenArtifact { .. }
                    | Ta::OpenReview(_)
                    | Ta::Connection {
                        verb: V::Setup(_) | V::Browse | V::Rename(_),
                        ..
                    }
                    | Ta::ErrorCard {
                        command: ErrorCommand::Run(
                            ErrorAction::UpdateApiKey
                                | ErrorAction::SignInAgain
                                | ErrorAction::SignInFreeTier
                                | ErrorAction::ConnectProvider
                                | ErrorAction::StartNewSession
                                | ErrorAction::OpenBilling
                                | ErrorAction::UpgradePlan
                        ),
                        ..
                    }
                    | Ta::ApprovalUi(ApprovalUiAction::OpenSafetySettings)
                    | Ta::ReadAloud { .. }
            )
        {
            if let Some(w) = w {
                self.window_action(w, cx, move |root, w, cx| {
                    root.handle_transcript_action_in(a, w, cx)
                });
            }
            return;
        }
        self.chat_action(cx, |ws, cx| {
            if !crate::workspace::workspace_scroll::timeline_glue::actions::intercept(
                ws,
                &a,
                w.as_deref(),
                cx,
            ) {
                ws.apply_transcript_action(a, w, cx);
            }
        });
    }
    /// Applies a composer command to this editor's chat.
    pub fn handle_composer_action(&mut self, a: Ca, cx: &mut C<'_>) {
        self.chat_action(cx, |ws, cx| ws.apply_composer_action(a, None, cx));
    }
    pub(crate) fn handle_composer_action_in(&mut self, a: Ca, w: &mut Window, cx: &mut C<'_>) {
        if self.chat_owner.is_some()
            && (a.decode_encoded_payload(Ca::STATUS_OPEN_BG).is_some()
                || matches!(
                    &a,
                    Ca::Status(
                        StatusAction::Confirm(_)
                            | StatusAction::EditGoal
                            | StatusAction::AddCriterion
                            | StatusAction::ShowGoalDetails
                            | StatusAction::NewWorktree { .. }
                            | StatusAction::ConvertBranch
                            | StatusAction::OpenPreview { .. }
                            | StatusAction::OpenWorktree(_)
                            | StatusAction::OpenReview
                    ) | Ca::RetryConnection
                        | Ca::PreviewAttachment(_)
                        | Ca::Attach(
                            AttachAction::OpenUrl
                                | AttachAction::OpenSnippets
                                | AttachAction::Folder
                        )
                        | Ca::OpenVoiceSettings
                        | Ca::OpenModelSettings
                        | Ca::OpenApprovalSettings
                        | Ca::ToggleVoice
                        | Ca::Voice(_)
                        | Ca::ToggleSpeakReplies
                        | Ca::ToggleWakeWord
                ))
        {
            if matches!(&a, Ca::Attach(_)) && self.chat_current(cx) {
                self.workspace.composer.apply_action(Ca::DismissMenu);
                cx.notify();
            }
            self.window_action(w, cx, move |root, w, cx| {
                root.handle_composer_action_in(a, w, cx)
            });
            return;
        }
        self.chat_action(cx, |ws, cx| ws.apply_composer_action(a, Some(w), cx));
    }
}
