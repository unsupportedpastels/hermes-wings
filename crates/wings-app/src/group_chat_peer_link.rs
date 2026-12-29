//! A short call to another computer's own gateway, with that computer's own saved address
//! and credentials. Nothing of one computer is ever sent to another from here.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use gpui::{Context, Global};
use serde_json::Value;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::transport;

use super::is_test_isolated;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::prepare_fleet_connection;
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::WingsWorkspace as Ws;

/// Connecting and one answer; a computer that is off must not hold anything up for long.
const DIAL: Duration = Duration::from_secs(15);
const ANSWER: Duration = Duration::from_secs(40);

/// A computer, and the agent there the calls are for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PeerRoute {
    pub(crate) connection_id: String,
    pub(crate) profile: String,
}

pub(crate) type PeerCall = (PeerRoute, &'static str, Value);
type Answers = async_channel::Receiver<(usize, Result<Value, String>)>;
type Ask = dyn Fn(&Ws, Vec<PeerCall>) -> Answers;

/// Replaces the network in tests.
pub(crate) struct PeerDoor(pub(crate) Arc<Ask>);

impl Global for PeerDoor {}

/// Sends each call to its own computer and gives the answers as they come, by the number
/// of the call. Calls to one computer share one link; computers do not wait for each other.
pub(super) fn ask(ws: &Ws, calls: Vec<PeerCall>, cx: &Context<Ws>) -> Answers {
    if let Some(door) = cx.try_global::<PeerDoor>() {
        return (door.0)(ws, calls);
    }
    let (tx, rx) = async_channel::unbounded();
    if is_test_isolated() {
        return rx;
    }
    let mut links: Vec<(String, Vec<(usize, PeerCall)>)> = Vec::new();
    for (n, call) in calls.into_iter().enumerate() {
        let id = call.0.connection_id.clone();
        match links.iter_mut().find(|(known, _)| *known == id) {
            Some((_, calls)) => calls.push((n, call)),
            None => links.push((id, vec![(n, call)])),
        }
    }
    for (id, calls) in links {
        let saved = crate::ssh_machine::saved(ws.secondary.upstream(), &id);
        let tx = tx.clone();
        std::thread::spawn(move || run(&id, saved, calls, &tx));
    }
    rx
}

fn run(
    id: &str,
    (entry, store): (Option<SavedConnection>, Option<PathBuf>),
    calls: Vec<(usize, PeerCall)>,
    tx: &async_channel::Sender<(usize, Result<Value, String>)>,
) {
    let profile = calls.first().map_or("", |(_, (route, ..))| &route.profile);
    let token = |url: &str, oauth| {
        if os_keychain_denied() {
            return String::new();
        }
        load_token_in(store.as_deref(), url, oauth).unwrap_or_default()
    };
    let link = prepare_fleet_connection(entry.as_ref(), id, profile, token)
        .map_err(|_| "unreachable".to_owned())
        .and_then(|(to, _)| Link::open(to));
    let mut link = match link {
        Ok(link) => link,
        Err(why) => {
            for (n, _) in calls {
                let _ = tx.send_blocking((n, Err(why.clone())));
            }
            return;
        }
    };
    for (n, (_, method, params)) in calls {
        let out = link.call(n as u64 + 1, method, params);
        if tx.send_blocking((n, out)).is_err() {
            break;
        }
    }
}

struct Link {
    tx: tokio::sync::mpsc::UnboundedSender<Command>,
    rx: std::sync::mpsc::Receiver<Event>,
}

impl Link {
    fn open(to: Connection) -> Result<Self, String> {
        let (tx, rx) = transport::start_peer();
        tx.send(Command::Connect(to)).map_err(|e| e.to_string())?;
        let link = Self { tx, rx };
        link.wait(DIAL, |event| match event {
            Event::Connected => Some(Ok(())),
            Event::Disconnected(why) => Some(Err(why)),
            _ => None,
        })?;
        Ok(link)
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value, String> {
        let method = method.to_owned();
        let sent = self.tx.send(Command::Rpc { id, method, params });
        sent.map_err(|e| e.to_string())?;
        self.wait(ANSWER, |event| match event {
            Event::Result { id: got, result } if got == id => Some(result),
            Event::Disconnected(why) => Some(Err(why)),
            _ => None,
        })
    }

    fn wait<T>(
        &self,
        limit: Duration,
        mut want: impl FnMut(Event) -> Option<Result<T, String>>,
    ) -> Result<T, String> {
        let until = Instant::now() + limit;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(event) => {
                    if let Some(out) = want(event) {
                        return out;
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err("timed out".to_owned()),
                Err(RecvTimeoutError::Disconnected) => return Err("disconnected".to_owned()),
            }
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Disconnect);
    }
}
#[cfg(test)]
pub(super) fn call_peer(
    url: String,
    profile: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    Link::open(Connection {
        url,
        profile: profile.into(),
        token: "synthetic".into(),
        ..Default::default()
    })?
    .call(1, method, params)
}

#[test]
fn a_peer_link_cannot_read_another_agents_turns() {
    let url = wings_protocol::remote_rpc::stub::serve(Box::new(|_, _| Value::Null));
    let reply = call_peer(
        url,
        "alpha",
        "session.active_list",
        serde_json::json!({"profile":"beta"}),
    );
    assert_eq!(
        reply.unwrap_err(),
        "Request profile does not match the connection"
    );
}
