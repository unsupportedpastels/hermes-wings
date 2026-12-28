//! The first exchange on a new socket.
//!
//! The gateway answers one call after the other, so whatever follows `client.hello` is answered
//! after it. Reads therefore go out right behind it instead of waiting one more round trip.
//! Everything else is held back until the gateway has answered.
use super::*;

/// Calls that change nothing, or only attach this window to a chat.
const READS: &[&str] = &[
    "agents.list",
    "config.get",
    "groups.list_all",
    "inbox.list",
    "model.options",
    "profiles.list",
    "projects.tree",
    "prompt.history.list",
    "provider.auth.status",
    "session.active_list",
    "session.events.since",
    "session.list",
    "session.resume",
    "subagent.roster",
];

#[derive(Default)]
pub(super) struct Early {
    /// The gateway turned the last socket away at this point: wait for its answer this time, so
    /// that a restarting gateway does not look connected again and again.
    pub(super) off: bool,
    announced: bool,
    held: Vec<Command>,
}

impl Session<'_> {
    pub(super) fn negotiate(&mut self, fold: bool) -> Value {
        let caps = json!({
            "server_requests": true,
            "client": {"kind": "desktop", "name": "hermes-native", "version": env!("CARGO_PKG_VERSION")}
        });
        if fold {
            self.phase = Phase::Hello;
            json!({
                "jsonrpc": "2.0", "id": "native.hello", "method": "client.hello",
                "params": {"capabilities": caps, "watermarks": {}}
            })
        } else {
            self.phase = Phase::Capabilities;
            json!({
                "jsonrpc": "2.0", "id": "native.capabilities", "method": "client.capabilities",
                "params": caps
            })
        }
    }

    /// Tells the app once that calls are taken.
    pub(super) fn announce(&mut self) {
        let open = self.phase == Phase::Open || !self.early.off;
        if open && !std::mem::replace(&mut self.early.announced, true) {
            self.ui.emit(Event::Connected);
        }
    }

    pub(super) fn takes_calls(&self) -> bool {
        self.phase == Phase::Open || self.early.announced
    }

    /// `cmd` when it may leave now. Once one call waits, so do all after it.
    pub(super) fn hold_back(&mut self, cmd: Command) -> Option<Command> {
        if self.phase == Phase::Open || !self.early.announced {
            return Some(cmd);
        }
        let read = matches!(&cmd, Command::Rpc { method, .. } if READS.contains(&method.as_str()));
        if read && self.early.held.is_empty() {
            return Some(cmd);
        }
        self.early.held.push(cmd);
        None
    }

    /// The calls held back, once the gateway has answered.
    pub(super) fn released(&mut self) -> Vec<Command> {
        if self.phase == Phase::Open {
            std::mem::take(&mut self.early.held)
        } else {
            Vec::new()
        }
    }

    /// The socket ended. Calls still held back never left. Returns whether the gateway ended it
    /// before its answer, although the app was already told that it is connected.
    pub(super) fn refused_early(&mut self) -> bool {
        for cmd in std::mem::take(&mut self.early.held) {
            if let Command::Rpc { id, .. } = cmd {
                self.ui.fail(id, "Not connected; request not sent");
            }
        }
        self.phase != Phase::Open && (self.early.announced || self.early.off)
    }
}
