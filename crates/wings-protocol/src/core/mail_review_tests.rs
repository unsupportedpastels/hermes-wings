use super::*;
use crate::api::{Connection, Event};
use crate::core::{Client, NotificationEvent, Phase};
use serde_json::json;

const TEXT: &str = "Plugin update for acme needs your review; nothing was changed. Run `hermes plugins update acme` in a terminal. (adds network access)";

fn client(profile: &str) -> Client {
    let mut c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
    c.connection = Some(Connection {
        url: "https://host.invalid".into(),
        profile: profile.into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c
}

fn send(c: &mut Client, kind: &str, payload: serde_json::Value) -> Vec<NotificationEvent> {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "payload": payload}),
    });
    c.take_notification_events()
}

#[test]
fn a_review_warning_names_its_agent_and_can_be_withdrawn() {
    let mut c = client("work");
    let warn = json!({"key": "startup-warning.1", "level": "warn", "text": TEXT});
    let shown = send(&mut c, "notification.show", warn);
    let [
        NotificationEvent::Show {
            id: Some(id),
            title,
            message,
            ..
        },
    ] = shown.as_slice()
    else {
        panic!("expected one notice");
    };
    assert_eq!(
        title,
        "Plugin update for acme needs your review; nothing was changed."
    );
    let want = "adds network access\n\nhermes plugins update acme";
    assert_eq!(message.as_deref(), Some(want));
    assert_eq!(review_profile(id), Some("work"));
    let clear = json!({"key": "startup-warning.1"});
    let cleared = send(&mut c, "notification.clear", clear);
    let [NotificationEvent::Clear { id: gone, .. }] = cleared.as_slice() else {
        panic!("expected one clear");
    };
    assert_eq!(gone, id);
}

#[test]
fn any_other_text_stays_a_plain_notice() {
    let other = TEXT.replace("update acme`", "update other`");
    for (key, text) in [
        ("disk.low", TEXT),
        ("startup-warning.1", "Low disk"),
        ("startup-warning.1", other.as_str()),
    ] {
        assert!(parse(key, text).is_none(), "{key}: {text}");
    }
    assert_eq!(review_profile("disk.low"), None);
}
