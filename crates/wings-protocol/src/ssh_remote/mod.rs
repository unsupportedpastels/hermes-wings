//! Machines reached over SSH.
//!
//! Each open machine has one loopback address here that Wings holds for as long
//! as it runs, so the address never changes and no other program can take it
//! over between reconnects. Connecting to it is what a gateway connection does
//! anyway: [`ready`] runs before every WebSocket dial and brings the tunnel up,
//! or finds it still working. Reconnecting with backoff, waking after sleep and
//! sharing one connection between windows therefore work as for any gateway.

mod attach;
mod auth;
mod leftovers;
mod run;
mod serve;
mod settings;
mod target;

pub(crate) use auth::{cache_identity, http_auth, machine_id, signs, ws_auth};
pub use leftovers::clean_leftovers;
pub use settings::SshSettings;
pub use target::{Failure, SshTarget, base_options, classify, quote, ssh_binary};

use run::{Limits, Link};
use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::TcpStream;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{OwnedMutexGuard, watch};
use tokio::time::{Instant, timeout};
use url::Url;

const CANCELLED: &str = "Disconnected";
const KEEP_ALIVE: Duration = Duration::from_secs(60);
const QUIT_WAIT: Duration = Duration::from_secs(6);

/// A saved SSH machine to open.
#[derive(Clone)]
pub struct Machine {
    pub id: String,
    /// Shown wherever the machine is named.
    pub label: String,
    pub target: SshTarget,
    /// The failure kind when the settings are not fit for `ssh`.
    pub refused: Option<&'static str>,
    /// The profile there; blank for the default one.
    pub profile: String,
    /// 32 hex digits that mark what this app owns on the other machine.
    pub owner: String,
    /// Words for a failure.
    pub text: fn(&SshTarget, &Failure) -> String,
    /// Asked before each new login, so a changed setting counts at once.
    pub settings: Arc<dyn Fn() -> SshSettings + Send + Sync>,
}
impl Machine {
    fn same_place(&self, other: &Self) -> bool {
        let key = |m: &Self| (m.target.clone(), m.refused, m.profile.clone());
        key(self) == key(other)
    }
}

#[derive(Clone)]
enum Login {
    Tickets(attach::Tickets),
    /// The private server's session token.
    Token(String),
}
struct Tunnel {
    link: Arc<Link>,
    port: u16,
    remote: String,
    login: Login,
    /// Which gateway answers there; blank for a private server.
    instance: String,
    checked: Mutex<Instant>,
    limits: Limits,
    forwards: Mutex<HashMap<u16, u16>>,
}
impl Tunnel {
    /// Any HTTP answer proves the whole path, whatever its status.
    async fn answers(&self) -> bool {
        let ask = async {
            let mut io = TcpStream::connect(("127.0.0.1", self.port)).await.ok()?;
            let head = format!(
                "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                self.port
            );
            io.write_all(head.as_bytes()).await.ok()?;
            let mut got = [0u8; 5];
            io.read_exact(&mut got).await.ok()?;
            (&got == b"HTTP/").then_some(())
        };
        let ok = matches!(timeout(self.limits.health, ask).await, Ok(Some(())));
        if ok {
            *lock(&self.checked) = Instant::now();
        }
        ok
    }
    async fn works(&self) -> bool {
        let checked = *lock(&self.checked);
        checked.elapsed() < self.limits.fresh || self.answers().await
    }
}

struct Entry {
    /// The address held here.
    port: u16,
    machine: Mutex<Machine>,
    tunnel: Mutex<Option<Arc<Tunnel>>>,
    /// One connect at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Changes when the machine is left; whatever is running then stops.
    epoch: watch::Sender<u64>,
    /// The last failure's text and whether to retry by itself.
    failure: Mutex<Option<(String, bool)>>,
    /// The private server's token, kept so a reconnect finds it again.
    private: Mutex<Option<String>>,
    limits: Limits,
    shared: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
static ENTRIES: Mutex<Vec<Arc<Entry>>> = Mutex::new(Vec::new());
static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

fn runtime() -> std::io::Result<Handle> {
    let mut slot = lock(&RUNTIME);
    if let Some(rt) = slot.as_ref() {
        return Ok(rt.handle().clone());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("wings-ssh")
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();
    *slot = Some(rt);
    Ok(handle)
}

fn find(url: &str) -> Option<Arc<Entry>> {
    if lock(&ENTRIES).is_empty() {
        return None;
    }
    let url = Url::parse(url.trim()).ok()?;
    let here = matches!(url.scheme(), "http" | "ws") && url.host_str() == Some("127.0.0.1");
    let port = url.port().filter(|_| here)?;
    lock(&ENTRIES).iter().find(|e| e.port == port).cloned()
}
fn origin(entry: &Entry) -> String {
    format!("http://127.0.0.1:{}", entry.port)
}

/// The machine `url` leads to, when it is an SSH one: its id and name.
pub fn machine_at(url: &str) -> Option<(String, String)> {
    let entry = find(url)?;
    let m = lock(&entry.machine);
    Some((m.id.clone(), m.label.clone()))
}
pub fn is_ssh(url: &str) -> bool {
    find(url).is_some()
}
/// 32 hex digits that name what `install` owns on `machine`.
pub fn owner_for(install: &str, machine: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(format!("{install}\n{machine}"));
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Reserves the address for `machine`. Nothing connects until it is dialed.
pub fn open(machine: Machine) -> std::io::Result<String> {
    open_with(machine, Limits::default(), cfg!(unix))
}
fn open_with(machine: Machine, limits: Limits, shared: bool) -> std::io::Result<String> {
    let rt = runtime()?;
    let mut entries = lock(&ENTRIES);
    let known = entries.iter().find(|e| lock(&e.machine).id == machine.id);
    if let Some(entry) = known.cloned() {
        drop(entries);
        if !lock(&entry.machine).same_place(&machine) {
            leave(&entry, &rt);
        }
        *lock(&entry.machine) = machine;
        return Ok(origin(&entry));
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let entry = Arc::new(Entry {
        port: listener.local_addr()?.port(),
        machine: Mutex::new(machine),
        tunnel: Mutex::default(),
        gate: Arc::default(),
        epoch: watch::Sender::new(0),
        failure: Mutex::default(),
        private: Mutex::default(),
        limits,
        shared,
    });
    let _in_runtime = rt.enter();
    let listener = tokio::net::TcpListener::from_std(listener)?;
    rt.spawn(relay(listener, Arc::clone(&entry)));
    entries.push(Arc::clone(&entry));
    Ok(origin(&entry))
}

/// Passes connections on to the tunnel. Without one they end at once.
async fn relay(listener: tokio::net::TcpListener, entry: Arc<Entry>) {
    loop {
        let Ok((mut near, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some(port) = lock(&entry.tunnel).as_ref().map(|t| t.port) else {
            continue;
        };
        let mut epoch = entry.epoch.subscribe();
        tokio::spawn(async move {
            let pass = async {
                let mut far = TcpStream::connect(("127.0.0.1", port)).await?;
                let _ = (near.set_nodelay(true), far.set_nodelay(true));
                copy_bidirectional(&mut near, &mut far).await
            };
            tokio::select! {
                _ = pass => {}
                _ = epoch.changed() => {}
            }
        });
    }
}

struct Job<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Brings the tunnel behind `url` up, or confirms it still works. Other
/// addresses are ready at once. Dropping the future stops the attempt.
pub(crate) async fn ready(url: &str) -> Result<(), String> {
    let Some(entry) = find(url) else {
        return Ok(());
    };
    let rt = runtime().map_err(|e| e.to_string())?;
    let mut epoch = entry.epoch.subscribe();
    let now = *epoch.borrow_and_update();
    let mut job = Job(rt.spawn(bring_up(Arc::clone(&entry), now)));
    tokio::select! {
        done = &mut job.0 => done.unwrap_or_else(|_| Err(CANCELLED.into())),
        _ = epoch.changed() => Err(CANCELLED.into()),
    }
}

/// Opens the connection behind `url` for a read outside the main connection; call it from a
/// worker thread. Every other address is ready as it is.
pub fn ready_blocking(url: &str) -> Result<(), String> {
    if !is_ssh(url) {
        return Ok(());
    }
    runtime().map_err(|e| e.to_string())?.block_on(ready(url))
}

/// Returns the target port when `raw_url` is an HTTP(S) loopback URL (`localhost`,
/// `127.0.0.1`, `0.0.0.0`, or `::1`), matching Desktop `electron/preview-reach.ts:62-84`.
pub fn loopback_port(raw_url: &str) -> Option<u16> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim_matches(['[', ']']);
    let loopback =
        host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "0.0.0.0" | "::1");
    loopback
        .then(|| parsed.port_or_known_default())
        .flatten()
        .filter(|&p| p > 0)
}

/// Rewrites `raw_url` onto `http://127.0.0.1:<local_port>`, preserving path, query, and hash
/// (`electron/preview-reach.ts:88-99`).
pub fn rewrite_loopback_url(raw_url: &str, local_port: u16) -> Option<String> {
    if local_port == 0 {
        return None;
    }
    let mut parsed = url::Url::parse(raw_url.trim()).ok()?;
    parsed.set_scheme("http").ok()?;
    parsed.set_host(Some("127.0.0.1")).ok()?;
    parsed.set_port(Some(local_port)).ok()?;
    Some(parsed.into())
}

/// Reuses or opens a local→remote loopback forward for `remote_port` on the active SSH tunnel
/// behind `gateway_url`. Returns `None` when not SSH, not connected, or forwarding fails.
pub fn forward_loopback_blocking(gateway_url: &str, remote_port: u16) -> Option<u16> {
    if remote_port == 0 || !is_ssh(gateway_url) {
        return None;
    }
    let entry = find(gateway_url)?;
    let tunnel = lock(&entry.tunnel).clone()?;
    if let Some(&port) = lock(&tunnel.forwards).get(&remote_port) {
        return Some(port);
    }
    let remote = format!("127.0.0.1:{remote_port}");
    let rt = runtime().ok()?;
    let link = Arc::clone(&tunnel.link);
    let port = rt
        .block_on(async move { link.forward(&remote).await })
        .ok()?;
    let mut forwards = lock(&tunnel.forwards);
    if let Some(&existing) = forwards.get(&remote_port) {
        let cancel_link = Arc::clone(&tunnel.link);
        let cancel_remote = format!("127.0.0.1:{remote_port}");
        rt.spawn(async move { cancel_link.unforward(port, &cancel_remote).await });
        return Some(existing);
    }
    forwards.insert(remote_port, port);
    Some(port)
}

/// One attempt to connect. The private server there outlives the command that
/// started it, so an attempt that is cancelled at any point must stop it.
struct Attempt {
    /// Held until that is done: the next attempt must not find it half gone.
    gate: Option<OwnedMutexGuard<()>>,
    link: Option<Arc<Link>>,
    owner: String,
    token: Option<String>,
}
impl Drop for Attempt {
    fn drop(&mut self) {
        let (gate, link, token) = (self.gate.take(), self.link.take(), self.token.take());
        if let (Some(link), Some(token)) = (link, token) {
            let owner = std::mem::take(&mut self.owner);
            tokio::spawn(async move {
                serve::stop(&link, &owner, &token).await;
                drop((link, gate));
            });
        }
    }
}

async fn bring_up(entry: Arc<Entry>, now: u64) -> Result<(), String> {
    let gate = Arc::clone(&entry.gate).lock_owned().await;
    let left = || *entry.epoch.borrow() != now;
    if left() {
        return Err(CANCELLED.into());
    }
    let before = lock(&entry.tunnel).clone();
    if let Some(t) = &before
        && t.works().await
    {
        return Ok(());
    }
    lock(&entry.tunnel).take();
    let machine = lock(&entry.machine).clone();
    let mut attempt = Attempt {
        gate: Some(gate),
        link: None,
        owner: machine.owner.clone(),
        token: lock(&entry.private).clone(),
    };
    let made = connect(&entry, &machine, before, &mut attempt).await;
    let mut slot = lock(&entry.tunnel);
    if left() {
        return Err(CANCELLED.into());
    }
    // Not cancelled: a failed connect has cleaned up after itself, and a server
    // from before may still work for the next attempt.
    attempt.link = None;
    match made {
        Ok(tunnel) => {
            let tunnel = Arc::new(tunnel);
            let weak = Arc::downgrade(&tunnel);
            tokio::spawn(run::repeat(KEEP_ALIVE, move || {
                let tunnel = weak.upgrade();
                async move {
                    match tunnel {
                        Some(t) => t.link.touch().await,
                        None => return false,
                    }
                    true
                }
            }));
            *slot = Some(tunnel);
            *lock(&entry.failure) = None;
            Ok(())
        }
        Err(f) => {
            let text = (machine.text)(&machine.target, &f);
            *lock(&entry.failure) = Some((text.clone(), f.retryable()));
            Err(text)
        }
    }
}

async fn connect(
    entry: &Entry,
    machine: &Machine,
    before: Option<Arc<Tunnel>>,
    attempt: &mut Attempt,
) -> Result<Tunnel, Failure> {
    if let Some(kind) = machine.refused {
        return Err(Failure::new(kind, ""));
    }
    let profile = attach::profile_arg(&machine.profile)?;
    // A gateway that restarted needs a new forward, not a new login: that
    // could mean touching a hardware key again.
    let mut kept = None;
    if let Some(t) = before
        && t.link.alive().await
    {
        t.link.unforward(t.port, &t.remote).await;
        kept = Some(Arc::clone(&t.link));
    }
    let link = match kept {
        Some(link) => link,
        None => {
            let set = (machine.settings)();
            let ssh = set.ssh.map_err(|kind| Failure::new(kind, ""))?;
            let limits = Limits {
                connect: set.connect.unwrap_or(entry.limits.connect),
                forward: set.forward.unwrap_or(entry.limits.forward),
                ..entry.limits
            };
            let link = Link::new(ssh, machine.target.clone(), entry.shared, limits)?;
            link.open().await?;
            Arc::new(link)
        }
    };
    attempt.link = Some(Arc::clone(&link));
    let until = Instant::now() + entry.limits.total;
    let at = attach::find(&link, &machine.target.hermes_path).await?;
    serve::check_update(&link, &at).await?;
    let (remote, login, port, instance) = if attach::probe(&link, &at.hermes).await? {
        let gateway = attach::attach(&link, &at.hermes, &profile, until).await?;
        let port = link.forward(&gateway.remote).await?;
        let tickets = attach::tickets(&link, &at.hermes, &profile, &gateway.instance).await?;
        (
            gateway.remote,
            Login::Tickets(tickets),
            port,
            gateway.instance,
        )
    } else {
        let token = lock(&entry.private)
            .get_or_insert_with(|| {
                let word = || format!("{:032x}", rand::random::<u128>());
                word() + &word()
            })
            .clone();
        attempt.token = Some(token.clone());
        let there = serve::start(&link, &at, &profile, &machine.owner, &token).await?;
        let remote = format!("127.0.0.1:{there}");
        match link.forward(&remote).await {
            Ok(port) => (remote, Login::Token(token), port, String::new()),
            Err(e) => {
                serve::stop(&link, &machine.owner, &token).await;
                return Err(e);
            }
        }
    };
    let tunnel = Tunnel {
        link,
        port,
        remote,
        login,
        instance,
        checked: Mutex::new(Instant::now()),
        limits: entry.limits,
        forwards: Mutex::new(HashMap::new()),
    };
    // The forward opens even when the server there forbids forwarding.
    if tunnel.answers().await {
        Ok(tunnel)
    } else {
        if let Login::Token(token) = &tunnel.login {
            serve::stop(&tunnel.link, &machine.owner, token).await;
        }
        Err(Failure::new("gateway-silent", ""))
    }
}

/// Stops everything of `entry`. The gateway there keeps running; only a
/// private server that this app started ends.
fn leave(entry: &Arc<Entry>, rt: &Handle) -> Option<tokio::task::JoinHandle<()>> {
    entry.epoch.send_modify(|n| *n += 1);
    let tunnel = lock(&entry.tunnel).take();
    let started = lock(&entry.private).take();
    *lock(&entry.failure) = None;
    if tunnel.is_none() && started.is_none() {
        return None;
    }
    let (owner, entry) = (lock(&entry.machine).owner.clone(), Arc::clone(entry));
    Some(rt.spawn(async move {
        // An attempt that is still ending releases this first, with its server.
        let _one = entry.gate.lock().await;
        if let Some(t) = tunnel
            && let Some(token) = started
        {
            serve::stop(&t.link, &owner, &token).await;
        }
    }))
}

/// Ends every SSH connection except the one behind `url`.
pub fn keep_only(url: Option<&str>) {
    let keep = url.and_then(find).map(|e| e.port);
    let entries = lock(&ENTRIES).clone();
    if entries.is_empty() {
        return;
    }
    let Ok(rt) = runtime() else { return };
    for entry in entries.iter().filter(|e| Some(e.port) != keep) {
        let _ = leave(entry, &rt);
    }
}

/// Ends all of it before the app quits, within a few seconds at most.
pub fn shutdown() {
    let entries = std::mem::take(&mut *lock(&ENTRIES));
    let Some(rt) = lock(&RUNTIME).take() else {
        return;
    };
    let ending: Vec<_> = entries
        .iter()
        .filter_map(|e| leave(e, rt.handle()))
        .collect();
    let wait = async {
        for job in ending {
            let _ = job.await;
        }
        // Attempts that were still connecting.
        for entry in &entries {
            let _ = entry.gate.lock().await;
        }
    };
    rt.block_on(async {
        let _ = timeout(QUIT_WAIT, wait).await;
    });
    // Dropping the tasks ends any `ssh` still running.
    rt.shutdown_timeout(Duration::from_secs(3));
}

/// Whether to redial by itself after `reason`, when an SSH machine gave it.
pub(crate) fn retryable(reason: &str) -> bool {
    let entries = lock(&ENTRIES).clone();
    entries
        .iter()
        .any(|e| matches!(&*lock(&e.failure), Some((text, true)) if text == reason))
}

#[cfg(all(test, unix))]
#[path = "tests.rs"]
mod tests;
