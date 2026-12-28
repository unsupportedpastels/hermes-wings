//! Sign-in health arrives by push, with one read per connection.
use super::super::Phase;
use super::*;
use crate::api::{Command, Connection, Event};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn auth_rpcs(rx: &mut Rx) -> Vec<(u64, String)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method.starts_with("provider.auth") => {
                Some((id, method))
            }
            _ => None,
        })
        .collect()
}

fn dial(c: &mut Client) {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.phase == Phase::Online);
}

fn online() -> (Client, Rx) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    dial(&mut c);
    (c, rx)
}

fn health(status: &str, at: f64) -> Value {
    json!({"provider": "nous", "provider_label": "Nous", "status": status,
        "cli_command": "hermes login", "checked_at": at})
}

fn push(c: &mut Client, payload: &Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "provider.auth.changed", "payload": payload}),
    });
}

fn answer(c: &mut Client, id: u64, result: Result<Value, String>) {
    c.event(Event::Result { id, result });
}

#[test]
fn each_connection_reads_once_and_pushes_read_nothing() {
    let (mut c, mut rx) = online();
    let sent = auth_rpcs(&mut rx);
    assert_eq!(sent.len(), 1);
    answer(
        &mut c,
        sent[0].0,
        Ok(json!({"providers": [health("stale", 1.0)]})),
    );
    assert_eq!(c.take_provider_auth_notices().unwrap().stale.len(), 1);
    for at in 2..20 {
        push(&mut c, &health("stale", f64::from(at)));
    }
    assert!(auth_rpcs(&mut rx).is_empty());
    c.event(Event::Disconnected("socket closed".into()));
    c.force_reconnect();
    dial(&mut c);
    assert_eq!(auth_rpcs(&mut rx).len(), 1);
}

#[test]
fn a_push_shows_expiry_and_recovery_and_ignores_older_checks() {
    let (mut c, _rx) = online();
    push(&mut c, &health("stale", 5.0));
    let n = c.take_provider_auth_notices().unwrap();
    assert_eq!((n.stale.len(), n.expired.len()), (1, 1));
    assert_eq!(n.stale[0].label, "Nous");
    push(&mut c, &health("healthy", 4.0));
    assert_eq!(c.take_provider_auth_notices(), None);
    push(&mut c, &health("healthy", 6.0));
    let n = c.take_provider_auth_notices().unwrap();
    assert_eq!((n.stale.len(), n.restored), (0, vec!["Nous".to_owned()]));
}

#[test]
fn a_dismissed_notice_stays_away_until_the_failure_changes() {
    let (mut c, _rx) = online();
    push(&mut c, &health("stale", 1.0));
    c.dismiss_provider_auth("default", "nous");
    push(&mut c, &health("stale", 2.0));
    assert!(c.take_provider_auth_notices().unwrap().stale.is_empty());
    let mut other = health("stale", 3.0);
    other["reason"] = json!("revoked");
    push(&mut c, &other);
    assert_eq!(c.take_provider_auth_notices().unwrap().stale.len(), 1);
}

#[test]
fn a_status_reply_keeps_a_push_that_is_newer_than_the_request() {
    let (mut c, mut rx) = online();
    let id = auth_rpcs(&mut rx)[0].0;
    push(&mut c, &health("stale", 9.0));
    answer(&mut c, id, Ok(json!({"providers": []})));
    assert_eq!(c.take_provider_auth_notices().unwrap().stale.len(), 1);
}

#[test]
fn refresh_sends_one_request_and_applies_its_answer() {
    let (mut c, mut rx) = online();
    push(&mut c, &health("stale", 1.0));
    auth_rpcs(&mut rx);
    assert!(c.refresh_provider_auth("default", "nous"));
    assert!(c.refresh_provider_auth("default", "nous"));
    let sent = auth_rpcs(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "provider.auth.refresh");
    assert!(c.take_provider_auth_notices().unwrap().stale[0].refreshing);
    answer(
        &mut c,
        sent[0].0,
        Ok(json!({"health": health("healthy", 2.0)})),
    );
    assert_eq!(c.take_provider_auth_notices().unwrap().restored, ["Nous"]);
}

#[test]
fn leaving_the_gateway_clears_its_notices() {
    let (mut c, _rx) = online();
    push(&mut c, &health("stale", 1.0));
    c.take_provider_auth_notices();
    c.disconnect();
    assert_eq!(c.take_provider_auth_notices(), Some(AuthNotices::default()));
}
