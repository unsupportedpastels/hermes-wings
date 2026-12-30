//! What a person reads when no answer came. The wire's own words name the gateway and an
//! "outcome", which says neither what to do nor what may have happened.
use super::{Action, Client};
use crate::transport::{RPC_DISCONNECTED, RPC_TIMED_OUT};

const PROXY_TIMED_OUT: &str = "proxy request timed out";
const PROXY_RESET: &str = "proxy connection reset";
const PROXY_BODY: &str = "failed reading response body";

/// Plain wording for an unanswered read.
pub const READ_TIMED_OUT: &str = "Hermes is taking too long to answer. Try again in a moment.";
/// Plain wording for an unanswered change.
pub const CHANGE_TIMED_OUT: &str =
    "Hermes took too long to answer. It is not known whether this was done.";
/// Plain wording for a read whose connection dropped before a reply.
pub const READ_DISCONNECTED: &str =
    "Lost the connection to Hermes before it answered. Try again in a moment.";
/// Plain wording for a change whose connection dropped before a reply.
pub const CHANGE_DISCONNECTED: &str =
    "Lost the connection to Hermes before it answered. It is not known whether this was done.";

/// Whether a call only asked for something, or was meant to change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Read,
    Change,
}

impl Asked {
    pub(super) fn by(action: &Action) -> Self {
        match action {
            Action::Resume | Action::List { .. } | Action::ApprovalMode { write: false, .. } => {
                Self::Read
            }
            _ => Self::Change,
        }
    }
}

/// Translates a recognized unanswered/disconnected wire error into plain wording.
/// Returns `None` for specific refusals and other messages so they keep their own words.
pub fn translate(asked: Asked, message: &str) -> Option<&'static str> {
    match message.trim() {
        RPC_TIMED_OUT | PROXY_TIMED_OUT => Some(match asked {
            Asked::Read => READ_TIMED_OUT,
            Asked::Change => CHANGE_TIMED_OUT,
        }),
        RPC_DISCONNECTED | PROXY_RESET | PROXY_BODY => Some(match asked {
            Asked::Read => READ_DISCONNECTED,
            Asked::Change => CHANGE_DISCONNECTED,
        }),
        _ => None,
    }
}

/// Returns [`translate`] when recognized, or `message` unchanged.
pub fn apply(asked: Asked, message: &str) -> String {
    translate(asked, message).map_or_else(|| message.to_owned(), str::to_owned)
}

/// Shorthand for `apply(Asked::Change, message)`.
pub fn change(message: &str) -> String {
    apply(Asked::Change, message)
}

pub(crate) fn is_read_timeout(message: &str) -> bool {
    message == READ_TIMED_OUT
}

pub(super) fn attach_sentence(name: &str, reason: &str) -> String {
    let sep = if reason.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("Could not attach {name}: {reason}{sep} Message not sent.")
}

impl Client {
    /// `message` as it is shown. Other reasons keep their own words.
    pub(super) fn plain_reason(&self, asked: Asked, message: &str) -> String {
        translate(asked, message).map_or_else(|| self.redact(message), str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_without_an_answer_is_never_called_failed_or_done() {
        let c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
        let change = c.plain_reason(Asked::Change, RPC_TIMED_OUT);
        assert!(change.contains("not known whether"), "{change}");
        let read = c.plain_reason(Asked::Read, RPC_TIMED_OUT);
        assert!(
            read.contains("Try again") && !read.contains("known"),
            "{read}"
        );
        assert_eq!(c.plain_reason(Asked::Read, "4009: busy"), "4009: busy");
    }

    #[test]
    fn disconnected_and_proxy_timeouts_are_translated_honestly() {
        let c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
        let disc = "Disconnected before reply; outcome unknown";
        let change = c.plain_reason(Asked::Change, disc);
        assert!(change.contains("not known whether"), "{change}");
        assert!(!change.contains("outcome unknown"), "{change}");
        let read = c.plain_reason(Asked::Read, disc);
        assert!(
            read.contains("Try again") && !read.contains("known"),
            "{read}"
        );
        assert!(!read.contains("outcome unknown"), "{read}");
        let proxy = c.plain_reason(Asked::Change, "proxy request timed out");
        assert!(proxy.contains("not known whether"), "{proxy}");
        assert_eq!(
            apply(Asked::Read, "proxy connection reset"),
            READ_DISCONNECTED
        );
        assert_eq!(
            super::change("failed reading response body"),
            CHANGE_DISCONNECTED
        );
        assert!(is_read_timeout(READ_TIMED_OUT));
        assert!(!is_read_timeout(CHANGE_TIMED_OUT));
        let line = attach_sentence("a.png", CHANGE_TIMED_OUT);
        assert!(!line.contains(".."), "{line}");
        assert!(line.ends_with("Message not sent."), "{line}");
        let plain_line = attach_sentence("a.png", "too large");
        assert_eq!(
            plain_line,
            "Could not attach a.png: too large. Message not sent."
        );

        // Handoff failure uses plain_reason for change.
        let mut h = Client::new(tokio::sync::mpsc::unbounded_channel().0);
        h.chat.id = "s1".into();
        let target = crate::core::handoff::HandoffTarget {
            view_id: h.view_id,
            session_id: "s1".into(),
            platform: "telegram".into(),
        };
        assert!(h.finish_handoff(
            &target,
            &crate::core::handoff::HandoffOutcome::Failed(RPC_DISCONNECTED.into()),
            "timed out",
        ));
        let body = h.chat.rows.last().unwrap().text.as_str();
        assert!(body.contains(CHANGE_DISCONNECTED), "{body}");
        assert!(!body.contains("outcome unknown"), "{body}");

        // Status-card read timeout stays hidden while a turn is busy.
        let st = crate::core::status_stack::SessionControlState {
            error: Some(READ_TIMED_OUT.into()),
            ..Default::default()
        };
        assert_eq!(st.visible_error(true), None);
        assert_eq!(st.visible_error(false), Some(READ_TIMED_OUT));
    }
}
