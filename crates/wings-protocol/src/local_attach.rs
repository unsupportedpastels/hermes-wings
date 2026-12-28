//! A preflight for an independently operated server on this computer.
//! This is Remote token auth, never Desktop's managed Local or native IPC.
use crate::{
    api::{Command, Connection, Event},
    transport,
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};

type Result<T> = std::result::Result<T, &'static str>;
const ADDRESS: &str = "Enter 127.0.0.1 or [::1] and the port of your running server.";
const DENIED: &str = "The server denied access. Check its session token.";
const STATUS: &str = "The server did not return a valid gateway status.";
const CHAT: &str = "Could not open Hermes chat. Check the server and session token.";
const SLOW: &str = "The server did not respond in time. Check the port and retry.";

// A socket address, not a URL. Never consult DNS or substitute a different port.
fn target(address: &str, token: String) -> Result<Connection> {
    let socket: SocketAddr = address.parse().map_err(|_| ADDRESS)?;
    if socket.port() == 0
        || !matches!(
            socket.ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
        )
        || address.contains('%')
    {
        return Err(ADDRESS);
    }
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Enter a session token for this server, without spaces.");
    }
    Ok(Connection {
        url: format!("http://{socket}"),
        token,
        oauth: false,
        profile: "default".into(),
    })
}

#[derive(Default, Copy, Clone, Debug, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Cancelled,
    Failed(&'static str),
    /// The test socket is not the active workspace. Only its owner can mark it online.
    Verified,
}

/// One per dialog and owning window. Dropping the sender cancels the worker.
#[derive(Default)]
pub struct Setup {
    active: Option<(Arc<()>, oneshot::Sender<()>)>,
    state: State,
}

pub struct Attempt {
    id: Arc<()>,
    cancelled: oneshot::Receiver<()>,
    connection: Connection,
}

pub struct Completion(Arc<()>, Result<Connection>);

impl Setup {
    pub fn state(&self) -> State {
        self.state
    }

    /// Call only on explicit Connect, never on opening the dialog or editing fields.
    pub fn connect(&mut self, address: &str, token: String) -> Option<Attempt> {
        if self.active.is_some() {
            return None;
        }
        let connection = match target(address, token) {
            Ok(c) => c,
            Err(reason) => {
                self.state = State::Failed(reason);
                return None;
            }
        };
        let id = Arc::new(());
        let (stop, cancelled) = oneshot::channel();
        self.active = Some((id.clone(), stop));
        self.state = State::Checking;
        Some(Attempt {
            id,
            cancelled,
            connection,
        })
    }

    pub fn cancel(&mut self) {
        if self.active.take().is_some() {
            self.state = State::Cancelled;
        }
    }

    /// Consume once on the UI owner. A cancelled/superseded result has no effect.
    pub fn finish(&mut self, done: Completion) -> Option<Connection> {
        if !self
            .active
            .as_ref()
            .is_some_and(|(id, _)| Arc::ptr_eq(id, &done.0))
        {
            return None;
        }
        self.active = None;
        match done.1 {
            Ok(c) => {
                self.state = State::Verified;
                Some(c)
            }
            Err(reason) => {
                self.state = State::Failed(reason);
                None
            }
        }
    }
}

impl Attempt {
    /// Run on a Tokio worker; forward the opaque result to the originating Setup.
    pub async fn run(self) -> Completion {
        let c = self.connection;
        let result = tokio::select! {
            biased;
            _ = self.cancelled => Err("Connection cancelled."),
            result = async { status(&c).await?; chat(&c).await } => result,
        };
        Completion(self.id, result.map(|()| c))
    }
}

async fn status(c: &Connection) -> Result<()> {
    const LIMIT: usize = 64 * 1024;
    let client = reqwest::Client::builder()
        .user_agent(crate::http_proxy::WINGS_USER_AGENT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| STATUS)?;
    let mut token = reqwest::header::HeaderValue::from_str(&c.token).map_err(|_| DENIED)?;
    token.set_sensitive(true);
    let mut response = client
        .get(format!("{}/api/status", c.url))
        .header("X-Hermes-Session-Token", token)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                SLOW
            } else {
                "Cannot reach the server. Check that it is running on that port."
            }
        })?;
    match response.status().as_u16() {
        200 => (),
        401 | 403 => return Err(DENIED),
        _ => return Err(STATUS),
    }
    if response.content_length().is_some_and(|n| n > LIMIT as u64) {
        return Err(STATUS);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| if e.is_timeout() { SLOW } else { STATUS })?
    {
        if chunk.len() > LIMIT - data.len() {
            return Err(STATUS);
        }
        data.extend_from_slice(&chunk);
    }
    let body: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&data).map_err(|_| STATUS)?;
    match body.get("auth_required").map(|v| v.as_bool()) {
        None | Some(Some(false)) => Ok(()),
        Some(Some(true)) => Err("This server requires sign-in, not a session token."),
        Some(None) => Err(STATUS),
    }
}

// Reuse the real handshake. This isolated test channel owns no workspace, tools,
// or grants. Its sole command sender drops on success, error, timeout or cancel.
async fn chat(c: &Connection) -> Result<()> {
    let (wake, ready) = async_channel::bounded(1);
    let (tx, events) = transport::start(move || {
        let _ = wake.try_send(());
    });
    tx.send(Command::Connect(c.clone())).map_err(|_| CHAT)?;
    timeout(Duration::from_secs(30), async move {
        loop {
            ready.recv().await.map_err(|_| CHAT)?;
            for event in events.try_iter() {
                match event {
                    Event::Connected => return Ok(()),
                    Event::Disconnected(_) => return Err(CHAT),
                    _ => (),
                }
            }
        }
    })
    .await
    .unwrap_or(Err(SLOW))
}

#[cfg(test)]
mod tests;
