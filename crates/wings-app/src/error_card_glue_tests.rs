use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};

use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

type Rx = UnboundedReceiver<Command>;
type Chat = (WindowHandle<Ws>, VisualTestContext, Rx, String);

/// A chat whose stored last turn failed with `surface`.
fn failed_chat(surface: Value, cx: &mut TestAppContext) -> Chat {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "synthetic-tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting("wss://example.test/api/ws".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    client.open_session_in_place("sess-1");
    let resume = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
            _ => None,
        })
        .expect("session.resume");
    client.event(Event::Result {
        id: resume,
        result: Ok(json!({
            "session_id": "sess-1",
            "stored_session_id": "sess-1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "execution_generation": 1,
            "revision": 3,
            "info": {"model": "m1", "provider": PROVIDER.with(|p| p.borrow().clone())},
            "messages": [
                { "role": "user", "text": "Older", "row_id": 40 },
                { "role": "assistant", "text": "Fine", "row_id": 41 },
                { "role": "user", "text": "Ask again", "row_id": 42 },
                { "role": "assistant", "text": "Your request was not processed.", "row_id": 43,
                  "display_kind": "failed_turn",
                  "display_metadata": {"error": "HTTP 500 raw provider words", "error_surface": surface} }
            ]
        })),
    });
    while rx.try_recv().is_ok() {}
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        Ws::from_loaded(empty, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let id = win
        .update(&mut vcx, |ws, _, cx| {
            ws.project_client_now(cx);
            let messages = &ws.workspace.transcript.messages;
            let card = messages.iter().find(|m| m.error_card.is_some());
            card.expect("error card").id.clone()
        })
        .unwrap();
    while rx.try_recv().is_ok() {}
    (win, vcx, rx, id)
}

fn press(chat: &mut Chat, command: ErrorCommand) {
    let (win, vcx, _, id) = chat;
    win.update(vcx, |ws, w, cx| {
        let action = TranscriptAction::ErrorCard {
            id: id.clone(),
            command,
        };
        ws.handle_transcript_action_in(action, w, cx);
    })
    .unwrap();
}

fn calls(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, params } => Some((id, method.to_string(), params)),
            _ => None,
        })
        .collect()
}

fn answer(chat: &mut Chat, id: u64, result: Value) {
    let (win, vcx, ..) = chat;
    win.update(vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(result),
            });
        });
        ws.project_client_now(cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

fn surface(layer: &str, code: &str) -> Value {
    json!({"layer": layer, "code": code, "provider": "openrouter", "model": "m1"})
}

fn is_resend(call: &(u64, String, Value)) -> bool {
    call.1 == "session.mutate" && call.2["operation"] == "rewind" || call.1 == "prompt.submit"
}

#[gpui::test]
fn a_stored_failure_shows_plain_words(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "server_error"), cx);
    chat.0
        .update(&mut chat.1, |ws, _, _| {
            let messages = &ws.workspace.transcript.messages;
            let m = messages.iter().find(|m| m.id == chat.3).unwrap();
            assert!(!m.content.contains("HTTP 500"));
            let card = m.error_card.as_ref().unwrap();
            assert_eq!(card.error, "HTTP 500 raw provider words");
            assert_eq!(card.title, "openrouter is having problems");
            assert!(card.remote);
        })
        .unwrap();
}

#[gpui::test]
fn retry_rewinds_to_the_failed_prompt(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "server_error"), cx);
    press(&mut chat, ErrorCommand::Run(ErrorAction::Retry));
    let sent = calls(&mut chat.2);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, "session.mutate");
    assert_eq!(sent[0].2["payload"], json!({"target_message_id": 42}));
}

#[gpui::test]
fn nothing_resends_when_tools_may_have_run(cx: &mut TestAppContext) {
    let mut s = surface("provider", "server_error");
    s["tools_may_have_run"] = json!(true);
    let mut chat = failed_chat(s, cx);
    for action in [ErrorAction::Retry, ErrorAction::RetryAtReset] {
        press(&mut chat, ErrorCommand::Run(action));
    }
    press(&mut chat, ErrorCommand::SendPrevious);
    let id = chat.3.clone();
    chat.0
        .update(&mut chat.1, |ws, w, cx| {
            for action in [
                TranscriptAction::RetryErrorTurn(id.clone()),
                TranscriptAction::RegenerateMessage(id),
            ] {
                ws.handle_transcript_action_in(action, w, cx);
            }
        })
        .unwrap();
    assert!(!calls(&mut chat.2).iter().any(is_resend));
}

#[gpui::test]
fn a_switch_to_the_suggested_model_resends_only_once_it_applied(cx: &mut TestAppContext) {
    for tools in [false, true] {
        let mut s = surface("billing", "usage_window");
        s["tools_may_have_run"] = json!(tools);
        s["usage_limit"] = json!({"suggestions": [{"model": "m2", "provider": "nous"}]});
        let mut chat = failed_chat(s, cx);
        press(&mut chat, ErrorCommand::Run(ErrorAction::SwitchToModel));
        let sent = calls(&mut chat.2);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].2.to_string().contains("m2"));
        assert!(!is_resend(&sent[0]));
        let id = sent[0].0;
        answer(
            &mut chat,
            id,
            json!({"model": "m2", "provider": "nous", "session_id": "sess-1"}),
        );
        chat.1.executor().advance_clock(POLL * 2);
        chat.1.run_until_parked();
        let after = calls(&mut chat.2);
        assert_eq!(after.iter().any(is_resend), !tools, "{after:?}");
    }
}

#[gpui::test]
fn using_credits_asks_billing_then_resends(cx: &mut TestAppContext) {
    for (ok, tools) in [(true, false), (true, true), (false, false)] {
        let mut s = surface("billing", "usage_window");
        s["tools_may_have_run"] = json!(tools);
        s["usage_limit"] = json!({"credits": {"action": "use_credits"}});
        let mut chat = failed_chat(s, cx);
        press(&mut chat, ErrorCommand::Run(ErrorAction::UseCredits));
        let sent = calls(&mut chat.2);
        assert_eq!(sent[0].1, "billing.keep_going_on_credits");
        assert_eq!(sent[0].2["enabled"], true);
        answer(&mut chat, sent[0].0, json!({ "ok": ok }));
        let resent = calls(&mut chat.2).iter().any(is_resend);
        assert_eq!(resent, ok && !tools);
    }
}

#[gpui::test]
fn compress_new_chat_edit_and_settings_do_the_real_thing(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "context_overflow"), cx);
    press(&mut chat, ErrorCommand::Run(ErrorAction::Compress));
    let sent = calls(&mut chat.2);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].2["operation"], "compress");
    press(&mut chat, ErrorCommand::Run(ErrorAction::StartNewSession));
    let tabs = chat
        .0
        .update(&mut chat.1, |_, _, cx| cx.global::<Pcg>().0.tabs.len())
        .unwrap();
    assert_eq!(tabs, 2);

    let mut chat = failed_chat(surface("provider", "content_policy_blocked"), cx);
    press(&mut chat, ErrorCommand::Run(ErrorAction::EditMessage));
    chat.0
        .update(&mut chat.1, |ws, _, _| {
            let editor = crate::prompt_glue::slot(ws).unwrap();
            let prompts = &ws.workspace.transcript.messages;
            let prompt = prompts.iter().find(|m| m.id == editor.id).unwrap();
            assert_eq!(prompt.content, "Ask again");
            assert!(ws.workspace.composer.text.is_empty());
        })
        .unwrap();

    let mut chat = failed_chat(surface("provider", "model_not_found"), cx);
    press(&mut chat, ErrorCommand::Run(ErrorAction::ChooseModel));
    chat.0
        .update(&mut chat.1, |ws, _, _| {
            assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        })
        .unwrap();

    let key = |env: &str| {
        let mut s = surface("auth", "auth");
        s["auth_kind"] = json!("api_key");
        s["api_key_env"] = json!(env);
        s
    };
    for (surface, action, route) in [
        (
            key("OPENROUTER_API_KEY"),
            ErrorAction::UpdateApiKey,
            "/settings?tab=providers&pview=keys&key=OPENROUTER_API_KEY",
        ),
        (
            key("X&tab=gateway"),
            ErrorAction::UpdateApiKey,
            "/settings?tab=providers&pview=keys",
        ),
        (
            json!({"layer": "auth", "code": "auth", "provider": "nous"}),
            ErrorAction::SignInAgain,
            ACCOUNTS_ROUTE,
        ),
        (
            json!({"layer": "billing", "code": "billing", "provider": "nous"}),
            ErrorAction::OpenBilling,
            BILLING_ROUTE,
        ),
    ] {
        let mut chat = failed_chat_on("", surface, cx);
        press(&mut chat, ErrorCommand::Run(action));
        chat.0
            .update(&mut chat.1, |ws, _, _| {
                assert_eq!(ws.secondary.active_route.as_deref(), Some(route));
            })
            .unwrap();
    }
}

/// Same chat, running on `provider`, so a card about another provider is not retired.
fn failed_chat_on(provider: &str, surface: Value, cx: &mut TestAppContext) -> Chat {
    PROVIDER.with(|p| *p.borrow_mut() = provider.to_owned());
    let chat = failed_chat(surface, cx);
    PROVIDER.with(|p| *p.borrow_mut() = "openrouter".to_owned());
    chat
}

thread_local! {
    static PROVIDER: std::cell::RefCell<String> = std::cell::RefCell::new("openrouter".to_owned());
}

#[gpui::test]
fn an_action_the_card_does_not_offer_is_ignored(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "server_error"), cx);
    for action in [
        ErrorAction::UseCredits,
        ErrorAction::Compress,
        ErrorAction::StartNewSession,
        ErrorAction::SwitchToModel,
    ] {
        press(&mut chat, ErrorCommand::Run(action));
    }
    assert!(calls(&mut chat.2).is_empty());
}

#[gpui::test]
fn continue_sends_the_word_and_keeps_the_draft(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "truncated"), cx);
    chat.0
        .update(&mut chat.1, |ws, _, cx| {
            ws.workspace.composer.text = "half a thought".into();
            ws.sync_composer_input(cx);
        })
        .unwrap();
    press(&mut chat, ErrorCommand::Run(ErrorAction::Continue));
    let sent = calls(&mut chat.2);
    let submit = sent.iter().find(|c| c.1 == "prompt.submit").expect("sent");
    assert_eq!(submit.2["text"], "continue");
    chat.0
        .update(&mut chat.1, |ws, _, _| {
            assert_eq!(ws.workspace.composer.text, "half a thought");
        })
        .unwrap();
}

#[gpui::test]
fn dismiss_removes_the_card_and_diagnostics_wait_for_consent(cx: &mut TestAppContext) {
    let mut chat = failed_chat(surface("provider", "server_error"), cx);
    press(&mut chat, ErrorCommand::SendDiagnostics);
    assert!(
        calls(&mut chat.2).is_empty(),
        "nothing leaves before Upload"
    );
    chat.0
        .update(&mut chat.1, |ws, _, cx| crate::error_report::upload(ws, cx))
        .unwrap();
    chat.1.run_until_parked();
    let sent = calls(&mut chat.2);
    assert_eq!(sent[0].1, "diagnostics.share_nous");
    let context = sent[0].2["error_context"].as_str().unwrap();
    assert!(context.contains("code: server_error") && context.contains("HTTP 500 raw"));

    press(&mut chat, ErrorCommand::Dismiss);
    chat.0
        .update(&mut chat.1, |ws, _, _| {
            let messages = &ws.workspace.transcript.messages;
            assert!(messages.iter().all(|m| m.error_card.is_none()));
        })
        .unwrap();
}

#[gpui::test]
fn a_scheduled_send_checks_the_plan_at_the_reset(cx: &mut TestAppContext) {
    for (reply, resent) in [
        (
            json!({"ok": true, "logged_in": true, "org_id": "o1", "paid_plan": false}),
            true,
        ),
        (
            json!({"ok": true, "logged_in": true, "org_id": "o1", "paid_plan": true}),
            false,
        ),
        (
            json!({"ok": true, "logged_in": true, "org_id": "o2", "paid_plan": false}),
            false,
        ),
        (json!({"ok": false}), false),
    ] {
        let mut s = surface("billing", "free_plan_limit");
        s["org_id"] = json!("o1");
        s["resets_at"] = json!(now_ms() / 1000 + 60);
        let mut chat = failed_chat(s, cx);
        press(&mut chat, ErrorCommand::SendWhenResets);
        assert!(
            calls(&mut chat.2).is_empty(),
            "nothing is read while waiting"
        );
        chat.1.executor().advance_clock(Duration::from_secs(61));
        chat.1.run_until_parked();
        let sent = calls(&mut chat.2);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1, "subscription.state");
        answer(&mut chat, sent[0].0, reply.clone());
        let after = calls(&mut chat.2);
        assert_eq!(after.iter().any(is_resend), resent, "{reply}");
    }
}

#[test]
fn old_cards_retire_and_recovered_limits_become_a_note() {
    let message = |role, content: &str| TranscriptMessage {
        role,
        content: content.into(),
        ..TranscriptMessage::default()
    };
    let failed = |code: &str| {
        let data = wings_protocol::core::ErrorCardData {
            surface: ErrorSurface::parse(&surface("provider", code), ""),
            error: "raw".into(),
            ..Default::default()
        };
        TranscriptMessage {
            error_card: Some(ErrorCardItem::new(&data, 0)),
            ..message(MessageRole::Assistant, "")
        }
    };
    let (user, reply) = (MessageRole::User, MessageRole::Assistant);
    let run = |mut list: Vec<TranscriptMessage>, model: &str| {
        settle(&mut list, model, "openrouter");
        let cards = list.iter().filter_map(|m| m.error_card.as_ref());
        cards.map(|c| c.resolved).collect::<Vec<_>>()
    };
    let one = |code: &str| vec![message(user, "q"), failed(code)];
    assert_eq!(run(one("server_error"), "m1"), [false]);
    assert!(run(one("server_error"), "m2").is_empty(), "switched away");
    let mut later = one("server_error");
    later.push(message(user, "next"));
    assert!(run(later, "m1").is_empty(), "a later prompt");
    for (code, resolved) in [("rate_limit", true), ("server_error", false)] {
        let mut recovered = one(code);
        recovered.push(message(reply, "done"));
        assert_eq!(run(recovered, "m1"), [resolved], "{code}");
    }
}
