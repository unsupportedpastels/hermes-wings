//! Fixture-mode prompt settlement helper for [`LoadedWorkspace`].

use super::{
    LoadedWorkspace, NeedsYouItem, SessionDotState, ShellState, TranscriptMessage,
    needs_you_for_session,
};
use crate::workspace::WingsWorkspace;
use gpui::Context;

type C<'a> = Context<'a, WingsWorkspace>;

impl WingsWorkspace {
    /// Dispatches a live prompt decision; re-projects on send or `Online -> Lost` transition.
    pub(crate) fn send_live_decision(
        &mut self,
        a: bool,
        id: &str,
        r: &str,
        cx: &mut C<'_>,
    ) -> bool {
        crate::approval_glue::send_decision(self, (a, id), r, None, cx)
    }
}

impl LoadedWorkspace {
    /// Settles one fixture-mode `"approval"` or `"clarify"` prompt by `(kind, id)`
    /// across the active transcript, cached session record, `needs_you_by_session`,
    /// `overview.needs_you`, `NeedsInput` dot/tab indicators, and status label.
    pub(crate) fn settle_fixture_prompt(
        &mut self,
        kind: &str,
        id: &str,
        shell: Option<&mut ShellState>,
    ) -> bool {
        let clear_msgs = |msgs: &mut [TranscriptMessage]| {
            let mut hit = false;
            for msg in msgs {
                hit |= match kind {
                    "approval" => msg.approval.take_if(|a| a.id == id).is_some(),
                    "clarify" => msg.clarify.take_if(|c| c.id == id).is_some(),
                    _ => false,
                };
            }
            hit
        };
        let mut removed = clear_msgs(&mut self.transcript.messages);
        let sid = self.active_session_id.clone();
        if let Some(rec) = sid.as_deref().and_then(|s| self.sessions.get_mut(s)) {
            removed |= clear_msgs(&mut rec.messages);
        }
        let keep = |item: &NeedsYouItem| !(item.kind == kind && item.id == id);
        for key in sid
            .as_deref()
            .filter(|s| !s.is_empty())
            .into_iter()
            .chain([""])
        {
            if let Some(list) = self.needs_you_by_session.get_mut(key) {
                let before = list.len();
                list.retain(keep);
                removed |= list.len() != before;
                if list.is_empty() {
                    self.needs_you_by_session.remove(key);
                }
            }
        }
        let before = self.overview.needs_you.len();
        self.overview.needs_you.retain(keep);
        removed |= self.overview.needs_you.len() != before;
        if removed && self.overview.needs_you.is_empty() {
            if let Some(s) = sid.as_deref()
                && self.session_dots.get(s) == Some(&SessionDotState::NeedsInput)
                && needs_you_for_session(&self.needs_you_by_session, Some(s)).is_empty()
            {
                if self.background_task_counts.get(s).copied().unwrap_or(0) > 0 {
                    self.session_dots
                        .insert(s.to_owned(), SessionDotState::Background);
                } else {
                    self.session_dots.remove(s);
                }
            }
            if let Some(sh) = shell {
                let next = sid
                    .as_deref()
                    .and_then(|s| self.session_dots.get(s).copied())
                    .filter(|d| d.has_live_turn())
                    .unwrap_or_default();
                for tab in &mut sh.tabs {
                    let same = sid.as_deref().map_or(tab.active, |s| tab.id == s);
                    if same && tab.status == SessionDotState::NeedsInput {
                        tab.status = next;
                    }
                }
            }
        }
        if removed {
            self.sync_overview_status();
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui::{BorrowAppContext, VisualTestContext, WindowHandle};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_i18n::generated::strings::{
        ASSISTANT_APPROVAL_SEND_FAILED, ASSISTANT_CLARIFY_SEND_FAILED,
    };
    use wings_overview::model::{NeedsYouItem, OverviewAction};
    use wings_protocol::api::Command;
    use wings_protocol::core::{ApprovalFacts, Client, Phase, Question};
    use wings_shell::model::{ShellAction, TabItem, ToastTone};
    use wings_sidebar::model::SidebarAction;
    use wings_transcript::model::{
        ApprovalCardModel, ClarifyCardModel, MessageRole, TranscriptAction, TranscriptMessage,
    };

    use super::{LoadedWorkspace, SessionDotState};
    use crate::globals::{ProtocolClientGlobal, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    fn load_golden() -> LoadedWorkspace {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden-state.json");
        LoadedWorkspace::load_from_path(&path).expect("load golden fixture")
    }

    fn open_preset(
        preset: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: true,
            state_preset: Some(preset.to_owned()),
            ..RuntimeOptions::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let base = load_golden();
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        (win, vcx)
    }

    fn has_approval(msgs: &[TranscriptMessage], id: &str) -> bool {
        msgs.iter()
            .any(|m| m.approval.as_ref().is_some_and(|a| a.id == id))
    }

    fn has_clarify(msgs: &[TranscriptMessage], id: &str) -> bool {
        msgs.iter()
            .any(|m| m.clarify.as_ref().is_some_and(|c| c.id == id))
    }

    fn approval_msg(mid: &str, id: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: mid.to_owned(),
            role: MessageRole::Assistant,
            approval: Some(ApprovalCardModel {
                id: id.to_owned(),
                facts: ApprovalFacts::from_payload(&json!({
                    "command": "ls",
                    "choices": ["once", "session", "deny"],
                })),
                ..ApprovalCardModel::default()
            }),
            ..TranscriptMessage::default()
        }
    }

    fn clarify_msg(mid: &str, id: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: mid.to_owned(),
            role: MessageRole::Assistant,
            clarify: Some(ClarifyCardModel {
                id: id.to_owned(),
                ..ClarifyCardModel::default()
            }),
            ..TranscriptMessage::default()
        }
    }

    fn needs_item(kind: &str, id: &str, sid: &str) -> NeedsYouItem {
        NeedsYouItem {
            id: id.to_owned(),
            kind: kind.to_owned(),
            title: format!("{kind}:{id}"),
            subtitle: None,
            session_id: sid.to_owned(),
        }
    }

    fn online_client_with_question(
        approval: bool,
    ) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        (client.tabs[0].chat.id, client.tabs[0].chat.generation) = ("chat-rich".into(), 1);
        let data = if approval {
            json!({"kind": "command", "command": "ls", "choices": ["once", "session", "deny"]})
        } else {
            json!({"kind": "clarify", "question": "Pick one", "choices": ["a", "b"]})
        };
        client.tabs[0].chat.questions.push_back(Question {
            id: json!("q1"),
            generation: Some(1),
            approval,
            data,
            answer: String::new(),
            answers: Value::Null,
            waiting: false,
        });
        (client, rx)
    }

    #[gpui::test]
    fn deny_narrow_width_chat_clears_and_survives_reload(cx: &mut gpui::TestAppContext) {
        let (win, mut vcx) = open_preset("narrow-width-chat", cx);
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_overview_action(OverviewAction::OpenNeedsYou("chat-rich".into()), w, cx);
            assert!(has_approval(
                &ws.workspace.transcript.messages,
                "apr_rich_001"
            ));
            assert_eq!(ws.workspace.overview.needs_you.len(), 1);
            assert_eq!(ws.workspace.overview.agent.status_label, "Needs you");

            ws.handle_transcript_action(TranscriptAction::Deny("apr_rich_001".into()), cx);
            assert!(!has_approval(
                &ws.workspace.transcript.messages,
                "apr_rich_001"
            ));
            assert!(!has_approval(
                &ws.workspace.sessions["chat-rich"].messages,
                "apr_rich_001"
            ));
            assert!(ws.workspace.overview.needs_you.is_empty());
            assert_eq!(ws.workspace.overview.agent.status_label, "Ready");
            assert!(!ws.workspace.overview.agent.is_busy);
            assert!(ws.shell.toasts.is_empty());

            ws.handle_sidebar_action(SidebarAction::SelectSession("chat-one-item".into()), w, cx);
            ws.handle_shell_action(ShellAction::SelectTab("chat-rich".into()), w, cx);
            ws.handle_overview_action(OverviewAction::OpenNeedsYou("chat-rich".into()), w, cx);
            assert!(!has_approval(
                &ws.workspace.transcript.messages,
                "apr_rich_001"
            ));
            assert!(ws.workspace.overview.needs_you.is_empty());
            assert_eq!(ws.workspace.overview.agent.status_label, "Ready");
        })
        .expect("deny narrow-width-chat");
    }

    #[gpui::test]
    fn all_approval_actions_settle_fixture_and_clear_needs_input(cx: &mut gpui::TestAppContext) {
        for action in [
            TranscriptAction::Approve("apr_rich_001".into()),
            TranscriptAction::ApproveSession("apr_rich_001".into()),
            TranscriptAction::Deny("apr_rich_001".into()),
        ] {
            let (win, mut vcx) = open_preset("narrow-width-chat", cx);
            win.update(&mut vcx, |ws, w, cx| {
                ws.workspace
                    .session_dots
                    .insert("chat-rich".into(), SessionDotState::NeedsInput);
                ws.shell
                    .tabs
                    .iter_mut()
                    .filter(|t| t.id == "chat-rich")
                    .for_each(|t| t.status = SessionDotState::NeedsInput);
                ws.handle_overview_action(OverviewAction::OpenNeedsYou("chat-rich".into()), w, cx);
                ws.handle_transcript_action(action, cx);
                assert!(!has_approval(
                    &ws.workspace.transcript.messages,
                    "apr_rich_001"
                ));
                assert!(!has_approval(
                    &ws.workspace.sessions["chat-rich"].messages,
                    "apr_rich_001"
                ));
                assert!(ws.workspace.overview.needs_you.is_empty());
                assert!(!ws.workspace.session_dots.contains_key("chat-rich"));
                assert!(
                    ws.shell
                        .tabs
                        .iter()
                        .filter(|t| t.id == "chat-rich")
                        .all(|t| t.status == SessionDotState::Idle)
                );
                assert_eq!(ws.workspace.overview.agent.status_label, "Ready");
                assert!(ws.shell.toasts.is_empty());

                ws.workspace
                    .select_session(Some("chat-rich"), Some(&mut ws.shell));
                assert!(ws.workspace.overview.needs_you.is_empty());
                assert!(!has_approval(
                    &ws.workspace.transcript.messages,
                    "apr_rich_001"
                ));
            })
            .expect("approve action");
        }
    }

    #[gpui::test]
    fn answer_clarify_does_not_resurrect_approval(cx: &mut gpui::TestAppContext) {
        let (win, mut vcx) = open_preset("transcript-clarify-card", cx);
        win.update(&mut vcx, |ws, _, cx| {
            assert!(has_clarify(
                &ws.workspace.transcript.messages,
                "clr_rich_001"
            ));
            assert_eq!(ws.workspace.overview.needs_you.len(), 1);
            assert_eq!(ws.workspace.overview.needs_you[0].id, "clr_rich_001");
            assert!(
                ws.shell
                    .tabs
                    .iter()
                    .any(|t| t.active && t.status == SessionDotState::NeedsInput)
            );
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify(
                    "clr_rich_001".into(),
                    "REST endpoints only".into(),
                ),
                cx,
            );
            assert!(!has_clarify(
                &ws.workspace.transcript.messages,
                "clr_rich_001"
            ));
            assert!(ws.workspace.overview.needs_you.is_empty());
            assert!(
                ws.workspace
                    .overview
                    .needs_you
                    .iter()
                    .all(|n| n.id != "apr_rich_001")
            );
            assert!(
                ws.shell
                    .tabs
                    .iter()
                    .filter(|t| t.active)
                    .all(|t| t.status == SessionDotState::Idle)
            );
            assert_eq!(ws.workspace.overview.agent.status_label, "Ready");
        })
        .expect("answer clarify");
    }

    #[test]
    fn multiple_pending_items_dot_and_unscoped_pruning() {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.is_online = true;
        let mut shell = ws.initial_shell_state(wings_ui::ThemeMode::Dark);
        let s1 = ws.create_new_chat(Some(&mut shell));
        let s2 = ws.create_new_chat(Some(&mut shell));
        ws.sessions.get_mut(&s1).expect("s1").messages =
            vec![approval_msg("m1", "shared"), clarify_msg("m2", "shared")];
        ws.sessions.get_mut(&s2).expect("s2").messages = vec![approval_msg("m3", "shared")];
        ws.needs_you_by_session.insert(
            s1.clone(),
            vec![
                needs_item("approval", "shared", &s1),
                needs_item("clarify", "shared", &s1),
            ],
        );
        ws.needs_you_by_session
            .insert(String::new(), vec![needs_item("approval", "shared", "")]);
        ws.needs_you_by_session
            .insert(s2.clone(), vec![needs_item("approval", "shared", &s2)]);
        ws.session_dots
            .insert(s1.clone(), SessionDotState::NeedsInput);
        ws.background_task_counts.insert(s1.clone(), 2);
        ws.select_session(Some(&s1), Some(&mut shell));
        assert_eq!(ws.overview.agent.status_label, "Needs you");
        assert!(!ws.settle_fixture_prompt("approval", "missing", Some(&mut shell)));
        assert_eq!(ws.session_dots.get(&s1), Some(&SessionDotState::NeedsInput));

        assert!(ws.settle_fixture_prompt("approval", "shared", Some(&mut shell)));
        assert_eq!(ws.overview.needs_you.len(), 1);
        assert_eq!(ws.overview.needs_you[0].kind, "clarify");
        assert_eq!(ws.session_dots.get(&s1), Some(&SessionDotState::NeedsInput));
        assert!(
            shell
                .tabs
                .iter()
                .any(|t| t.id == s1 && t.status == SessionDotState::NeedsInput)
        );
        assert_eq!(ws.overview.agent.status_label, "Needs you");
        assert!(!ws.needs_you_by_session.contains_key(""));
        assert!(has_approval(&ws.sessions[&s2].messages, "shared"));
        assert_eq!(ws.needs_you_by_session[&s2].len(), 1);

        ws.select_session(Some(&s1), Some(&mut shell));
        assert_eq!(ws.overview.needs_you.len(), 1);
        assert!(ws.settle_fixture_prompt("clarify", "shared", Some(&mut shell)));
        assert!(ws.overview.needs_you.is_empty());
        assert_eq!(ws.session_dots.get(&s1), Some(&SessionDotState::Background));
        assert!(
            shell
                .tabs
                .iter()
                .filter(|t| t.id == s1)
                .all(|t| t.status == SessionDotState::Background)
        );
        assert_eq!(ws.overview.agent.status_label, "Running in background");

        ws.needs_you_by_session
            .insert(s2.clone(), vec![needs_item("approval", "shared", &s2)]);
        ws.session_dots.insert(s2.clone(), SessionDotState::Working);
        ws.select_session(Some(&s2), Some(&mut shell));
        assert!(ws.settle_fixture_prompt("approval", "shared", Some(&mut shell)));
        assert_eq!(ws.session_dots.get(&s2), Some(&SessionDotState::Working));
        assert_eq!(ws.overview.agent.status_label, "Working");
    }

    #[test]
    fn none_active_session_and_custom_needs_input_clear_to_ready() {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.is_online = true;
        let mut shell = ws.initial_shell_state(wings_ui::ThemeMode::Dark);
        let mut tab = TabItem::new("draft", "Draft");
        tab.active = true;
        tab.status = SessionDotState::NeedsInput;
        shell.tabs = vec![tab];
        ws.transcript.messages.push(approval_msg("m1", "a1"));
        ws.needs_you_by_session
            .insert(String::new(), vec![needs_item("approval", "a1", "")]);
        ws.overview.needs_you = vec![needs_item("approval", "a1", "")];
        assert!(ws.settle_fixture_prompt("approval", "a1", Some(&mut shell)));
        assert!(ws.overview.needs_you.is_empty());
        assert!(ws.needs_you_by_session.is_empty());
        assert_eq!(shell.tabs[0].status, SessionDotState::Idle);
        assert_eq!(ws.overview.agent.status_label, "Ready");
    }

    #[gpui::test]
    fn live_mode_leaves_fixture_state_and_decisions_untouched(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (apr_client, _rx_a) = online_client_with_question(true);
        let apr_dec = apr_client.decision().expect("approval decision");
        let (clr_client, _rx_c) = online_client_with_question(false);
        let clr_dec = clr_client.decision().expect("clarify decision");

        let mut base = load_golden();
        base.select_session(Some("chat-rich"), None);
        base.sessions
            .get_mut("chat-rich")
            .expect("chat-rich")
            .messages
            .push(clarify_msg("mc", "clr_live"));
        base.transcript.messages.push(clarify_msg("mc", "clr_live"));
        base.needs_you_by_session
            .entry("chat-rich".into())
            .or_default()
            .push(needs_item("clarify", "clr_live", "chat-rich"));
        base.overview.needs_you = base.active_needs_you();
        base.session_dots
            .insert("chat-rich".into(), SessionDotState::NeedsInput);

        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                base,
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, _, cx| {
            ws.live
                .approval_decisions
                .insert("apr_rich_001".into(), apr_dec.clone());
            ws.live.clarify_decisions.insert("clr_live".into(), clr_dec);
            ws.workspace
                .transcript
                .clarify_selections
                .insert("clr_live".into(), "a".into());

            ws.handle_transcript_action(TranscriptAction::Deny("apr_rich_001".into()), cx);
            ws.handle_transcript_action(TranscriptAction::Approve("apr_rich_001".into()), cx);
            ws.handle_transcript_action(
                TranscriptAction::ApproveSession("apr_rich_001".into()),
                cx,
            );
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("clr_live".into(), "a".into()),
                cx,
            );
            assert!(ws.live.approval_decisions.contains_key("apr_rich_001"));
            assert!(ws.live.clarify_decisions.contains_key("clr_live"));
            assert!(has_approval(
                &ws.workspace.transcript.messages,
                "apr_rich_001"
            ));
            assert!(has_clarify(&ws.workspace.transcript.messages, "clr_live"));
            assert!(has_approval(
                &ws.workspace.sessions["chat-rich"].messages,
                "apr_rich_001"
            ));
            assert!(has_clarify(
                &ws.workspace.sessions["chat-rich"].messages,
                "clr_live"
            ));
            assert_eq!(ws.workspace.overview.needs_you.len(), 2);
            assert_eq!(
                ws.workspace.session_dots.get("chat-rich"),
                Some(&SessionDotState::NeedsInput)
            );
            assert_eq!(
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("clr_live")
                    .map(String::as_str),
                Some("a")
            );
            // Pushing the same notice again replaces it.
            let toasts: Vec<(&str, ToastTone)> = ws
                .shell
                .toasts
                .iter()
                .map(|t| (t.title.as_str(), t.tone))
                .collect();
            assert_eq!(
                toasts,
                vec![
                    (ASSISTANT_APPROVAL_SEND_FAILED, ToastTone::Warning),
                    (ASSISTANT_CLARIFY_SEND_FAILED, ToastTone::Warning),
                ]
            );

            let (client, mut rx) = online_client_with_question(true);
            cx.set_global(ProtocolClientGlobal(client));
            ws.live
                .approval_decisions
                .insert("apr_rich_001".into(), apr_dec);
            ws.handle_transcript_action(
                TranscriptAction::ApproveSession("apr_rich_001".into()),
                cx,
            );
            let sent = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
                Command::Rpc { method, params, .. } if method == "approval.respond" => Some(params),
                _ => None,
            });
            assert_eq!(sent.expect("approval.respond")["choice"], "session");
            assert!(!ws.live.approval_decisions.contains_key("apr_rich_001"));
            assert!(!has_approval(
                &ws.workspace.transcript.messages,
                "apr_rich_001"
            ));
            assert!(has_approval(
                &ws.workspace.sessions["chat-rich"].messages,
                "apr_rich_001"
            ));
            assert_eq!(ws.workspace.needs_you_by_session["chat-rich"].len(), 2);
        })
        .expect("live mode untouched");
    }

    #[gpui::test]
    fn live_mode_false_dispatch_preserves_cards_and_toasts_warning(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (mut client, mut rx) = online_client_with_question(true);
        client.tabs[0].chat.questions.push_back(Question {
            id: json!("q2"),
            generation: Some(1),
            approval: true,
            data: json!({"kind": "command", "command": "pwd", "choices": ["once", "deny"]}),
            answer: String::new(),
            answers: Value::Null,
            waiting: false,
        });
        let front_dec = client.decision().expect("front");
        let second_dec = client.tabs[0].decision_for(&client.tabs[0].chat.questions[1]);
        client.phase = Phase::Lost;
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(client)));

        let mut base = LoadedWorkspace::empty(None);
        base.transcript.messages = vec![
            approval_msg("m1", "apr_1"),
            approval_msg("m2", "apr_2"),
            clarify_msg("m3", "clr_1"),
        ]
        .into();
        base.transcript
            .clarify_selections
            .insert("clr_1".into(), "a".into());
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                base,
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, _, cx| {
            ws.live
                .approval_decisions
                .insert("apr_1".into(), front_dec.clone());
            ws.live
                .approval_decisions
                .insert("apr_2".into(), second_dec.clone());
            let (clr_c, _clr_rx) = online_client_with_question(false);
            let clr_dec = clr_c.decision().expect("clarify dec");
            ws.live.clarify_decisions.insert("clr_1".into(), clr_dec);

            // Offline client: Approve, Deny, ApproveSession, AnswerClarify all fail cleanly.
            for act in [
                TranscriptAction::Approve("apr_1".into()),
                TranscriptAction::Deny("apr_1".into()),
                TranscriptAction::ApproveSession("apr_1".into()),
            ] {
                ws.handle_transcript_action(act, cx);
                assert_eq!(
                    ws.shell.toasts.last().map(|t| (t.title.as_str(), t.tone)),
                    Some((ASSISTANT_APPROVAL_SEND_FAILED, ToastTone::Warning))
                );
            }
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("clr_1".into(), "a".into()),
                cx,
            );
            assert_eq!(
                ws.shell.toasts.last().map(|t| (t.title.as_str(), t.tone)),
                Some((ASSISTANT_CLARIFY_SEND_FAILED, ToastTone::Warning))
            );
            assert!(ws.live.approval_decisions.contains_key("apr_1"));
            assert!(ws.live.clarify_decisions.contains_key("clr_1"));
            assert!(has_approval(&ws.workspace.transcript.messages, "apr_1"));
            assert!(has_clarify(&ws.workspace.transcript.messages, "clr_1"));
            assert_eq!(
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("clr_1")
                    .map(String::as_str),
                Some("a")
            );
            assert!(rx.try_recv().is_err());

            // Online client: a card behind the front one never answers, and says nothing.
            let before = ws.shell.toasts.len();
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Online);
            ws.handle_transcript_action(TranscriptAction::Approve("apr_2".into()), cx);
            assert!(ws.live.approval_decisions.contains_key("apr_2"));
            assert!(has_approval(&ws.workspace.transcript.messages, "apr_2"));
            assert_eq!(ws.shell.toasts.len(), before);
            assert!(rx.try_recv().is_err());

            // Online clarify dispatch succeeds and clears decision, selection, and card.
            let (clr_live, mut clr_rx) = online_client_with_question(false);
            let live_clr_dec = clr_live.decision().expect("live clarify dec");
            cx.set_global(ProtocolClientGlobal(clr_live));
            ws.live
                .clarify_decisions
                .insert("clr_1".into(), live_clr_dec);
            ws.handle_transcript_action(
                TranscriptAction::AnswerClarify("clr_1".into(), "a".into()),
                cx,
            );
            let sent = std::iter::from_fn(|| clr_rx.try_recv().ok()).find_map(|c| match c {
                Command::Rpc { method, params, .. } if method == "clarify.respond" => Some(params),
                _ => None,
            });
            assert_eq!(sent.expect("clarify.respond")["answer"], "a");
            assert!(!ws.live.clarify_decisions.contains_key("clr_1"));
            let tr = &ws.workspace.transcript;
            assert!(!tr.clarify_selections.contains_key("clr_1"));
            assert!(!has_clarify(&tr.messages, "clr_1"));
            let last = ws.shell.toasts.last().map(|t| (t.title.as_str(), t.tone));
            assert_eq!(last, Some(("Answer sent", ToastTone::Success)));

            // Fixture mode: unknown approval does not emit a false success toast.
            ws.connection_mode = ConnectionMode::Fixture;
            let before = ws.shell.toasts.len();
            ws.handle_transcript_action(TranscriptAction::Approve("missing".into()), cx);
            assert_eq!(ws.shell.toasts.len(), before);
        })
        .expect("live false dispatch");
    }

    #[gpui::test]
    fn closed_channel_lost_projects_immediately(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let make = |approval: bool, generation: Option<u64>| {
            let (mut c, rx) = online_client_with_question(approval);
            let conn = wings_protocol::api::Connection {
                url: "https://host.invalid".into(),
                ..Default::default()
            };
            c.phase = Phase::Setup;
            c.connect(conn);
            c.phase = Phase::Online;
            c.tabs[0].chat.questions[0].generation = generation;
            (c, rx)
        };
        let (c, _keep_rx) = make(true, Some(1));
        let bad_dec = c.decision().expect("dec");
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(c)));
        let win = cx.add_window(|_, cx| {
            let mut base = LoadedWorkspace::empty(None);
            base.transcript.messages.push(approval_msg("m1", "apr_syn"));
            let mode = ConnectionMode::Connected;
            WingsWorkspace::from_loaded(base, mode, RuntimeOptions::default(), cx)
        });
        win.update(cx, |ws, _, cx| {
            ws.live.approval_decisions.insert("apr_syn".into(), bad_dec);
            assert!(!ws.send_live_decision(true, "apr_syn", "always", cx));
            assert_eq!(ws.connection_mode, ConnectionMode::Connected);
            assert!(ws.workspace.transcript.error_banner.is_none());
            assert!(ws.live.approval_decisions.contains_key("apr_syn"));
            assert!(has_approval(&ws.workspace.transcript.messages, "apr_syn"));
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Lost);
            ws.handle_transcript_action(TranscriptAction::Approve("apr_syn".into()), cx);
            assert!(ws.live.approval_decisions.contains_key("apr_syn"));
            assert!(has_approval(&ws.workspace.transcript.messages, "apr_syn"));
            for (approval, generation, toast) in [
                (true, Some(1), ASSISTANT_APPROVAL_SEND_FAILED),
                (false, Some(1), ASSISTANT_CLARIFY_SEND_FAILED),
                (true, None, ASSISTANT_APPROVAL_SEND_FAILED),
            ] {
                let (c, rx) = make(approval, generation);
                cx.set_global(ProtocolClientGlobal(c));
                (ws.connection_mode, ws.live.last_timeline_rev) = (ConnectionMode::Connected, None);
                ws.project_client_now(cx);
                let l = &ws.live;
                let m = [&l.clarify_decisions, &l.approval_decisions][usize::from(approval)];
                let id = m.keys().next().cloned().expect("id");
                assert!(ws.workspace.transcript.error_banner.is_none());
                drop(rx);
                let act = if approval {
                    TranscriptAction::Approve(id.clone())
                } else {
                    TranscriptAction::AnswerClarify(id.clone(), "a".into())
                };
                ws.handle_transcript_action(act, cx);
                assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
                assert_eq!(cx.global::<ProtocolClientGlobal>().0.phase, Phase::Lost);
                // `last_phase` stays owned by `sync_from_client_inner`.
                assert_eq!(ws.live.last_phase, None);
                assert!(ws.workspace.transcript.error_banner.is_some());
                let (ad, cd) = (&ws.live.approval_decisions, &ws.live.clarify_decisions);
                assert!(ad.is_empty() && cd.is_empty());
                let msgs = &ws.workspace.transcript.messages;
                assert!(!has_approval(msgs, &id) && !has_clarify(msgs, &id));
                let last = ws.shell.toasts.last().map(|t| (t.title.as_str(), t.tone));
                assert_eq!(last, Some((toast, ToastTone::Warning)));
            }
        })
        .expect("closed channel lost projection");
    }
}
