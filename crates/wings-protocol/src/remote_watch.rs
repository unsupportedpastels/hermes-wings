//! Hears from a machine the window is not connected to which of its agents wait for the user.
//!
//! One socket per machine stays open. Each agent is asked once with `session.active_list`, then
//! again when the machine says that something of it changed, and at the pace of the recheck while
//! a turn of it runs or waits, exactly as on the connected machine.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::tungstenite::Message;

use crate::api::Connection;
use crate::core::active_sessions::SESSION_ACTIVE_LIST_METHOD;
use crate::core::elsewhere::{Elsewhere, Pace, Signal, unix_now};
use crate::http_proxy::run_on_pool;

const DIAL: Duration = Duration::from_secs(20);
/// A machine that owes an answer this long is dialed anew.
const ANSWER: Duration = Duration::from_secs(60);

/// Requests and bytes of one connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    pub asked: usize,
    pub received: usize,
}

/// What a machine said, after each answer.
#[derive(Clone, Debug, Default)]
pub struct Heard {
    /// Every signal with its agent, the most urgent first.
    pub signals: Vec<(String, Signal)>,
    pub traffic: Traffic,
}

/// How often to ask; see [`Pace`].
#[derive(Clone, Copy, Debug)]
pub struct Tempo {
    pub gap: Duration,
    pub recheck: Duration,
    pub round: Duration,
}

type Lost = &'static str;
const CLOSED: Lost = "The machine closed the connection";
const LATE: Lost = "The machine did not answer in time";

/// Listens to `conn`'s machine until the connection ends, `agents` is dropped or the future is.
///
/// `agents` names the machine's agents, now and whenever they change. `known` holds what an
/// earlier connection heard, so that a waiting time survives a reconnect; it is handed back.
pub async fn listen(
    conn: Connection,
    mut known: Elsewhere,
    agents: UnboundedReceiver<Vec<String>>,
    tempo: Tempo,
    heard: impl Fn(Heard) + Send + 'static,
) -> (Elsewhere, Result<(), String>) {
    let done = run_on_pool(async move {
        let end = follow(conn, &mut known, agents, tempo, heard).await;
        (known, end.map_err(str::to_owned))
    });
    done.await
        .unwrap_or_else(|e| (Elsewhere::default(), Err(e.to_string())))
}

async fn follow(
    conn: Connection,
    known: &mut Elsewhere,
    mut agents: UnboundedReceiver<Vec<String>>,
    tempo: Tempo,
    heard: impl Fn(Heard) + Send,
) -> Result<(), Lost> {
    let url = conn.url.clone();
    let dialed = tokio::time::timeout(DIAL, crate::transport::dial_socket(conn));
    let mut socket = dialed.await.map_err(|_| LATE)??;
    known.restart(&url);
    let mut names: Vec<String> = Vec::new();
    let mut waiting: HashMap<u64, String> = HashMap::new();
    let (mut next, mut pushes, mut traffic) = (0_u64, false, Traffic::default());
    let mut round = Instant::now();
    let mut answered = Instant::now();
    let mut refused: HashSet<String> = HashSet::new();
    loop {
        let pace = Pace {
            now: Instant::now(),
            gap: tempo.gap,
            recheck: tempo.recheck,
            round: tempo.round,
        };
        if !pushes && round.elapsed() >= tempo.round {
            known.restart(&url);
            waiting.clear();
            round = Instant::now();
        }
        if waiting.is_empty() {
            answered = Instant::now();
        } else if answered.elapsed() >= ANSWER {
            return Err(LATE);
        }
        let all = names.iter().map(String::as_str);
        for agent in known.take_due(all, pace, |_| false) {
            if refused.contains(&agent) {
                known.settle(&agent);
                continue;
            }
            next += 1;
            let ask = json!({"jsonrpc": "2.0", "id": next,
                "method": SESSION_ACTIVE_LIST_METHOD, "params": {"profile": agent}});
            let sent = socket.send(Message::text(ask.to_string())).await;
            sent.map_err(|_| CLOSED)?;
            traffic.asked += 1;
            waiting.insert(next, agent);
        }
        tokio::select! {
            named = agents.recv() => match named {
                Some(named) => names = named,
                None => {
                    let _ = socket.close(None).await;
                    return Ok(());
                }
            },
            () = tokio::time::sleep(known.rest(pace)) => {}
            message = socket.next() => {
                let Some(Ok(message)) = message else {
                    return Err(CLOSED);
                };
                let body: Value = match &message {
                    Message::Text(text) => serde_json::from_str(text.as_str()),
                    Message::Binary(bytes) => serde_json::from_slice(bytes),
                    _ => continue,
                }
                .unwrap_or_default();
                traffic.received += message.len();
                let params = &body["params"];
                if params["type"] == "sessions.changed" {
                    pushes = true;
                    known.note(&params["payload"]);
                }
                let Some(agent) = body["id"].as_u64().and_then(|id| waiting.remove(&id)) else {
                    continue;
                };
                answered = Instant::now();
                known.settle(&agent);
                if body["error"].is_null() {
                    known.apply(&agent, &body["result"], unix_now());
                } else {
                    // Asking again would only be refused again.
                    refused.insert(agent);
                }
                let signals = known.by_agent();
                heard(Heard { signals, traffic });
            }
        }
    }
}

#[cfg(test)]
#[path = "remote_watch_tests.rs"]
mod tests;
