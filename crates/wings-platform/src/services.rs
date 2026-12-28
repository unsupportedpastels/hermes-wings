//! The broker between the app and its gateway connection. It is the only place where an agent's
//! `device.*` request can go: it takes them off the wire before the rest of the app sees one.
//!
//! ```ignore
//! let signal = services::Signal::default();
//! let pipes = transport::start(signal.waker());
//! let (tx, rx, services) = signal.wrap(pipes, wake_ui);
//! ```
//! Give the reducer the returned channels, including for Connect and Disconnect. On a wake read
//! [`Services::device`] even if `rx` is empty.
//!
//! Only the user may say yes. [`Services::answer`] and [`Services::allow_agent`] are for clicks
//! on the card and the switch the app itself draws, never for a command, a link, a page, a
//! plugin or anything a gateway sends.
mod broker;
mod device;
mod device_host;
mod device_ledger;
mod device_prefs;
mod device_run;
#[cfg(test)]
mod tests;
pub mod worker_sidecar;

pub use device_prefs::UserDeviceMode;

use broker::Broker;
use device::{Authority, Shared, lock};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use tokio::sync::{Notify, mpsc::unbounded_channel};
use wings_protocol::api::{Command, Event, Rx, Tx};

/// Whether gateways are told about this computer. Without an offer every request is refused.
const OFFERED: bool = true;

/// A number no other card, socket or command has.
fn identity() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What this computer offers an agent (Desktop's `UserDeviceDescriptor`).
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Facts {
    pub os: String,
    pub os_version: String,
    pub shell: String,
    pub shell_available: bool,
    pub computer_use: bool,
}

/// An agent that reached for this computer and waits for the user's answer.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceAsk {
    pub key: u64,
    /// The agent connection it came in on, 0 for the main one.
    pub slot: u64,
    /// The gateway it runs on.
    pub machine: String,
    /// `None` when the gateway did not say which agent it is.
    pub profile: Option<String>,
    pub session: String,
    /// What the agent says it wants to do. It can hold a command: show it on the card only.
    pub summary: String,
}

/// An agent that became allowed on this computer.
#[derive(Clone, PartialEq, Eq)]
pub struct Allowed {
    /// Goes up with each one.
    pub seq: u64,
    pub machine: String,
    /// `None` when the gateway did not say which agent it is.
    pub profile: Option<String>,
}

/// What the app shows about agents using this computer.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DeviceView {
    pub asks: Vec<DeviceAsk>,
    /// The connected gateway, when its agents can be let onto this computer.
    pub machine: Option<String>,
    /// The saved answers, by gateway and agent.
    pub answers: BTreeMap<(String, String), UserDeviceMode>,
    pub facts: Option<Facts>,
    /// The latest agents that became allowed, the newest last.
    pub allowed: Vec<Allowed>,
    /// Goes up each time an answer could not be saved.
    pub save_failures: u64,
}

enum Action {
    Answer(u64, bool),
    Allow(String, String, bool),
    LookUp,
}

pub struct Services {
    view: Arc<Mutex<DeviceView>>,
    actions: mpsc::Sender<Action>,
    signal: Signal,
    worker: Option<thread::JoinHandle<()>>,
}

impl Services {
    pub fn device(&self) -> DeviceView {
        let view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        view.clone()
    }

    fn post(&self, action: Action) {
        let _ = self.actions.send(action);
        self.signal.notify();
    }

    /// The user clicked Allow or Don't allow on the card of [`DeviceAsk::key`].
    pub fn answer(&self, key: u64, allow: bool) {
        self.post(Action::Answer(key, allow));
    }

    /// The user turned the switch of the agent `profile` on `machine`.
    pub fn allow_agent(&self, machine: &str, profile: &str, allow: bool) {
        self.post(Action::Allow(machine.into(), profile.into(), allow));
    }

    /// Finds out what this computer offers, for [`DeviceView::facts`]. Tells nobody.
    pub fn look_up(&self) {
        self.post(Action::LookUp);
    }

    /// Ends every command, then the broker, and waits for both.
    pub fn shutdown(&mut self) {
        self.signal.stopping.store(true, Ordering::Release);
        self.signal.notify();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The name answers are saved under for the gateway at `url`. `None` when its agents cannot be let
/// onto this computer: it is this computer, or its address is not encrypted.
pub fn gateway(url: &str) -> Option<String> {
    broker::machine(url)
}

/// The authorities in this process: one, outside tests.
static LIVE: Mutex<Vec<(Weak<Mutex<Authority>>, Signal)>> = Mutex::new(Vec::new());

fn each_live(act: impl Fn(&mut Authority)) {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for (shared, signal) in live.iter() {
        if let Some(shared) = shared.upgrade() {
            act(&mut lock(&shared));
            signal.notify();
        }
    }
}

/// The user signed out of the gateway at `url`: what its agents run here ends now.
pub fn signed_out(url: &str) {
    if let Some(machine) = broker::machine(url) {
        each_live(|authority| authority.sign_out(&machine));
    }
}

/// The saved connection to `url` was removed or points elsewhere now. Its agents' commands end
/// and their answers are forgotten.
pub fn connection_removed(url: &str) {
    if let Some(machine) = broker::machine(url) {
        each_live(|authority| authority.forget(&machine));
    }
}

/// The agent `profile` of the gateway at `url` was deleted or, with `renamed`, goes by that name
/// now. Without a `url` it is unknown whose agent it was, and every one of that name counts.
pub fn agent_gone(url: Option<&str>, profile: &str, renamed: Option<&str>) {
    let machine = url.map(broker::machine);
    // A gateway whose agents cannot come here has no answers.
    if !matches!(machine, Some(None)) {
        let machine = machine.flatten();
        each_live(|authority| authority.agent_gone(machine.as_deref(), profile, renamed));
    }
}

/// Every agent the gateway at `url` has now.
pub fn agents_listed(url: &str, profiles: &[String]) {
    if let Some(machine) = broker::machine(url).filter(|_| !profiles.is_empty()) {
        each_live(|authority| authority.agents_listed(&machine, profiles));
    }
}

/// The gateway and the commands wake the broker; it wakes the UI only after forwarding events or
/// when there is something new to show. No idle poll timer.
#[derive(Clone, Default)]
pub struct Signal {
    ready: Arc<Notify>,
    stopping: Arc<AtomicBool>,
    store: Option<PathBuf>,
}

impl Signal {
    /// Keeps the answers about this computer in `file` instead of the app's settings folder.
    pub fn with_store(file: PathBuf) -> Self {
        Self {
            store: Some(file),
            ..Self::default()
        }
    }

    fn notify(&self) {
        self.ready.notify_one();
    }

    pub fn waker(&self) -> impl Fn() + Send + Sync + 'static + use<> {
        let signal = self.clone();
        move || signal.notify()
    }

    pub fn wrap(
        self,
        (wire, incoming): (Tx, Rx),
        wake: impl Fn() + Send + 'static,
    ) -> (Tx, Rx, Services) {
        let (tx, mut outgoing) = unbounded_channel();
        let (events, rx) = mpsc::channel();
        let (actions, clicks) = mpsc::channel();
        let store = self.store.clone().or_else(device_prefs::default_path);
        let shared: Shared = Arc::new(Mutex::new(Authority::open(store)));
        {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|(shared, _)| shared.strong_count() > 0);
            live.push((Arc::downgrade(&shared), self.clone()));
        }
        let mut broker = Broker::new(wire, shared.clone(), self.clone());
        let view = Arc::new(Mutex::new(broker.view()));
        let shown = view.clone();
        let signal = self.clone();
        let worker = thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
                let _ = events.send(Event::Disconnected(
                    "Could not start local service broker".into(),
                ));
                wake();
                return;
            };
            let mut next: Option<(u64, Option<Command>)> = None;
            'broker: while !signal.stopping.load(Ordering::Acquire) {
                if !broker.drain(&mut outgoing, next.take()) {
                    break 'broker;
                }
                let mut redraw = false;
                let mut drained = false;
                for _ in 0..256 {
                    match incoming.try_recv() {
                        Ok(event) => {
                            if let Some(event) = broker.consume(event) {
                                if events.send(event).is_err() {
                                    break 'broker;
                                }
                                redraw = true;
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            drained = true;
                            break;
                        }
                        Err(_) => break 'broker,
                    }
                }
                // Cancellations and disconnects come before what the user clicked.
                if drained {
                    while let Ok(action) = clicks.try_recv() {
                        broker.act(action);
                    }
                }
                broker.offer(OFFERED);
                let now = broker.view();
                {
                    let mut current = shown.lock().unwrap_or_else(|e| e.into_inner());
                    if *current != now {
                        *current = now;
                        redraw = true;
                    }
                }
                if redraw {
                    wake();
                }
                if !drained {
                    continue;
                }
                next = rt.block_on(async {
                    tokio::select! {
                        cmd = broker.receive(&mut outgoing) => Some(cmd),
                        _ = signal.ready.notified() => None,
                    }
                });
            }
            // Before anything else goes: nothing an agent started may outlive the app.
            lock(&shared).end_all();
            drop(broker);
            *shown.lock().unwrap_or_else(|e| e.into_inner()) = DeviceView::default();
        });
        (
            tx,
            rx,
            Services {
                view,
                actions,
                signal: self,
                worker: Some(worker),
            },
        )
    }
}
