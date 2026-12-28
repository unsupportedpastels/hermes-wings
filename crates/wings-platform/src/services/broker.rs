//! Follows each connection on the wire. Every agent has a command stream of its own (a fork); all
//! of them, and every click, meet on this one thread.
use super::device::{Binding, Shared, Socket, lock};
use super::device_host::Host;
use super::{Action, DeviceView, Signal, identity};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::poll_fn;
use std::sync::Arc;
use std::task::Poll;
use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError, unbounded_channel};
use url::Host as UrlHost;
use wings_protocol::api::{Command, Connection, Event, Tx};
use wings_protocol::credentials::runtime_oauth;

type Commands = UnboundedReceiver<Command>;
type Input = (u64, Option<Command>);

/// The gateway at `url` by one name, however its address is written. `None` unless its agents may
/// be let onto this computer: it has to be another machine, reached over an encrypted address, or
/// anyone on the way could send commands.
pub(super) fn machine(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "https" | "wss") {
        return None;
    }
    let here = match url.host()? {
        UrlHost::Domain(name) => {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        UrlHost::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        UrlHost::Ipv6(ip) => {
            let mapped = ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback());
            ip.is_loopback() || ip.is_unspecified() || mapped
        }
    };
    if here {
        return None;
    }
    let port = url
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/api/ws").unwrap_or(path);
    Some(format!("https://{}{port}{path}", url.host_str()?))
}

fn hashed(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The gateway and account `c` is for. An account that is not known by name is known by its key,
/// so a new key counts as somebody else.
fn binding(c: &Connection) -> Option<Binding> {
    let key = hashed(&c.token);
    let own = |url: &str| runtime_oauth(url).filter(|t| c.oauth && t.access_token == c.token);
    let base = machine(&c.url)?;
    let known = own(&c.url).or_else(|| own(&base));
    let known = known.filter(|t| !t.user_id.is_empty());
    let identity = known.map_or_else(
        || format!("key:{key}"),
        |t| format!("user:{}:{}", t.provider, t.user_id),
    );
    Some(Binding {
        machine: base,
        identity,
        key,
    })
}

struct Link {
    socket: Socket,
    // Each queued Connect produces a Connecting event. Placeholders stand for superseded dials,
    // so a late handshake cannot be taken for the next one.
    dials: VecDeque<Option<Connection>>,
    connecting: Option<Connection>,
    /// What the gateway said it can do.
    caps: Value,
    /// The offer as last sent.
    offered: Value,
    /// Offers whose answer is still due.
    unanswered: HashSet<u64>,
    /// Stops whose answer is still due, with their chat.
    stops: HashMap<u64, String>,
}

impl Link {
    fn new(tx: Tx, slot: u64) -> Self {
        Self {
            socket: Socket {
                id: identity(),
                slot,
                tx,
                binding: None,
                offered: false,
            },
            dials: VecDeque::new(),
            connecting: None,
            caps: Value::Null,
            offered: Value::Null,
            unanswered: HashSet::new(),
            stops: HashMap::new(),
        }
    }

    /// The socket is gone. The next one shares nothing with it.
    fn close(&mut self, shared: &Shared) {
        lock(shared).closed(self.socket.id);
        let tx = self.socket.tx.clone();
        let dials = std::mem::take(&mut self.dials);
        *self = Self::new(tx, self.socket.slot);
        self.dials = dials;
    }

    fn observe(&mut self, cmd: &Command, shared: &Shared) {
        let dial = match cmd {
            Command::Connect(c) => Some(c),
            Command::Disconnect => None,
            Command::Rpc { id, method, params }
                if matches!(method.as_str(), "session.interrupt" | "prompt.cancel") =>
            {
                if let Some(session) = params["session_id"].as_str() {
                    lock(shared).stopping(self.socket.id, session);
                    self.stops.insert(*id, session.to_owned());
                }
                return;
            }
            _ => return,
        };
        self.close(shared);
        self.dials.make_contiguous().fill(None);
        if let Some(c) = dial {
            self.dials.push_back(Some(c.clone()));
        }
    }

    /// Passes the event on, unless it was about this computer.
    fn consume(&mut self, event: Event, shared: &Shared, signal: &Signal) -> Option<Event> {
        match &event {
            Event::Connecting(_) => self.connecting = self.dials.pop_front().flatten(),
            Event::Connected => {
                self.socket.binding = self.connecting.take().as_ref().and_then(binding);
            }
            Event::Disconnected(_) => self.close(shared),
            Event::Result { id, .. } if self.unanswered.remove(id) => return None,
            Event::Result { id, .. } => {
                if let Some(session) = self.stops.remove(id) {
                    lock(shared).stopped(self.socket.id, &session);
                }
            }
            Event::Notification { method, params } if method == "native.capabilities" => {
                self.caps = params.clone();
            }
            Event::Notification { method, params }
                if method == "event" && params["type"] == "request.cancel" =>
            {
                lock(shared).withdrawn(self.socket.id, &params["payload"]["id"]);
            }
            Event::Request { method, .. } if method.starts_with("device.") => {
                let Event::Request { id, method, params } = event else {
                    return None;
                };
                let wake = signal.waker();
                let mut authority = lock(shared);
                authority.request(shared, &self.socket, id, &method, params, wake);
                return None;
            }
            _ => {}
        }
        Some(event)
    }

    /// Whether this gateway can be offered this computer at all. One that cannot name the agent
    /// of a chat is not.
    fn can_offer(&self) -> bool {
        self.caps["device_bridge"] == true && self.caps["device_bridge_profiles"] == true
    }
}

struct Fork {
    link: Link,
    commands: Commands,
}

pub(super) struct Broker {
    root: Link,
    forks: BTreeMap<u64, Fork>,
    shared: Shared,
    signal: Signal,
    looking: bool,
}

impl Broker {
    pub(super) fn new(wire: Tx, shared: Shared, signal: Signal) -> Self {
        Self {
            root: Link::new(wire, 0),
            forks: BTreeMap::new(),
            shared,
            signal,
            looking: false,
        }
    }

    pub(super) fn consume(&mut self, event: Event) -> Option<Event> {
        let Event::Agent { slot, event } = event else {
            return self.root.consume(event, &self.shared, &self.signal);
        };
        let rest = match self.forks.get_mut(&slot) {
            Some(fork) => fork.link.consume(*event, &self.shared, &self.signal)?,
            // Its stream has ended: nobody is left to answer.
            None if matches!(&*event, Event::Request { method, .. } if method.starts_with("device.")) =>
            {
                return None;
            }
            None => *event,
        };
        Some(Event::Agent {
            slot,
            event: Box::new(rest),
        })
    }

    pub(super) fn act(&mut self, action: Action) {
        if matches!(action, Action::LookUp) {
            return self.look_up();
        }
        let mut authority = lock(&self.shared);
        match action {
            Action::LookUp => {}
            Action::Answer(key, allow) => authority.answer(key, allow),
            Action::Allow(machine, profile, allow) => {
                authority.choose(&machine, &profile, allow);
            }
        }
    }

    /// Looks this computer up once, when a gateway could first be offered it.
    fn look_up(&mut self) {
        if std::mem::replace(&mut self.looking, true) {
            return;
        }
        let (weak, signal) = (Arc::downgrade(&self.shared), self.signal.clone());
        std::thread::spawn(move || {
            let host = Host::detect();
            if let Some(shared) = weak.upgrade() {
                lock(&shared).host = host.map(Arc::new);
            }
            signal.notify();
        });
    }

    /// Tells each gateway about this computer when its agents may ask for it, again when an
    /// answer changed, and takes it back when they may not (Desktop `userDeviceDeclaration`).
    pub(super) fn offer(&mut self, on: bool) {
        if !on {
            return;
        }
        let links = || std::iter::once(&self.root).chain(self.forks.values().map(|f| &f.link));
        if links().any(|link| link.can_offer() && link.socket.binding.is_some()) {
            self.look_up();
        }
        let mut authority = lock(&self.shared);
        let host = authority.host.clone();
        let device = host.as_ref().and_then(|_| authority.prefs.device_id());
        let forks = self.forks.values_mut().map(|f| &mut f.link);
        for link in std::iter::once(&mut self.root).chain(forks) {
            let binding = link.socket.binding.as_ref();
            let binding = binding.filter(|b| link.can_offer() && authority.serves(Some(b)));
            let offer = match (binding, &host, &device) {
                (Some(binding), Some(host), Some(device)) => {
                    let mut offer = host.descriptor.clone();
                    offer["device_id"] = json!(device);
                    offer["mode"] = json!("always");
                    offer["off_profiles"] = json!(authority.prefs.off_profiles(&binding.machine));
                    if link.caps["device_bridge_connections"] == true {
                        let id = hashed(&binding.machine);
                        offer["connection_id"] = json!(format!("wings-{}", &id[..16]));
                    }
                    offer
                }
                _ => Value::Null,
            };
            if offer == link.offered {
                continue;
            }
            link.socket.offered = !offer.is_null();
            link.offered = offer.clone();
            // Far above the numbers the app counts up from.
            let id = 9_007_199_254_738_002 - identity();
            link.unanswered.insert(id);
            let _ = link.socket.tx.send(Command::Rpc {
                id,
                method: "client.capabilities".into(),
                params: json!({"device": offer}),
            });
        }
    }

    pub(super) fn view(&self) -> DeviceView {
        let authority = lock(&self.shared);
        let binding = self.root.socket.binding.as_ref();
        let machine = binding.filter(|b| self.root.can_offer() && authority.serves(Some(b)));
        let machine = machine.map(|b| b.machine.clone());
        DeviceView {
            asks: authority.asks(),
            machine,
            answers: authority.prefs.answers(),
            facts: authority.host.as_ref().map(|host| host.facts()),
            allowed: authority.allowed.clone(),
            save_failures: authority.save_failures,
        }
    }

    pub(super) async fn receive(&mut self, root: &mut Commands) -> Input {
        poll_fn(|cx| {
            if let Poll::Ready(cmd) = root.poll_recv(cx) {
                return Poll::Ready((0, cmd));
            }
            for (&slot, fork) in &mut self.forks {
                if let Poll::Ready(cmd) = fork.commands.poll_recv(cx) {
                    return Poll::Ready((slot, cmd));
                }
            }
            Poll::Pending
        })
        .await
    }

    fn primary(&mut self, cmd: Command) -> bool {
        let cmd = match cmd {
            Command::Fork { slot, commands } => {
                if slot == 0 || self.forks.contains_key(&slot) {
                    return true;
                }
                let (tx, rx) = unbounded_channel();
                let link = Link::new(tx, slot);
                self.forks.insert(slot, Fork { link, commands });
                Command::Fork { slot, commands: rx }
            }
            cmd => {
                self.root.observe(&cmd, &self.shared);
                match &cmd {
                    Command::Connect(c) => lock(&self.shared).dial(binding(c), &c.token),
                    Command::Disconnect => {
                        lock(&self.shared).dial(None, "");
                        for (_, mut fork) in std::mem::take(&mut self.forks) {
                            fork.link.close(&self.shared);
                        }
                    }
                    _ => {}
                }
                cmd
            }
        };
        self.root.socket.tx.send(cmd).is_ok()
    }

    /// Forwards what the app sent. `false` when the app is gone.
    pub(super) fn drain(&mut self, root: &mut Commands, mut next: Option<Input>) -> bool {
        if let Some((0, cmd)) = next.take_if(|(slot, _)| *slot == 0) {
            let sent = cmd.is_some_and(|cmd| self.primary(cmd));
            if !sent {
                return false;
            }
        }
        loop {
            match root.try_recv() {
                Ok(cmd) => {
                    if !self.primary(cmd) {
                        return false;
                    }
                }
                Err(TryRecvError::Disconnected) => return false,
                Err(TryRecvError::Empty) => break,
            }
        }
        // A disconnect of the main connection went first, whatever an agent's stream still holds.
        let shared = &self.shared;
        self.forks.retain(|slot, fork| {
            let mut first = next.take_if(|(from, _)| from == slot).map(|(_, cmd)| cmd);
            loop {
                let cmd = match first.take() {
                    Some(cmd) => cmd,
                    None => match fork.commands.try_recv() {
                        Ok(cmd) => Some(cmd),
                        Err(TryRecvError::Disconnected) => None,
                        Err(TryRecvError::Empty) => return true,
                    },
                };
                if let Some(cmd) = &cmd {
                    fork.link.observe(cmd, shared);
                }
                if cmd.is_none_or(|cmd| fork.link.socket.tx.send(cmd).is_err()) {
                    fork.link.close(shared);
                    return false;
                }
            }
        });
        true
    }

    #[cfg(test)]
    pub(super) fn host_is(&mut self, host: Host) {
        self.looking = true;
        lock(&self.shared).host = Some(Arc::new(host));
    }
}

#[cfg(test)]
#[path = "broker_tests.rs"]
mod tests;
