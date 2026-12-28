//! The authority over agents acting on this computer (Desktop
//! `electron/user-device/authority.ts`): the user's answers, the grants it mints, the questions
//! waiting for an answer and the commands it started.
//!
//! Every `device.*` request is judged here, on the broker's thread, for the connection it came in
//! on and the agent and chat it names. Nothing else can mint a grant. Whether a command needs an
//! approval of its own is the gateway's to decide, as for any other command.
use super::device_host::Host;
use super::device_ledger::{Claim, Ledger};
use super::device_prefs::{Prefs, UserDeviceMode as Mode};
use super::device_run::{self, Outcome, Running, Spec};
use super::{Allowed, DeviceAsk, identity};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use wings_protocol::api::{Command, SESSION_INTERRUPTED, Tx, reply_error};
use wings_protocol::core::Client;

const REFUSED: i64 = 4403;
const NOT_THIS: i64 = 4404;
const CANNOT_RUN: i64 = 4500;

const TURNED_OFF: &str = "Execution on this computer is turned off for this agent.";
const NOT_ALLOWED: &str = "not allowed yet";
const NOT_OFFERED: &str = "This computer is not offered to this connection.";
const MALFORMED: &str = "The request is incomplete.";
const UNKNOWN_GRANT: &str = "Unknown grant: the user has not allowed this action.";
const EXPIRED_GRANT: &str = "The grant has expired.";
const FOREIGN_GRANT: &str = "The grant belongs to another chat.";
const REPEATED: &str =
    "This command was already started once, so it was not started again. Its result is unknown.";
const UNSAVED: &str = "This computer could not note the command down, so it did not start it.";
const TOO_MANY: &str = "Too many commands are running on this computer.";
#[cfg(windows)]
const NO_SHELL: &str = "Git for Windows is needed to run commands on this computer. Install it from https://git-scm.com/download/win, then restart Hermes.";
#[cfg(not(windows))]
const NO_SHELL: &str =
    "Bash is needed to run commands on this computer. Install it, then restart Hermes.";

/// How long a grant lives: one chat's working day.
const GRANT_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const DEFAULT_TIMEOUT_S: f64 = 180.0;
const MAX_TIMEOUT_S: f64 = 24.0 * 60.0 * 60.0;
const MAX_GRANTS: usize = 256;
const MAX_ASKS: usize = 16;
const MAX_RUNS: usize = 64;
const MAX_SUMMARY: usize = 500;
/// The app takes these over within a frame or two.
const MAX_ALLOWED: usize = 16;

/// The gateway a connection reaches and who is signed in there.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) machine: String,
    pub(super) identity: String,
    /// The key it was dialed with, hashed. A sign-out closes this one for good.
    pub(super) key: String,
}

impl Binding {
    fn same_account(&self, other: &Self) -> bool {
        self.machine == other.machine && self.identity == other.identity
    }
}

/// The socket a request arrived on.
#[derive(Clone)]
pub(super) struct Socket {
    /// Never used twice, so an old answer cannot reach a new connection.
    pub(super) id: u64,
    /// The agent connection it belongs to, 0 for the main one.
    pub(super) slot: u64,
    pub(super) tx: Tx,
    pub(super) binding: Option<Binding>,
    /// This computer was offered on it and not withdrawn since.
    pub(super) offered: bool,
}

/// Whose request it is. A grant, a question and a command each belong to exactly one.
#[derive(Clone, PartialEq, Eq)]
struct Owner {
    machine: String,
    identity: String,
    /// `None` when the gateway did not say.
    agent: Option<String>,
    session: String,
}

struct Grant {
    owner: Owner,
    /// Both clocks count: one stops while a computer sleeps, the other can be set back.
    until: Instant,
    until_wall: SystemTime,
}

struct Ask {
    key: u64,
    owner: Owner,
    summary: String,
    socket: Socket,
    request: Value,
}

struct Run {
    owner: Owner,
    exec_id: String,
    /// The request and socket waiting for its result. `None` once it was answered.
    waiting: Option<(u64, Value)>,
    running: Running,
}

/// Which runs and grants an event ends.
enum Ends<'a> {
    All,
    Machine(&'a str),
    /// An agent there, and requests from there that did not name theirs.
    Agent(&'a str, &'a str),
}

impl Ends<'_> {
    fn covers(&self, owner: &Owner) -> bool {
        match self {
            Self::All => true,
            Self::Machine(machine) => owner.machine == *machine,
            Self::Agent(machine, profile) => {
                let named = owner.agent.as_deref();
                owner.machine == *machine && named.is_none_or(|agent| agent == *profile)
            }
        }
    }
}

pub(super) struct Authority {
    path: Option<PathBuf>,
    /// The lock that makes this the only Wings on these settings. Without it nothing is allowed.
    /// Two at once could each start the same command and miss each other's "off".
    held: Option<File>,
    pub(super) prefs: Prefs,
    ledger: Ledger,
    /// What this computer is, once it was looked up.
    pub(super) host: Option<Arc<Host>>,
    binding: Option<Binding>,
    /// The key that signed out. Its open socket gets nothing more.
    signed_out: Option<String>,
    /// The key of every gateway dialed since the start. None is ever handed to a command, under
    /// any name.
    secrets: Vec<String>,
    /// Chats being stopped, by socket. They get no new question until the gateway confirms.
    stopping: Vec<(u64, String)>,
    /// Agents that became allowed, the newest last.
    pub(super) allowed: Vec<Allowed>,
    grants: HashMap<String, Grant>,
    asks: Vec<Ask>,
    runs: HashMap<u64, Run>,
    pub(super) save_failures: u64,
}

pub(super) type Shared = Arc<Mutex<Authority>>;

pub(super) fn lock(shared: &Shared) -> MutexGuard<'_, Authority> {
    shared.lock().unwrap_or_else(|broken| {
        // A panic left it half changed: end everything and start from nothing allowed.
        shared.clear_poison();
        let mut authority = broken.into_inner();
        authority.end(&Ends::All);
        authority
    })
}

fn text<'a>(params: &'a Value, key: &str, max: usize) -> Option<&'a str> {
    let value = params[key].as_str()?;
    (!value.is_empty() && value.len() <= max).then_some(value)
}

fn reply(tx: &Tx, id: Value, result: Result<Value, (i64, &str)>) {
    let result = result.map_err(|(code, message)| reply_error(code, message));
    let _ = tx.send(Command::Reply { id, result });
}

fn interrupted(tx: &Tx, id: Value) {
    let result = Err(SESSION_INTERRUPTED.to_owned());
    let _ = tx.send(Command::Reply { id, result });
}

/// Locks the settings `path` for this process, or not at all. The lock is a file of its own,
/// because the settings file is replaced on every save.
fn hold(path: &Path) -> Option<File> {
    crate::app_log::ensure_dir(path.parent()?).ok()?;
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK);
    }
    let file = opts.open(path.with_extension("lock")).ok()?;
    let real = file.metadata().is_ok_and(|meta| meta.is_file());
    (real && file.try_lock().is_ok()).then_some(file)
}

fn denied(reason: &str) -> Value {
    json!({"denied": true, "reason": reason})
}

fn random_grant() -> String {
    let mut bytes = [0_u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl Authority {
    /// Keeps the settings in the file `path`.
    pub(super) fn open(path: Option<PathBuf>) -> Self {
        let mut authority = Self {
            path,
            held: None,
            prefs: Prefs::at(None),
            ledger: Ledger::open(None).0,
            host: None,
            binding: None,
            signed_out: None,
            secrets: Vec::new(),
            stopping: Vec::new(),
            allowed: Vec::new(),
            grants: HashMap::new(),
            asks: Vec::new(),
            runs: HashMap::new(),
            save_failures: 0,
        };
        authority.take_store();
        authority
    }

    /// Locks the settings, then reads them and the list of started commands beside them. If that
    /// list is gone, a command could run twice unnoticed, so every agent has to be allowed again.
    fn take_store(&mut self) {
        let Some(path) = self.path.clone().filter(|_| self.held.is_none()) else {
            return;
        };
        let Some(held) = hold(&path) else {
            return;
        };
        self.held = Some(held);
        let (ledger, lost) = Ledger::open(Some(path.with_extension("runs")));
        self.ledger = ledger;
        self.prefs = Prefs::at(Some(path));
        if lost && self.prefs.has_answers() {
            self.prefs.forget(None);
        }
    }

    /// Whether `binding` is the connection in use and still signed in.
    pub(super) fn serves(&self, binding: Option<&Binding>) -> bool {
        let live = binding.filter(|b| self.signed_out.as_ref() != Some(&b.key));
        let live = live.filter(|_| self.held.is_some());
        live.is_some_and(|b| self.binding.as_ref().is_some_and(|own| own.same_account(b)))
    }

    /// The app dials `binding`, or nothing. Another gateway or account ends all there was.
    pub(super) fn dial(&mut self, binding: Option<Binding>, secret: &str) {
        let same = match (&self.binding, &binding) {
            (Some(old), Some(new)) => old.same_account(new),
            _ => false,
        };
        if !same {
            self.end(&Ends::All);
        }
        if binding.as_ref().map(|b| &b.key) != self.signed_out.as_ref() {
            self.signed_out = None;
        }
        if !secret.is_empty() && !self.secrets.iter().any(|own| own == secret) {
            self.secrets.push(secret.to_owned());
        }
        self.binding = binding;
        // Another Wings may have ended since the last look.
        self.take_store();
    }

    /// The socket is gone, and with it everyone waiting there. What a finished command left
    /// running stays, as does the chat's grant: the same account may be back in a second.
    pub(super) fn closed(&mut self, socket: u64) {
        self.stopping.retain(|(id, _)| *id != socket);
        self.asks.retain(|ask| ask.socket.id != socket);
        let waits = |run: &Run| run.waiting.as_ref().is_some_and(|(id, _)| *id == socket);
        self.runs.retain(|_, run| {
            let gone = waits(run);
            if gone {
                run.running.kill();
            }
            !gone
        });
    }

    /// The user stops a chat: its questions go, and a click on one of them gives nothing.
    pub(super) fn stopping(&mut self, socket: u64, session: &str) {
        self.asks.retain(|ask| {
            let ends = ask.socket.id == socket && ask.owner.session == session;
            if ends {
                interrupted(&ask.socket.tx, ask.request.clone());
            }
            !ends
        });
        self.stopping.push((socket, session.to_owned()));
    }

    /// The gateway answered that Stop. What the chat asks from here on belongs to a new turn.
    pub(super) fn stopped(&mut self, socket: u64, session: &str) {
        let own = |(id, name): &(u64, String)| *id == socket && name == session;
        if let Some(at) = self.stopping.iter().position(own) {
            self.stopping.remove(at);
        }
    }

    /// The gateway took a request back.
    pub(super) fn withdrawn(&mut self, socket: u64, request: &Value) {
        self.asks
            .retain(|ask| ask.socket.id != socket || ask.request != *request);
        let target = (socket, request.clone());
        for run in self.runs.values() {
            if run.waiting.as_ref() == Some(&target) {
                run.running.cancel();
            }
        }
    }

    /// Ends grants, questions and every process started for them.
    fn end(&mut self, what: &Ends<'_>) {
        self.grants.retain(|_, grant| !what.covers(&grant.owner));
        self.asks.retain(|ask| {
            let ends = what.covers(&ask.owner);
            if ends {
                reply(&ask.socket.tx, ask.request.clone(), Ok(denied("off")));
            }
            !ends
        });
        self.stop_runs(what);
    }

    fn stop_runs(&mut self, what: &Ends<'_>) {
        for run in self.runs.values().filter(|run| what.covers(&run.owner)) {
            run.running.kill();
        }
        // One that is still waiting for its result reports it, then goes.
        self.runs
            .retain(|_, run| run.waiting.is_some() || !what.covers(&run.owner));
    }

    pub(super) fn end_all(&mut self) {
        self.end(&Ends::All);
    }

    /// The account signed out. The socket may stay open, but nothing on it counts any more.
    pub(super) fn sign_out(&mut self, machine: &str) {
        self.end(&Ends::Machine(machine));
        if let Some(own) = self.binding.as_ref().filter(|b| b.machine == machine) {
            self.signed_out = Some(own.key.clone());
        }
    }

    /// The saved connection to `machine` is gone, and its answers with it.
    pub(super) fn forget(&mut self, machine: &str) {
        self.prefs.forget(Some(machine));
        self.end(&Ends::Machine(machine));
    }

    /// The user's choice for an agent, saved before it counts. A question it answers is answered
    /// everywhere.
    pub(super) fn choose(&mut self, machine: &str, profile: &str, allow: bool) -> bool {
        let known = self.held.is_some() && (!allow || self.ledger.ready());
        let before = self.prefs.mode(machine, profile);
        if !known || self.prefs.set(machine, profile, allow).is_err() {
            self.save_failures += 1;
            if !allow {
                // "Off" must not wait for a disk: it counts until the app closes.
                self.prefs.off_until_restart(machine, profile);
                self.end(&Ends::Agent(machine, profile));
            }
            return false;
        }
        if !allow {
            self.end(&Ends::Agent(machine, profile));
            return true;
        }
        if before != Mode::On {
            self.note_allowed(machine, Some(profile));
        }
        let (mine, others) = std::mem::take(&mut self.asks)
            .into_iter()
            .partition(|a| a.owner.machine == machine && a.owner.agent.as_deref() == Some(profile));
        self.asks = others;
        for ask in mine {
            self.grant(ask);
        }
        true
    }

    fn note_allowed(&mut self, machine: &str, profile: Option<&str>) {
        if self.allowed.len() >= MAX_ALLOWED {
            self.allowed.remove(0);
        }
        self.allowed.push(Allowed {
            seq: identity(),
            machine: machine.to_owned(),
            profile: profile.map(str::to_owned),
        });
    }

    /// The agent `profile` was deleted or, with `renamed`, goes by another name now. Its answer
    /// is forgotten or moves with it, and what it runs here ends. Without a `machine` it could be
    /// any of them, so all are asked again.
    pub(super) fn agent_gone(
        &mut self,
        machine: Option<&str>,
        profile: &str,
        renamed: Option<&str>,
    ) {
        let answers = self.prefs.answers().into_keys();
        let mut machines: BTreeSet<String> = answers.map(|(machine, _)| machine).collect();
        machines.extend(machine.map(str::to_owned));
        machines.retain(|own| machine.is_none_or(|machine| own == machine));
        for machine in machines {
            let mode = self.prefs.mode(&machine, profile);
            self.prefs.forget_agent(&machine, profile);
            self.end(&Ends::Agent(&machine, profile));
            let Some(renamed) = renamed else {
                continue;
            };
            // An answer already under the new name was another agent's: trust neither.
            let taken = self.prefs.mode(&machine, renamed) != Mode::Unset;
            self.prefs.forget_agent(&machine, renamed);
            self.end(&Ends::Agent(&machine, renamed));
            if mode != Mode::Unset && !taken {
                self.choose(&machine, renamed, mode == Mode::On);
            }
        }
    }

    /// The agents `machine` has now. One that was allowed and is gone was deleted or renamed
    /// elsewhere; whoever comes back under its name is asked about. A "no" stays.
    pub(super) fn agents_listed(&mut self, machine: &str, profiles: &[String]) {
        for ((own, profile), mode) in self.prefs.answers() {
            if own == machine && mode == Mode::On && !profiles.contains(&profile) {
                self.agent_gone(Some(machine), &profile, None);
            }
        }
    }

    /// The user's click on the card `key`.
    pub(super) fn answer(&mut self, key: u64, allow: bool) {
        let Some(at) = self.asks.iter().position(|ask| ask.key == key) else {
            return;
        };
        let owner = self.asks[at].owner.clone();
        if let Some(agent) = &owner.agent {
            self.choose(&owner.machine, agent, allow);
            return;
        }
        // No saved answer can be this agent's, so this one counts for its chat alone.
        let ask = self.asks.remove(at);
        if allow {
            self.note_allowed(&owner.machine, None);
            self.grant(ask);
        } else {
            reply(&ask.socket.tx, ask.request, Ok(denied("off")));
        }
    }

    fn grant(&mut self, ask: Ask) {
        let result = if self.serves(ask.socket.binding.as_ref()) {
            self.mint(ask.owner)
        } else {
            denied(NOT_ALLOWED)
        };
        reply(&ask.socket.tx, ask.request, Ok(result));
    }

    fn mint(&mut self, owner: Owner) -> Value {
        let (now, wall) = (Instant::now(), SystemTime::now());
        self.grants
            .retain(|_, g| g.until > now && g.until_wall > wall);
        if self.grants.len() >= MAX_GRANTS
            && let Some(oldest) = self.grants.iter().min_by_key(|(_, g)| g.until)
        {
            let oldest = oldest.0.clone();
            self.grants.remove(&oldest);
        }
        let grant = random_grant();
        let entry = Grant {
            owner,
            until: now + GRANT_TTL,
            until_wall: wall + GRANT_TTL,
        };
        self.grants.insert(grant.clone(), entry);
        json!({"grant": grant, "scope": "session", "expires_in_s": GRANT_TTL.as_secs()})
    }

    fn grant_problem(&self, grant: &str, owner: &Owner) -> Option<&'static str> {
        let Some(entry) = self.grants.get(grant) else {
            return Some(UNKNOWN_GRANT);
        };
        if entry.until <= Instant::now()
            || entry.until_wall <= SystemTime::now()
            || entry.until_wall > SystemTime::now() + GRANT_TTL
        {
            return Some(EXPIRED_GRANT);
        }
        (entry.owner != *owner).then_some(FOREIGN_GRANT)
    }

    /// One `device.*` request from `socket`.
    pub(super) fn request(
        &mut self,
        shared: &Shared,
        socket: &Socket,
        id: Value,
        method: &str,
        params: Value,
        wake: impl Fn() + Send + 'static,
    ) {
        let refuse = |code, why| reply(&socket.tx, id.clone(), Err((code, why)));
        let binding = socket.binding.as_ref().filter(|_| socket.offered);
        let Some(binding) = binding.filter(|b| self.serves(Some(b))) else {
            return refuse(REFUSED, NOT_OFFERED);
        };
        let device = self.prefs.device_id();
        if device.is_none() || params["device_id"].as_str() != device.as_deref() {
            return refuse(NOT_THIS, "This window is a different device.");
        }
        let agent = match &params["profile"] {
            Value::Null => None,
            // One that shows nothing on the card is as good as none.
            Value::String(name) if name.chars().all(Client::is_blank_in_names) => None,
            Value::String(name) if name.len() <= 200 => Some(name.clone()),
            _ => return refuse(REFUSED, MALFORMED),
        };
        let Some(session) = text(&params, "session_id", 200) else {
            return refuse(REFUSED, MALFORMED);
        };
        let owner = Owner {
            machine: binding.machine.clone(),
            identity: binding.identity.clone(),
            agent,
            session: session.to_owned(),
        };
        let mode = self.prefs.mode_for(&owner.machine, owner.agent.as_deref());
        match method {
            "device.authorize" => self.authorize(socket, id, &params, owner, mode),
            "device.exec" => {
                let named = owner.agent.is_some();
                if mode == Mode::Off || (named && mode != Mode::On) {
                    return refuse(REFUSED, TURNED_OFF);
                }
                let result = self.exec(shared, socket, &id, &params, owner, wake);
                if let Err((code, why)) = result {
                    refuse(code, why);
                }
            }
            "device.cancel" => {
                let run = text(&params, "exec_id", 64).and_then(|exec| {
                    let mut runs = self.runs.values();
                    runs.find(|r| r.exec_id == exec && r.owner == owner && r.waiting.is_some())
                });
                if let Some(run) = run {
                    run.running.cancel();
                }
                reply(&socket.tx, id, Ok(json!({"cancelled": run.is_some()})));
            }
            "device.release" => {
                let grant = text(&params, "grant", 200).filter(|grant| {
                    let entry = self.grants.get(*grant);
                    entry.is_some_and(|entry| entry.owner == owner)
                });
                let released = grant.is_some_and(|grant| self.grants.remove(grant).is_some());
                reply(&socket.tx, id, Ok(json!({"released": released})));
            }
            _ => refuse(REFUSED, MALFORMED),
        }
    }

    fn authorize(&mut self, socket: &Socket, id: Value, params: &Value, owner: Owner, mode: Mode) {
        let stop = |(at, session): &(u64, String)| *at == socket.id && *session == owner.session;
        if self.stopping.iter().any(stop) {
            return interrupted(&socket.tx, id);
        }
        let result = match mode {
            Mode::Off => denied("off"),
            Mode::On => self.mint(owner),
            Mode::Unset if self.asks.len() >= MAX_ASKS => denied(NOT_ALLOWED),
            Mode::Unset => {
                let summary = params["summary"].as_str().unwrap_or_default();
                self.asks
                    .retain(|ask| ask.socket.id != socket.id || ask.request != id);
                self.asks.push(Ask {
                    key: identity(),
                    owner,
                    summary: summary.trim().chars().take(MAX_SUMMARY).collect(),
                    socket: socket.clone(),
                    request: id,
                });
                return;
            }
        };
        reply(&socket.tx, id, Ok(result));
    }

    fn exec(
        &mut self,
        shared: &Shared,
        socket: &Socket,
        id: &Value,
        params: &Value,
        owner: Owner,
        wake: impl Fn() + Send + 'static,
    ) -> Result<(), (i64, &'static str)> {
        let grant = text(params, "grant", 200).ok_or((REFUSED, UNKNOWN_GRANT))?;
        if let Some(why) = self.grant_problem(grant, &owner) {
            return Err((REFUSED, why));
        }
        let exec_id = text(params, "exec_id", 64).ok_or((CANNOT_RUN, MALFORMED))?;
        let exec_id = exec_id.to_owned();
        let own = |key: &str| match &params[key] {
            Value::Null => Ok(None),
            Value::String(value) => Ok(Some(value.clone())),
            _ => Err((CANNOT_RUN, MALFORMED)),
        };
        let same = (socket.id, id.clone());
        let mut open = self.runs.values();
        if open.any(|run| run.exec_id == exec_id && run.waiting.as_ref() == Some(&same)) {
            // The same request again while it runs: the first one will answer it.
            return Ok(());
        }
        let command = own("command")?.ok_or((CANNOT_RUN, MALFORMED))?;
        let (cwd, stdin) = (own("cwd")?, own("stdin")?);
        let limit = params["timeout_s"].as_f64().filter(|limit| *limit != 0.0);
        let limit = limit.unwrap_or(DEFAULT_TIMEOUT_S);
        let limit = Duration::from_secs_f64(limit.clamp(1.0, MAX_TIMEOUT_S));
        let host = self.host.clone().ok_or((CANNOT_RUN, NO_SHELL))?;
        let shell = host.shell.clone().ok_or((CANNOT_RUN, NO_SHELL))?;
        self.runs
            .retain(|_, run| run.waiting.is_some() || run.running.alive());
        if self.runs.len() >= MAX_RUNS {
            return Err((CANNOT_RUN, TOO_MANY));
        }
        // The last check: from here on the command counts as started.
        match self.ledger.claim(&owner.machine, &exec_id, limit) {
            Claim::New => {}
            Claim::Repeat => return Err((CANNOT_RUN, REPEATED)),
            Claim::Unsaved => return Err((CANNOT_RUN, UNSAVED)),
        }
        let spec = Spec {
            shell,
            command,
            login: params["login"] == true,
            cwd: cwd.filter(|dir| !dir.is_empty()),
            stdin,
            limit,
            env: host.environment(&self.secrets),
            home: host.home.clone(),
        };
        let key = identity();
        let (weak, tx) = (Arc::downgrade(shared), socket.tx.clone());
        let (socket_id, request) = (socket.id, id.clone());
        let done = move |outcome: Outcome| {
            // Only the socket that asked is answered; its waiter was removed if it closed.
            if let Some(shared) = weak.upgrade()
                && lock(&shared).finished(key, socket_id)
            {
                let result = json!({"output": outcome.output, "exit_code": outcome.exit_code,
                    "truncated": outcome.truncated});
                reply(&tx, request, Ok(result));
            }
            wake();
        };
        match device_run::start(spec, done) {
            Ok(running) => {
                let run = Run {
                    owner,
                    exec_id,
                    waiting: Some((socket.id, id.clone())),
                    running,
                };
                self.runs.insert(key, run);
            }
            Err(error) => {
                let result = json!({"output": error, "exit_code": 127, "truncated": false});
                reply(&socket.tx, id.clone(), Ok(result));
            }
        }
        Ok(())
    }

    /// The shell of run `key` ended. `true` when `socket` still waits for its result. What it
    /// left running stays on the books, so that it can be ended later.
    fn finished(&mut self, key: u64, socket: u64) -> bool {
        let Some(run) = self.runs.get_mut(&key) else {
            return false;
        };
        let waited = run.waiting.take().is_some_and(|(id, _)| id == socket);
        let machine = self.binding.as_ref().map(|b| (&b.machine, &b.identity));
        let owned = machine == Some((&run.owner.machine, &run.owner.identity));
        if run.running.was_killed() || !run.running.alive() {
            self.runs.remove(&key);
        }
        waited && owned
    }

    /// What a process that is just being started holds.
    #[cfg(test)]
    pub(super) fn copy_of_lock(&self) -> Option<File> {
        self.held.as_ref()?.try_clone().ok()
    }

    #[cfg(test)]
    pub(super) fn expire_grants(&mut self) {
        for grant in self.grants.values_mut() {
            grant.until = Instant::now();
        }
    }

    pub(super) fn asks(&self) -> Vec<DeviceAsk> {
        let ask = |ask: &Ask| DeviceAsk {
            key: ask.key,
            slot: ask.socket.slot,
            machine: ask.owner.machine.clone(),
            profile: ask.owner.agent.clone(),
            session: ask.owner.session.clone(),
            summary: ask.summary.clone(),
        };
        self.asks.iter().map(ask).collect()
    }
}

impl Drop for Authority {
    fn drop(&mut self) {
        self.end_all();
        // A process that is just being started holds a copy of the lock for a moment. Closing this
        // one would leave that; unlocking frees both, so that the next start finds it free.
        if let Some(held) = self.held.take() {
            let _ = held.unlock();
        }
    }
}
