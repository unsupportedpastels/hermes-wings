//! Dispatch glue connecting structured error-card retry, protocol-backed interactive tool
//! cards (`theme.pick`, `setup_beat`, `connection.request`), and composer submit/completion
//! reset hooks to `Client` and [`WingsWorkspace`].

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_protocol::core::Phase;
use wings_transcript::model::TranscriptAction;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::prompt_suggestion_glue::sync_composer_input_suggestion;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::reply_glue;

type C<'a> = Context<'a, WingsWorkspace>;

pub(crate) fn invalidate_and_sync(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
    if let Some(win) = window {
        ws.sync_live_after(win, cx);
    } else {
        ws.project_client_now(cx);
    }
    cx.notify();
}

fn option_label<'a>(card: &'a Value, id: &str) -> Option<&'a str> {
    card.get("options")?
        .as_array()?
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str).map(str::trim) == Some(id))
        .and_then(|item| item.get("label").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn theme_pick_result_value(picker: &str, raw: &str) -> Value {
    let val = raw.trim();
    if val.is_empty() {
        return json!({ "cancelled": true });
    }
    if picker == "layout" {
        json!({ "picked": { "layout": val } })
    } else {
        json!({ "picked": { "accent": val } })
    }
}

fn setup_beat_answer_value(beat: &str, card: &Value, raw: &str) -> Value {
    let val = raw.trim();
    if val.is_empty() {
        return Value::Null;
    }
    match beat {
        "name" => json!({ "name": val }),
        "theme" => json!({ "accent": val }),
        "layout" => json!({ "layout": val }),
        "plugins" => json!({ "installed": [val] }),
        "connectors" => json!({ "connected": [val], "newly_connected": [val] }),
        "tour" => match option_label(card, val) {
            Some(label) => json!({ "tour": val, "label": label }),
            None => json!({ "tour": val }),
        },
        "build" => match option_label(card, val) {
            Some(label) => json!({ "build": val, "label": label }),
            None => json!({ "build": val }),
        },
        _ => json!({ "id": val }),
    }
}

fn retry_error_turn(
    ws: &mut WingsWorkspace,
    msg_id: &str,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    if !ws.is_live_mode() || crate::prompt_glue::regenerate_with_files(ws, msg_id, cx) {
        return;
    }
    let Some(row_key) = msg_id
        .strip_prefix("row-")
        .and_then(|raw| raw.parse::<u64>().ok())
    else {
        return;
    };
    let target = cx.try_global::<Pcg>().and_then(|g| {
        let tab = g.0.tabs.get(g.0.selected)?;
        if g.0.phase_for(tab) != Phase::Online || tab.retry {
            return None;
        }
        let idx = tab.rows().iter().position(|r| r.key == row_key)?;
        Some((tab.view_id, idx))
    });
    let Some((view_id, row_index)) = target else {
        return;
    };
    cx.update_global::<Pcg, _>(|g, _| g.0.regenerate_turn(view_id, row_index, false));
    invalidate_and_sync(ws, window, cx);
}

fn answer_theme_pick(
    ws: &mut WingsWorkspace,
    raw: &str,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let sent = cx.update_global::<Pcg, _>(|g, _| {
        let Some(tab) = g.0.tabs.get(g.0.selected) else {
            return false;
        };
        let Some(pick) = tab.chat.cards.theme_pick.as_ref() else {
            return false;
        };
        let (view_id, result) = (tab.view_id, theme_pick_result_value(&pick.picker, raw));
        g.0.answer_theme_pick(view_id, result)
    });
    if sent {
        invalidate_and_sync(ws, window, cx);
    }
}

fn answer_setup_beat(
    ws: &mut WingsWorkspace,
    raw: &str,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let sent = cx.update_global::<Pcg, _>(|g, _| {
        let Some(tab) = g.0.tabs.get(g.0.selected) else {
            return false;
        };
        let Some(beat) = tab.chat.cards.setup_beat.as_ref() else {
            return false;
        };
        let (view_id, answer) = (
            tab.view_id,
            setup_beat_answer_value(&beat.beat, &beat.card, raw),
        );
        g.0.answer_setup_beat(view_id, answer)
    });
    if sent {
        invalidate_and_sync(ws, window, cx);
    }
}

/// Dispatches message-level actions and interactive protocol tool-card actions to `Client`.
pub(crate) fn handle(
    ws: &mut WingsWorkspace,
    action: TranscriptAction,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    match action {
        TranscriptAction::RetryErrorTurn(msg_id) | TranscriptAction::RegenerateMessage(msg_id) => {
            retry_error_turn(ws, &msg_id, window, cx);
        }
        TranscriptAction::AnswerThemePick(val) => answer_theme_pick(ws, &val, window, cx),
        TranscriptAction::AnswerSetupBeat(val) => answer_setup_beat(ws, &val, window, cx),
        _ => {}
    }
}

/// Dismisses open completions and records eligible submitted drafts in `composer_input`'s
/// prompt history before forwarding `ComposerAction::Submit` to [`reply_glue::submit_composer`].
pub(crate) fn submit_composer(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let input_text = ws.composer_input.read(cx).text().to_owned();
    if ws.workspace.composer.text.is_empty() && !input_text.is_empty() {
        ws.workspace.composer.text = input_text;
    }
    let text = ws.workspace.composer.text.clone();
    let dismissed = ws.workspace.composer.dismiss_completions();
    let can_record = !ws.is_live_mode()
        && ws.workspace.composer.queue_ui.editing_id.is_none()
        && ws.workspace.composer.can_submit()
        && !text.trim().is_empty();
    if can_record {
        ws.composer_input.update(cx, |input, _| {
            if !input.is_single_line() && !input.is_masked() {
                input.prompt_history_mut().push(&text);
            }
        });
    }
    crate::connection_glue::finish_before_send(ws, cx);
    reply_glue::submit_composer(ws, cx);
    if dismissed {
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_composer::model::{CompletionItem, CompletionKind, ComposerAction};
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::Client;
    use wings_protocol::core::tool_cards::{SetupBeat, ThemePick};
    use wings_transcript::connection_card::ConnectionVerb;
    use wings_transcript::model::{InteractiveToolCard, TranscriptAction};

    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

    fn online_workspace(
        cx: &mut TestAppContext,
    ) -> (
        WindowHandle<WingsWorkspace>,
        VisualTestContext,
        UnboundedReceiver<Command>,
        u64,
    ) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "wss://example.test/api/ws".into(),
            token: "synthetic-tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        let _ = rx.try_recv();
        client.event(Event::Connecting("wss://example.test/api/ws".into()));
        client.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        client.open_session_in_place("sess-1");
        let mut resume_id = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd
                && method == "session.resume"
                && params["session_id"] == "sess-1"
            {
                resume_id = Some(id);
            }
        }
        client.event(Event::Result {
            id: resume_id.expect("session.resume rpc"),
            result: Ok(json!({
                "session_id": "sess-1",
                "stored_session_id": "sess-1",
                "subscription_id": "sub-1",
                "replay_epoch": "ep-1",
                "execution_generation": 1,
                "messages": [
                    { "role": "user", "text": "Retry me", "row_id": 42 },
                    { "role": "assistant", "text": "boom", "row_id": 43 }
                ]
            })),
        });
        while rx.try_recv().is_ok() {}
        let err_key = client.tabs[0].rows()[1].key;

        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        (win, vcx, rx, err_key)
    }

    fn seed_slash_completion(ws: &mut WingsWorkspace) {
        ws.workspace.composer.slash_catalog = vec![CompletionItem {
            trigger: '/',
            insert: "/help".into(),
            label: "/help".into(),
            description: None,
            kind: CompletionKind::Command,
        }];
        ws.workspace.composer.text = "/he".into();
        assert!(ws.workspace.composer.refresh_completions(3));
        assert!(ws.workspace.composer.completion_open);
    }

    #[gpui::test]
    fn retry_error_turn_and_tool_cards_wire_to_client(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx, err_key) = online_workspace(cx);
        let conn_rpc_id = win
            .update(&mut vcx, |ws, w, cx| {
                // Unknown id is ignored; valid row-<key> calls regenerate_turn.
                ws.handle_transcript_action_in(
                    TranscriptAction::RetryErrorTurn("missing".into()),
                    w,
                    cx,
                );
                assert!(rx.try_recv().is_err());
                ws.handle_transcript_action_in(
                    TranscriptAction::RetryErrorTurn(format!("row-{err_key}")),
                    w,
                    cx,
                );
                match rx.try_recv().expect("regenerate rewind rpc") {
                    Command::Rpc { method, params, .. } => {
                        assert_eq!(method, "session.mutate");
                        assert_eq!(params["operation"], "rewind");
                        assert_eq!(params["payload"], json!({ "target_message_id": 42 }));
                    }
                    _ => panic!("expected Rpc"),
                }

                // AnswerThemePick: accent pick, layout pick, and cancel.
                for (req_id, picker, input, expected) in [
                    ("tp-1", "accent", "cyan", json!({ "picked": { "accent": "cyan" } })),
                    ("tp-2", "layout", "terminal-deck", json!({ "picked": { "layout": "terminal-deck" } })),
                    ("tp-3", "accent", "", json!({ "cancelled": true })),
                ] {
                    cx.update_global::<Pcg, _>(|g, _| {
                        g.0.tabs[0].chat.cards.theme_pick = Some(ThemePick {
                            id: json!(req_id),
                            picker: picker.into(),
                        });
                    });
                    ws.project_client_now(cx);
                    assert!(matches!(
                        ws.workspace.transcript.active_tool_card,
                        Some(InteractiveToolCard::ThemePick { .. })
                    ));
                    while rx.try_recv().is_ok() {}
                    ws.handle_transcript_action_in(
                        TranscriptAction::AnswerThemePick(input.into()),
                        w,
                        cx,
                    );
                    match rx.try_recv().expect("theme.pick reply") {
                        Command::Reply { id, result } => {
                            assert_eq!(id, json!(req_id));
                            assert_eq!(result, Ok(expected));
                        }
                        Command::Rpc { method, .. } => panic!("expected Reply, got Rpc({method})"),
                        _ => panic!("expected Reply"),
                    }
                    assert_eq!(ws.workspace.transcript.active_tool_card, None);
                }

                // AnswerSetupBeat: option pick with label and empty skip.
                for (req_id, input, expected) in [
                    (
                        "sb-1",
                        "guide",
                        json!({ "answer": { "tour": "guide", "label": "Quick tour" } }),
                    ),
                    ("sb-2", "", json!({ "answer": Value::Null })),
                ] {
                    cx.update_global::<Pcg, _>(|g, _| {
                        g.0.tabs[0].chat.cards.setup_beat = Some(SetupBeat {
                            id: json!(req_id),
                            beat: "tour".into(),
                            question: "Take a tour?".into(),
                            card: json!({ "options": [{ "id": "guide", "label": "Quick tour" }] }),
                            tool_call_id: None,
                        });
                    });
                    while rx.try_recv().is_ok() {}
                    ws.handle_transcript_action_in(
                        TranscriptAction::AnswerSetupBeat(input.into()),
                        w,
                        cx,
                    );
                    match rx.try_recv().expect("setup_beat reply") {
                        Command::Reply { id, result } => {
                            assert_eq!(id, json!(req_id));
                            assert_eq!(result, Ok(expected));
                        }
                        Command::Rpc { method, .. } => panic!("expected Reply, got Rpc({method})"),
                        _ => panic!("expected Reply"),
                    }
                    assert_eq!(ws.workspace.transcript.active_tool_card, None);
                }

                // A stale operation is ignored; the open one answers for the clicked row alone.
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.tabs[0].chat.cards.connection_frame(
                        &json!({
                            "op_id": "op-1",
                            "seq": 1,
                            "targets": [
                                { "name": "gh", "kind": "plugin", "state": "pending", "resolved": false },
                                { "name": "done", "kind": "plugin", "state": "connected", "resolved": true }
                            ]
                        }),
                        true,
                    );
                });
                while rx.try_recv().is_ok() {}
                ws.handle_transcript_action_in(
                    TranscriptAction::Connection {
 op_id: "stale-op".into(),
 verb: ConnectionVerb::Approve("gh".into()),
 },
                    w,
                    cx,
                );
                assert!(rx.try_recv().is_err());
                ws.handle_transcript_action_in(
                    TranscriptAction::Connection {
 op_id: "op-1".into(),
 verb: ConnectionVerb::Approve("gh".into()),
 },
                    w,
                    cx,
                );
                let rpc_id = match rx.try_recv().expect("connection.respond rpc") {
                    Command::Rpc { id, method, params } => {
                        assert_eq!(method, "connection.respond");
                        assert_eq!(params["op_id"], "op-1");
                        assert_eq!(
                            params["result"],
                            json!({ "targets": [{ "name": "gh", "status": "approved" }] })
                        );
                        id
                    }
                    _ => panic!("expected Rpc"),
                };
                let Some(InteractiveToolCard::Connection(card)) =
 &ws.workspace.transcript.active_tool_card else { panic!("card") };
 assert_eq!((card.targets[0].sending, card.send_failed), (true, false));
                rpc_id
            })
            .expect("verify tool card actions");

        // Refused connection.respond flips send_failed = true.
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: conn_rpc_id,
                    result: Err("denied".into()),
                });
            });
        });
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            let Some(InteractiveToolCard::Connection(card)) =
                &ws.workspace.transcript.active_tool_card
            else {
                panic!("card")
            };
            assert_eq!((card.targets[0].sending, card.send_failed), (false, true));
        })
        .expect("verify send_failed");
    }

    #[gpui::test]
    fn accept_completion_and_submit_reset_hooks_sync_composer(cx: &mut TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..RuntimeOptions::default()
        };
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            seed_slash_completion(ws);
            ws.handle_composer_action_in(ComposerAction::AcceptCompletion(0), w, cx);
            assert_eq!(ws.workspace.composer.text, "/help ");
            assert!(!ws.workspace.composer.completion_open);
            assert_eq!(ws.composer_input.read(cx).text(), "/help ");
            assert_eq!(ws.composer_input.read(cx).cursor_offset(), "/help ".len());

            // Submit dismisses completions and records prompt history.
            seed_slash_completion(ws);
            ws.composer_input.update(cx, |i, cx| i.set_text("/he", cx));
            ws.handle_composer_action_in(ComposerAction::Submit, w, cx);
            assert!(!ws.workspace.composer.completion_open);
            assert_eq!(
                ws.composer_input
                    .read(cx)
                    .prompt_history()
                    .entries()
                    .back()
                    .map(String::as_str),
                Some("/he")
            );

            // Stop and AttachFile dismiss completions.
            for act in [ComposerAction::Stop, ComposerAction::AttachFile] {
                seed_slash_completion(ws);
                ws.handle_composer_action_in(act, w, cx);
                assert!(!ws.workspace.composer.completion_open);
            }
        })
        .expect("verify composer completion and submit hooks");
    }

    #[gpui::test]
    fn inline_edit_missing_row_preserves_draft_and_enter_escape_work(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx, _) = online_workspace(cx);
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace
                .composer
                .begin_edit("row-missing".into(), "Keep my edit".into());
            ws.composer_input
                .update(cx, |i, cx| i.set_text("Keep my edit", cx));
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[g.0.selected].draft = "Keep my edit".into();
            });
            ws.composer_input.update(cx, |_, cx| {
                cx.emit(wings_composer::ComposerInputEvent::Submit(
                    "Keep my edit".into(),
                ));
            });
            assert!(ws.workspace.composer.editing_message.is_some());
            assert_eq!(ws.workspace.composer.text, "Keep my edit");
            assert_eq!(ws.composer_input.read(cx).text(), "Keep my edit");
            let tab_draft = cx.global::<Pcg>().0.tabs[cx.global::<Pcg>().0.selected]
                .draft
                .clone();
            assert_eq!(tab_draft, "Keep my edit");
            assert!(ws.dismiss_transient_overlays(cx));
            assert!(ws.workspace.composer.editing_message.is_none());
            assert!(ws.workspace.composer.text.is_empty());
            assert!(ws.composer_input.read(cx).text().is_empty());
        })
        .expect("verify inline edit missing row and escape");
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, .. } = cmd {
                assert_ne!(method, "session.send");
                assert_ne!(method, "message.edit");
            }
        }
    }
}
