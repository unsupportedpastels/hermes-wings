use serde_json::Value;
#[derive(Default, Clone)]
pub struct Connection {
    pub url: String,
    pub token: String,
    pub oauth: bool,
    pub profile: String,
}
pub enum Command {
    // A dedicated command stream; never a wire method or URL selector.
    Fork {
        slot: u64,
        commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
    },
    Connect(Connection),
    Disconnect,
    ProbeLiveness,
    Rpc {
        id: u64,
        method: String,
        params: Value,
    },
    Reply {
        id: Value,
        result: Result<Value, String>,
    },
    Notify {
        method: String,
        params: Value,
    },
}
pub enum Event {
    Agent {
        slot: u64,
        event: Box<Event>,
    },
    Connecting(String),
    Connected,
    Disconnected(String),
    Result {
        id: u64,
        result: Result<Value, String>,
    },
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}
/// Appended to an RPC error message when the error's `data.admitted` is
/// `false`: the gateway proved the request posted nothing (Desktop
/// canonical-group-workspace.tsx:77-78). Core strips it before display and
/// hands groups.* callers the proof.
pub const ADMITTED_NOTHING: &str = "\u{1}admitted:false";

/// A [`Command::Reply`] error with this text goes out as JSON-RPC `-32603` (Desktop
/// `declineIfSessionStopped`), which ends the wait. Any other error is a decline, `-32601`.
pub const SESSION_INTERRUPTED: &str = "session interrupted";

const REPLY_CODE: &str = "\u{1}code:";

/// The text of a [`Command::Reply`] error that goes out as `code` with `message`.
pub fn reply_error(code: i64, message: &str) -> String {
    format!("{REPLY_CODE}{code}:{message}")
}

/// The code and message [`reply_error`] put together.
pub fn split_reply_error(text: &str) -> Option<(i64, &str)> {
    let (code, message) = text.strip_prefix(REPLY_CODE)?.split_once(':')?;
    Some((code.parse().ok()?, message))
}

pub type Tx = tokio::sync::mpsc::UnboundedSender<Command>;
pub type Rx = std::sync::mpsc::Receiver<Event>;
