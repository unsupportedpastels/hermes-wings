//! Which display settings a `config.get` answer turns on and off.
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::slash_exec::SlashExec;
use super::*;

fn apply(client: &mut Client, config: Value) {
    let binding = json!({ "config": config });
    client.rpc(Action::DisplayPrefs, "config.get", json!({"key": "full"}));
    let id = *client.pending.keys().max().expect("a pending read");
    client.event(Event::Result {
        id,
        result: Ok(binding),
    });
}

fn client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    (client, rx)
}

#[test]
fn thinking_is_hidden_by_the_same_values_as_in_hermes_desktop() {
    let (mut c, _rx) = client();
    assert!(c.show_reasoning, "on until the gateway says otherwise");
    let global = |v: Value| json!({"display": {"show_reasoning": v}});
    for (value, shown) in [
        (json!(false), false),
        (json!(true), true),
        (json!("false"), false),
        (json!("off"), true),
        (json!(0), false),
        (Value::Null, true),
    ] {
        apply(&mut c, global(value.clone()));
        assert_eq!(c.show_reasoning, shown, "{value}");
    }
    // What `/reasoning hide` saved for local chats wins over the global value.
    for (own, all, shown) in [
        (json!(false), json!(true), false),
        (json!(true), json!(false), true),
        (Value::Null, json!(false), false),
    ] {
        let platforms = json!({"cli": {"show_reasoning": own}});
        let display = json!({"show_reasoning": all, "platforms": platforms});
        apply(&mut c, json!({ "display": display }));
        assert_eq!(c.show_reasoning, shown);
    }
}

#[test]
fn the_reasoning_command_shows_and_hides_thinking_at_once() {
    let (mut c, _rx) = client();
    c.chat.effort = Some("high");
    let mut run = |typed: &str, answer: &str| {
        let kind = SlashExec::ReasoningSet(typed.into());
        c.slash_exec_receipt(kind, &json!({ "value": answer }));
        (c.show_reasoning, c.chat.effort)
    };
    assert_eq!(run("hide", "hide"), (false, Some("high")));
    assert_eq!(run("low", "low"), (false, Some("low")));
    assert_eq!(run("on", "show"), (true, Some("low")));
}

#[test]
fn the_terminal_font_follows_the_config() {
    let (mut c, _rx) = client();
    apply(
        &mut c,
        json!({"terminal": {"font_family": " MesloLGS NF "}}),
    );
    assert_eq!(c.terminal_font, "MesloLGS NF");
    apply(&mut c, json!({"terminal": {"font_family": 7}}));
    assert_eq!(c.terminal_font, "");
}

#[test]
fn only_a_spoken_message_says_so_and_an_older_gateway_still_gets_it() {
    use crate::core::queue::reply_wire::{Spoken, is_reply_to_refusal, mark_spoken};

    let spoken = |call| Spoken {
        text: "read it to me".into(),
        call,
    };

    for (typed, marked) in [("read it to me", true), ("typed instead", false)] {
        let (mut c, mut rx) = client();
        (c.chat.id, c.chat.stored) = ("s1".into(), "s1".into());
        c.spoken = Some(spoken(None));
        c.draft = typed.into();
        assert!(c.send_checked());
        let sent = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|command| match command {
            Command::Rpc { method, params, .. } if method == "prompt.submit" => Some(params),
            _ => None,
        });
        let sent = sent.expect("a message");
        assert_eq!(sent["voice_turn"] == true, marked, "{typed}");
        assert_eq!(c.spoken.is_none(), marked, "asked once");
    }
    let (params, retry) = mark_spoken((json!({"text": "hi"}), None), Some(spoken(None)), 3);
    assert_eq!(params["voice_turn"], true);
    assert_eq!(retry.expect("a second try").params, json!({"text": "hi"}));
    // A live call's message names the call and brings its recent words for the model.
    let call = spoken(Some("User: hi".into()));
    let (params, _) = mark_spoken((json!({"text": "hi"}), None), Some(call), 3);
    let want = json!({"text": "hi", "surface": "voice-live", "voice_context": "User: hi"});
    assert_eq!(params, want);
    let refusal = "invalid params for prompt.submit: voice_turn: Extra inputs are not permitted";
    assert!(is_reply_to_refusal(
        "prompt.submit",
        Some(4000),
        refusal,
        None
    ));
}
