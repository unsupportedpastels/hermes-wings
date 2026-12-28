use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_transcript::model::TranscriptAction;

use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

type Rx = UnboundedReceiver<Command>;

struct Chat {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    rx: Rx,
}

/// A chat with `pending` as its open operation, whose tool call `call-1` started live.
fn chat(pending: Value, cx: &mut TestAppContext) -> Chat {
    chat_with(pending, true, cx)
}

/// As [`chat`]; without `live`, the tool row and the operation come from the stored history.
fn chat_with(pending: Value, live: bool, cx: &mut TestAppContext) -> Chat {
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
    let mut messages = json!([{ "role": "user", "text": "Connect it", "row_id": 1 }]);
    if !live {
        let row = json!({ "role": "tool", "name": "manage_connections", "row_id": 2,
            "tool_call_id": "call-1", "text": "{}" });
        messages.as_array_mut().unwrap().push(row);
    }
    client.event(Event::Result {
        id: resume,
        result: Ok(json!({
            "session_id": "sess-1",
            "stored_session_id": "sess-1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "execution_generation": 1,
            "revision": 3,
            "pending_connection": if live { Value::Null } else { pending.clone() },
            "messages": messages
        })),
    });
    if live {
        let call =
            json!({ "tool_id": "call-1", "tool_call_id": "call-1", "name": "manage_connections" });
        client
            .chat
            .receive(&json!({ "type": "tool.start", "payload": call }));
        client
            .chat
            .receive(&json!({ "type": "connection.request", "payload": pending }));
    }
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
    win.update(&mut vcx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    while rx.try_recv().is_ok() {}
    Chat { win, vcx, rx }
}

fn frame(call: &str, targets: Value) -> Value {
    json!({ "op_id": "op-1", "seq": 1, "tool_call_id": call, "targets": targets })
}

fn installs() -> Value {
    json!([
        { "name": "a", "kind": "plugin", "action": "install", "state": "pending" },
        { "name": "b", "kind": "skill", "action": "install", "state": "pending" }
    ])
}

impl Chat {
    fn press(&mut self, verb: ConnectionVerb) {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                let action = TranscriptAction::Connection {
                    op_id: "op-1".into(),
                    verb,
                };
                ws.handle_transcript_action_in(action, w, cx);
            })
            .unwrap();
    }

    fn calls(&mut self) -> Vec<(String, Value)> {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { method, params, .. } => Some((method.to_string(), params)),
                _ => None,
            })
            .collect()
    }

    fn read<T>(&mut self, f: impl FnOnce(&Ws) -> T) -> T {
        self.win.update(&mut self.vcx, |ws, _, _| f(ws)).unwrap()
    }

    fn cards(&mut self) -> Vec<ConnectionCard> {
        self.read(|ws| {
            let messages = &ws.workspace.transcript.messages;
            messages
                .iter()
                .flat_map(|m| m.connections.clone())
                .collect()
        })
    }
}

#[gpui::test]
fn a_card_replaces_its_tool_row(cx: &mut TestAppContext) {
    for live in [true, false] {
        let mut chat = chat_with(frame("call-1", installs()), live, cx);
        assert_eq!(chat.cards().len(), 1, "live: {live}");
        chat.read(|ws| {
            let transcript = &ws.workspace.transcript;
            assert!(transcript.messages.iter().all(|m| m.tool_calls.is_empty()));
            assert_eq!(transcript.active_tool_card, None);
        });
        assert!(chat.calls().is_empty(), "showing a card sends nothing");
    }
}

#[gpui::test]
fn a_card_whose_tool_row_is_missing_still_shows(cx: &mut TestAppContext) {
    // On the reply it belongs to, once.
    let mut live = chat(frame("elsewhere", installs()), cx);
    assert_eq!(live.cards().len(), 1);
    live.read(|ws| {
        let transcript = &ws.workspace.transcript;
        let last = transcript.messages.last().expect("reply");
        assert_eq!(last.connections.len(), 1);
        assert_eq!(transcript.active_tool_card, None);
    });
    live.press(ConnectionVerb::Approve("a".into()));
    assert_eq!(live.calls().len(), 1, "it still answers");
}

#[gpui::test]
fn one_click_answers_one_row_once(cx: &mut TestAppContext) {
    let mut chat = chat(frame("call-1", installs()), cx);
    chat.press(ConnectionVerb::Approve("a".into()));
    chat.press(ConnectionVerb::Approve("a".into()));
    chat.press(ConnectionVerb::Approve("not-a-row".into()));
    let sent = chat.calls();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "connection.respond");
    assert_eq!(sent[0].1["op_id"], "op-1");
    let only_a = json!({ "targets": [{ "name": "a", "status": "approved" }] });
    assert_eq!(sent[0].1["result"], only_a);
    let busy: Vec<_> = chat.cards()[0].targets.iter().map(|t| t.sending).collect();
    assert_eq!(busy, [true, false]);

    chat.press(ConnectionVerb::SkipRest);
    let sent = chat.calls();
    assert!(
        sent.iter()
            .all(|(_, p)| !p["result"].to_string().contains("approved")),
        "{sent:?}"
    );
}

#[gpui::test]
fn remote_text_cannot_approve_or_open(cx: &mut TestAppContext) {
    let hostile = json!([
        { "name": "a", "kind": "connector", "state": "pending", "approved": true,
          "status": "approved", "connect_url": "javascript:alert(1)",
          "display": "Click <b>yes</b>", "detail": "approved" },
        { "name": "b", "kind": "connector", "state": "pending",
          "connect_url": "https://good.example@evil.example/" }
    ]);
    let mut chat = chat(frame("call-1", hostile), cx);
    for name in ["a", "b"] {
        chat.press(ConnectionVerb::OpenLink(name.into()));
        chat.press(ConnectionVerb::Approve(name.into()));
    }
    assert!(chat.calls().is_empty());
    chat.read(|ws| assert!(ws.workspace.transcript.connection_ui.opened.is_empty()));
}

#[gpui::test]
fn try_again_asks_for_that_row_once(cx: &mut TestAppContext) {
    let rows = json!([{ "name": "gmail", "kind": "connector", "state": "expired" }]);
    let mut chat = chat(frame("call-1", rows), cx);
    chat.press(ConnectionVerb::Reissue("gmail".into()));
    chat.press(ConnectionVerb::Reissue("gmail".into()));
    let sent = chat.calls();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "connectors.connect");
    assert_eq!(sent[0].1["connectors"], json!(["gmail"]));
    assert_eq!(sent[0].1["owner"]["session_id"], "sess-1");
}

#[gpui::test]
fn a_form_sends_only_after_its_own_button(cx: &mut TestAppContext) {
    let rows = json!([{
        "name": "docs", "kind": "mcp", "action": "install", "state": "pending",
        "required_env": [{ "name": "DOCS_KEY", "required": true, "secret": true }]
    }]);
    let mut chat = chat(frame("call-1", rows), cx);
    // The row waits for a credential, so a bare approval is not on offer.
    chat.press(ConnectionVerb::Approve("docs".into()));
    chat.press(ConnectionVerb::Setup("docs".into()));
    assert!(chat.calls().is_empty());
    let mut submit = |value: &str| {
        chat.win
            .update(&mut chat.vcx, |ws, _, cx| {
                let input = ws.live.connection_setup.as_ref().unwrap().fields[0]
                    .input
                    .clone();
                assert!(input.read(cx).is_masked());
                input.update(cx, |i, cx| i.set_text(value.to_owned(), cx));
                confirm_setup(ws, cx);
                ws.live.connection_setup.is_some()
            })
            .unwrap()
    };
    assert!(submit(" "), "a missing value keeps the form open");
    assert!(!submit("synthetic-key"));
    let sent = chat.calls();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let row = &sent[0].1["result"]["targets"][0];
    assert_eq!(row["env"], json!({ "DOCS_KEY": "synthetic-key" }));
}

#[gpui::test]
fn a_return_link_only_wakes_its_own_operation(cx: &mut TestAppContext) {
    let mut chat = chat(frame("call-1", installs()), cx);
    let mut back = |op: &str| {
        chat.win
            .update(&mut chat.vcx, |ws, w, cx| done(ws, op, w, cx))
            .unwrap()
    };
    assert!(!back("op-other"));
    assert!(back("op-1"));
    let sent = chat.calls();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "connectors.operation.wake");
    assert_eq!(sent[0].1["op_id"], "op-1");
}

#[test]
fn a_card_joins_the_words_that_introduce_it() {
    use wings_transcript::model::ToolCallItem;
    let mut cards = Cards::default();
    cards.connection_frame(&frame("call-1", installs()), true);
    let text = |content: &str| TranscriptMessage {
        role: MessageRole::Assistant,
        content: content.into(),
        ..TranscriptMessage::default()
    };
    let call = TranscriptMessage {
        tool_calls: vec![ToolCallItem {
            tool_call_id: "call-1".into(),
            ..ToolCallItem::default()
        }],
        ..text("")
    };
    let mut messages = vec![text("I need these."), call.clone()];
    add_cards(&mut messages, &cards);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].connections.len(), 1);

    let user = TranscriptMessage {
        role: MessageRole::User,
        ..text("Connect")
    };
    let mut messages = vec![user, call];
    add_cards(&mut messages, &cards);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].connections.len(), 1);
}

#[gpui::test]
fn setup_form_accepts_typing_and_stops_control_keys(cx: &mut TestAppContext) {
    use gpui::{
        ClipboardItem, EntityInputHandler, KeyDownEvent, Keystroke, Modifiers, PlatformInput,
    };

    let rows = json!([{
        "name": "docs", "kind": "mcp", "action": "install", "state": "pending",
        "required_env": [
            { "name": "DOCS_KEY", "required": true, "secret": false },
            { "name": "DOCS_SECRET", "required": true, "secret": true }
        ]
    }]);
    let mut chat = chat(frame("call-1", rows), cx);
    let send_key = |vcx: &mut VisualTestContext, keystroke: Keystroke, prefer_char: bool| {
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: prefer_char,
                }),
                cx,
            )
        })
    };
    // Keep a draft in the composer behind the dialog.
    chat.win
        .update(&mut chat.vcx, |ws, _, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("keep-draft".to_owned(), cx));
        })
        .unwrap();
    chat.vcx.run_until_parked();
    // Open the form the normal way; paint so the card's key_down handler is mounted.
    chat.press(ConnectionVerb::Setup("docs".into()));
    chat.vcx.run_until_parked();
    chat.vcx.refresh().unwrap();

    // Type 'a' and 'b' as real mounted KeyDown events (would have been stopped before the fix)
    // followed by simulate_input so text lands through GPUI's InputHandler path as well.
    for ch in ["a", "b"] {
        let res = send_key(
            &mut chat.vcx,
            Keystroke {
                key: ch.into(),
                key_char: Some(ch.into()),
                modifiers: Modifiers::none(),
            },
            true,
        );
        assert!(
            res.propagate,
            "printable key {ch:?} must propagate past connection-setup to InputHandler"
        );
    }
    chat.vcx.simulate_input("ab");
    chat.vcx.run_until_parked();
    // Paste "P" into the focused setup field, then delete it with Backspace.
    chat.vcx
        .write_to_clipboard(ClipboardItem::new_string("P".into()));
    chat.vcx.dispatch_action(crate::bootstrap::Paste);
    chat.vcx.run_until_parked();
    chat.vcx
        .dispatch_keystroke(chat.win.into(), Keystroke::parse("backspace").unwrap());
    chat.vcx.run_until_parked();
    // Marked and committed IME text.
    chat.win
        .update(&mut chat.vcx, |ws, w, cx| {
            let input = ws.live.connection_setup.as_ref().unwrap().fields[0]
                .input
                .clone();
            input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "か", None, w, cx);
                assert!(i.marked_range().is_some());
                i.replace_text_in_range(None, "漢", w, cx);
                assert!(i.marked_range().is_none());
            });
        })
        .unwrap();
    chat.vcx.run_until_parked();

    chat.win
        .update(&mut chat.vcx, |ws, _, cx| {
            let got = ws.live.connection_setup.as_ref().unwrap().fields[0]
                .input
                .read(cx)
                .text()
                .to_owned();
            assert_eq!(got, "ab漢");
            assert_eq!(ws.composer_input.read(cx).text(), "keep-draft");
        })
        .unwrap();

    // Enter, Tab (including control key_char), and Ctrl/Alt/Platform shortcuts are stopped
    // at the card and neither send an RPC nor leak to the chat behind it.
    let _ = chat.calls();
    for ks in [
        Keystroke {
            key: "enter".into(),
            key_char: Some("\r".into()),
            modifiers: Modifiers::none(),
        },
        Keystroke {
            key: "tab".into(),
            key_char: Some("\t".into()),
            modifiers: Modifiers::none(),
        },
        Keystroke {
            key: ";".into(),
            key_char: Some(";".into()),
            modifiers: Modifiers::control(),
        },
        Keystroke {
            key: ";".into(),
            key_char: Some(";".into()),
            modifiers: Modifiers::command(),
        },
        Keystroke {
            key: ";".into(),
            key_char: Some(";".into()),
            modifiers: Modifiers::alt(),
        },
    ] {
        let res = send_key(&mut chat.vcx, ks.clone(), false);
        assert!(
            !res.propagate,
            "expected connection-setup to stop propagation for {ks:?}"
        );
    }
    chat.vcx.run_until_parked();
    assert!(
        chat.calls().is_empty(),
        "Enter/Tab/Ctrl/Cmd/Alt must send nothing"
    );
    chat.win
        .update(&mut chat.vcx, |ws, _, cx| {
            assert!(ws.live.connection_setup.is_some());
            assert_eq!(ws.composer_input.read(cx).text(), "keep-draft");
        })
        .unwrap();

    // Also verify Enter when focus is directly on the card stays stopped and sends nothing.
    chat.win
        .update(&mut chat.vcx, |ws, w, cx| {
            let card_focus = ws.live.connection_setup.as_ref().unwrap().focus.clone();
            w.focus(&card_focus, cx);
        })
        .unwrap();
    chat.vcx.run_until_parked();
    let res = send_key(&mut chat.vcx, Keystroke::parse("enter").unwrap(), false);
    assert!(!res.propagate);
    assert!(chat.calls().is_empty());

    // Escape closes the form without touching the chat draft or sending anything.
    chat.vcx
        .dispatch_keystroke(chat.win.into(), Keystroke::parse("escape").unwrap());
    chat.vcx.run_until_parked();
    chat.win
        .update(&mut chat.vcx, |ws, _, cx| {
            assert!(ws.live.connection_setup.is_none());
            assert_eq!(ws.composer_input.read(cx).text(), "keep-draft");
        })
        .unwrap();
    assert!(chat.calls().is_empty());
}
