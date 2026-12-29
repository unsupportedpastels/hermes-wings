//! Requests on two different chats may even share the same operation ID.
use super::*;
use gpui::VisualTestContext;
use wings_transcript::connection_card::ConnectionVerb;
use wings_transcript::model::TranscriptAction;

#[gpui::test]
fn connector_form_stays_in_the_origin_window_and_only_answers_its_own_request(
    cx: &mut TestAppContext,
) {
    let mut rig = connected(cx, "split-connector");
    let win = rig.main;
    let mut v = VisualTestContext::from_window(win.into(), cx);
    cx.update_global::<Pcg, _>(|g, _| {
        for t in &mut g.0.tabs {
            t.chat
                .receive(&json!({"type":"connection.request", "payload": {
                "op_id":"same-op","seq":1,"tool_call_id":"call-1",
                "targets":[{"name":"docs","kind":"mcp","action":"install","state":"pending",
                "required_env":[{"name":"LABEL","required":true}]}]}}));
            assert_eq!(t.chat.cards.connection.as_ref().unwrap().op_id, "same-op");
        }
    });
    sync(cx, win);
    let chat = win
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::Connection {
                    op_id: "same-op".into(),
                    verb: ConnectionVerb::Setup("docs".into()),
                },
                w,
                cx,
            )
        })
    });
    v.run_until_parked();
    assert!(
        v.debug_bounds("connection-setup").is_some(),
        "the window must show the connector form"
    );
    assert!(chat.read_with(cx, |ws, _| ws.live.connection_setup.is_none()));
    v.simulate_input("blue");
    cx.update_global::<Pcg, _>(|g, _| {
        let i = g.0.tabs.iter().position(|t| t.owns_session("a")).unwrap();
        g.0.select(i)
    });
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    let mut answers = Vec::new();
    while let Ok(command) = rig.wire.try_recv() {
        if let Command::Rpc { method, params, .. } = command
            && method == "connection.respond"
        {
            answers.push(params["owner"]["session_id"].clone());
        }
    }
    assert_eq!(answers, ["rt:b"]);
}

#[gpui::test]
fn a_setup_request_can_navigate_to_the_window_settings(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-connector-browse");
    let chat = rig
        .main
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::Connection {
                    op_id: "same-op".into(),
                    verb: ConnectionVerb::Browse,
                },
                w,
                cx,
            )
        })
    });
    v.run_until_parked();
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(
                ws.shell.active_nav,
                wings_shell::model::NavDestination::Settings
            )
        })
        .unwrap();
    assert_eq!(
        chat.read_with(cx, |ws, _| ws.shell.active_nav),
        wings_shell::model::NavDestination::Chats
    );
}

#[gpui::test]
fn diagnostics_consent_belongs_to_the_window_not_to_an_inactive_editor(cx: &mut TestAppContext) {
    use wings_transcript::error_card_model::{ErrorCardItem, ErrorCommand};
    let mut rig = connected(cx, "split-diagnostics");
    let chat = rig
        .main
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            let mut items = ws.workspace.transcript.messages.to_vec();
            items[0].error_card = Some(ErrorCardItem {
                error: "failed".into(),
                ..Default::default()
            });
            let id = items[0].id.clone();
            ws.workspace.transcript.messages = items.into();
            ws.handle_transcript_action_in(
                TranscriptAction::ErrorCard {
                    id,
                    command: ErrorCommand::SendDiagnostics,
                },
                w,
                cx,
            );
        })
    });
    v.run_until_parked();
    rig.main
        .read_with(cx, |ws, _| {
            assert!(
                ws.live.error_report.dialog.is_some(),
                "consent not mounted by window"
            )
        })
        .unwrap();
    assert!(chat.read_with(cx, |ws, _| ws.live.error_report.dialog.is_none()));
    act(cx, rig.main, Act::SelectTab("a".into()));
    rig.main
        .update(cx, |ws, _, cx| crate::error_report::upload(ws, cx))
        .unwrap();
    v.run_until_parked();
    while let Ok(cmd) = rig.wire.try_recv() {
        assert!(!matches!(cmd,Command::Rpc{method,..} if method=="diagnostics.share_nous"));
    }
}

#[gpui::test]
fn both_chat_editors_follow_live_mode_and_suggestion_preferences(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-interface");
    for simple in [true, false] {
        rig.main.update(cx,|ws,_,cx|{
            let prefs=json!({"hermes.desktop.interfaceMode.v1":if simple {"simple"} else {"advanced"},"hermes.desktop.reasoning.collapsedByDefault":"false","hermes.desktop.intro-splash.v1":if simple {"false"} else {"true"}});
            crate::interface_mode::apply_live(ws,prefs.as_object().unwrap(),cx);
            crate::prompt_suggestion_glue::apply_autopredict_pref(ws,Some(!simple),cx);
        }).unwrap();
        cx.run_until_parked();
        rig.main
            .read_with(cx, |ws, cx| {
                assert_eq!(ws.workspace.composer.status_ui.simple, simple);
                let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
                for key in ["a", "b"] {
                    let leaf = host.chat(ws.live.tab_view_ids[key]);
                    let editor = leaf.read(cx);
                    assert_eq!(
                        editor.workspace.composer.status_ui.simple, simple,
                        "stale mode on {key}"
                    );
                    assert_eq!(
                        editor.workspace.transcript.reasoning_collapsed_by_default,
                        simple
                    );
                    assert_eq!(editor.workspace.transcript.hide_welcome, simple);
                    assert_eq!(editor.live.composer_autopredict_disabled, simple);
                }
            })
            .unwrap();
    }
}
