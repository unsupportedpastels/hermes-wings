use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::model_switch::ModelAnswer;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn mdl(name: &str) -> Model {
    Model {
        provider: "p".into(),
        model: name.into(),
    }
}

/// An existing chat `s1` on the model `current`, in view 1.
fn existing() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let mut tab = Tab::new(1);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    tab.chat.model = mdl("current");
    c.tabs = vec![tab];
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn sent(rx: &mut Rx, wanted: &str) -> (u64, Value) {
    std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == wanted => Some((id, params)),
            _ => None,
        })
        .unwrap()
}

fn answer(c: &mut Client, id: u64, status: &str) {
    let result = Ok(
        json!({"session_id": "s1", "operation": "model", "status": status,
        "model": "new", "provider": "p", "confirm": "tok", "confirm_message": "Costly"}),
    );
    c.event(Event::Result { id, result });
}

fn choices(c: &mut Client) -> Vec<ModelChoice> {
    let changes = c.take_new_chat_model_changes();
    changes.into_iter().map(|c| c.change).collect()
}

#[test]
fn a_new_chat_is_created_with_the_choice_and_an_existing_chat_keeps_its_own() {
    let (mut c, mut rx) = existing();
    c.set_new_chat_model(Some(mdl("picked")));
    assert_eq!(c.default_for(&c.tabs[0]).model, "");
    c.new_tab();
    assert_eq!(c.default_for(&c.tabs[1]), &mdl("picked"));
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (_, params) = sent(&mut rx, "session.create");
    assert_eq!(
        (&params["model"], &params["provider"]),
        (&json!("picked"), &json!("p"))
    );
    assert_eq!(c.tabs[0].chat.model, mdl("current"));
}

#[test]
fn a_pick_counts_only_once_the_gateway_accepts_it() {
    let (mut c, mut rx) = existing();
    c.select_model_for_view(1, mdl("new"), None);
    assert!(choices(&mut c).is_empty());
    let (id, _) = sent(&mut rx, "session.mutate");
    c.event(Event::Result {
        id,
        result: Err("no".into()),
    });
    assert!(choices(&mut c).is_empty(), "refused");

    c.select_model_for_view(1, mdl("new"), None);
    let (id, _) = sent(&mut rx, "session.mutate");
    answer(&mut c, id, "applied");
    assert_eq!(choices(&mut c), [ModelChoice::Picked(mdl("new"))]);

    c.switch_only_this_chat(1, mdl("new"));
    let (id, _) = sent(&mut rx, "session.mutate");
    answer(&mut c, id, "applied");
    assert!(choices(&mut c).is_empty(), "a switch for this chat alone");
}

#[test]
fn a_guarded_pick_counts_after_the_user_confirms_it() {
    let (mut c, mut rx) = existing();
    c.select_model_for_view(1, mdl("new"), None);
    let (id, _) = sent(&mut rx, "session.mutate");
    answer(&mut c, id, "confirmation_required");
    assert!(c.tabs[0].has_pending_confirmation());
    assert!(choices(&mut c).is_empty());
    assert_eq!(c.answer_model_ask(1, "tok", true), ModelAnswer::Sent);
    let (id, params) = sent(&mut rx, "session.mutate");
    assert_eq!(params["payload"]["confirm"], "tok");
    answer(&mut c, id, "applied");
    assert_eq!(choices(&mut c), [ModelChoice::Picked(mdl("new"))]);
}

#[test]
fn a_queued_pick_that_is_refused_later_is_taken_back() {
    let (mut c, mut rx) = existing();
    c.select_model_for_view(1, mdl("new"), None);
    let (id, _) = sent(&mut rx, "session.mutate");
    answer(&mut c, id, "deferred");
    assert_eq!(choices(&mut c), [ModelChoice::Picked(mdl("new"))]);
    let params = json!({"type": "session.updated", "session_id": "s1", "payload":
        {"operation": "model", "status": "refused", "target_model": "new", "reason": "gone"}});
    c.note_deferred_pick(&params, 0);
    assert_eq!(choices(&mut c), [ModelChoice::Refused(mdl("new"))]);
}

#[test]
fn a_model_missing_from_a_loaded_list_is_not_offered() {
    let (mut c, _rx) = existing();
    assert!(c.offers_model(&mdl("m")), "nothing is known yet");
    c.model_catalog = vec![crate::core::CatalogProvider {
        slug: "p".into(),
        models: vec!["m".into()],
        ..Default::default()
    }];
    assert!(c.offers_model(&mdl("m")) && c.offers_model(&mdl("m-fast")));
    assert!(!c.offers_model(&mdl("gone")));
}
