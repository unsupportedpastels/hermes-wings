//! Remembers which stored reply the painted tail came from, so reading the same reply again
//! (a `304`) needs no parsing, no rebuild and no repaint.
use super::{Row, Tab};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Painted {
    reply: u64,
    rows: u64,
}

/// What a history read starts from: the rows an older page may complete, and the reply the
/// painted tail came from.
#[derive(Default)]
pub(super) struct Base {
    pub(super) edge: Vec<Row>,
    pub(super) painted: Option<u64>,
    /// Messages to ask for; `0` for a full page.
    pub(super) limit: usize,
    pub(super) copy: Option<super::saved::Copy>,
    /// Read before anyone asked for the chat: not needed when it is on disk.
    pub(super) ahead: bool,
}

fn digest(rows: &[Row]) -> u64 {
    let mut h = DefaultHasher::new();
    rows.len().hash(&mut h);
    for r in rows {
        (r.durable, r.preview, r.revision()).hash(&mut h);
    }
    h.finish()
}

impl Tab {
    /// The reply the rows on screen came from, unless anything has changed them since.
    pub(super) fn painted_reply(&self) -> Option<u64> {
        let p = self.history.painted?;
        let untouched = !self.chat.busy
            && !self.history.historical
            && !self.history.fresh.is_pushed()
            && digest(&self.chat.rows) == p.rows;
        untouched.then_some(p.reply)
    }

    pub(super) fn note_painted(&mut self, reply: Option<u64>) {
        let settled = !self.chat.busy && self.history.pending.is_none();
        self.history.painted =
            reply
                .filter(|_| settled && !self.chat.rows.is_empty())
                .map(|reply| Painted {
                    reply,
                    rows: digest(&self.chat.rows),
                });
    }
}
