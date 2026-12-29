//! What a person reads when no answer came. The wire's own words name the gateway and an
//! "outcome", which says neither what to do nor what may have happened.
use super::{Action, Client};
use crate::transport::RPC_TIMED_OUT;

/// Whether a call only asked for something, or was meant to change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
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

impl Client {
    /// `message` as it is shown. Other reasons keep their own words.
    pub(super) fn plain_reason(&self, asked: Asked, message: &str) -> String {
        match asked {
            _ if message != RPC_TIMED_OUT => self.redact(message),
            Asked::Read => "Hermes is taking too long to answer. Try again in a moment.".into(),
            Asked::Change => {
                "Hermes took too long to answer. It is not known whether this was done.".into()
            }
        }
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
}
