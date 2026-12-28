//! Output of the agent's background processes, kept so a read-only terminal opened later can show
//! what it missed (Desktop `terminal/agent-terminal-stream.ts`). Bounded per process and in all.

use std::sync::atomic::{AtomicU64, Ordering};

/// Most text kept for one process; trimmed in larger steps so that a busy one stays cheap.
const MAX_TEXT: usize = 256 * 1024;
const TRIM_AT: usize = MAX_TEXT + MAX_TEXT / 4;
const MAX_PROCESSES: usize = 24;
const MAX_TOTAL: usize = 2 * 1024 * 1024;
const MAX_CLOSED: usize = 64;

/// How far a reader has got in one process's output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    edition: u64,
    end: u64,
}

/// Output a reader has not seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub text: String,
    /// The text replaces everything read before.
    pub restart: bool,
    pub position: Position,
}

#[derive(Clone, Debug)]
struct Stream {
    id: String,
    /// Differs from every earlier stream, so an old position is never mistaken for a new one.
    edition: u64,
    /// The command, shown above the output.
    header: String,
    text: String,
    /// Bytes removed from the front of `text`.
    dropped: u64,
    /// The last complete copy the gateway sent.
    snapshot: String,
}

/// The processes of one chat, least recently written first.
#[derive(Clone, Debug, Default)]
pub struct AgentOutput {
    streams: Vec<Stream>,
    closed: Vec<String>,
}

fn next_edition() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Keeps the newest `max` bytes, starting at a whole character, and returns how many went.
fn trim_front(text: &mut String, max: usize) -> u64 {
    let mut cut = text.len().saturating_sub(max);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
    cut as u64
}

impl AgentOutput {
    /// The process's stream, made if needed and moved to the most recent place.
    fn stream(&mut self, id: &str) -> &mut Stream {
        let found = self.streams.iter().position(|s| s.id == id);
        let stream = found.map_or_else(
            || Stream {
                id: id.to_owned(),
                edition: next_edition(),
                header: String::new(),
                text: String::new(),
                dropped: 0,
                snapshot: String::new(),
            },
            |at| self.streams.remove(at),
        );
        self.streams.push(stream);
        let last = self.streams.len() - 1;
        &mut self.streams[last]
    }

    fn evict(&mut self) {
        let size = |s: &Stream| s.text.len() + s.snapshot.len();
        let mut total: usize = self.streams.iter().map(size).sum();
        while self.streams.len() > MAX_PROCESSES || (total > MAX_TOTAL && self.streams.len() > 1) {
            total -= size(&self.streams.remove(0));
        }
    }

    /// Adds live output.
    pub fn append(&mut self, id: &str, chunk: &str) {
        if id.is_empty() || chunk.is_empty() {
            return;
        }
        let stream = self.stream(id);
        stream.text.push_str(chunk);
        if stream.text.len() > TRIM_AT {
            stream.dropped += trim_front(&mut stream.text, MAX_TEXT);
        }
        self.evict();
    }

    /// Whether [`Self::sync`] would change anything.
    pub fn needs_sync(&self, id: &str, output: &str) -> bool {
        let stream = self.streams.iter().find(|s| s.id == id);
        stream.is_none_or(|s| s.header.is_empty() || s.snapshot != output)
    }

    /// Takes in the command and the complete recent output from the process list. Only what live
    /// output did not bring already is added.
    pub fn sync(&mut self, id: &str, command: &str, output: &str) {
        if id.is_empty() {
            return;
        }
        let stream = self.stream(id);
        if stream.header.is_empty() {
            stream.header = format!("$ {}\r\n", command.trim());
            stream.text.insert_str(0, &stream.header);
            stream.edition = next_edition();
        }
        let output = if output.len() > MAX_TEXT {
            let mut tail = output.to_owned();
            trim_front(&mut tail, MAX_TEXT);
            tail
        } else {
            output.to_owned()
        };
        let body = stream.text.strip_prefix(&stream.header);
        let body = body.unwrap_or(&stream.text);
        if !output.is_empty() && !body.ends_with(&output) {
            if let Some(more) = output.strip_prefix(body) {
                stream.text.push_str(more);
            } else if let Some(more) = output
                .strip_prefix(&stream.snapshot)
                .filter(|_| !stream.snapshot.is_empty())
            {
                stream.text.push_str(more);
            } else {
                // The gateway's own window moved past what is shown here.
                stream.text = format!("{}{output}", stream.header);
                (stream.dropped, stream.edition) = (0, next_edition());
            }
        }
        stream.snapshot = output;
        self.evict();
    }

    /// What came after `seen`; `None` when there is nothing new.
    pub fn unread(&self, id: &str, seen: Position) -> Option<Unread> {
        let stream = self.streams.iter().find(|s| s.id == id)?;
        let position = Position {
            edition: stream.edition,
            end: stream.dropped + stream.text.len() as u64,
        };
        if position == seen {
            return None;
        }
        let from = (seen.edition == stream.edition)
            .then(|| seen.end.checked_sub(stream.dropped))
            .flatten()
            .and_then(|at| stream.text.get(usize::try_from(at).ok()?..));
        Some(Unread {
            text: from.unwrap_or(&stream.text).to_owned(),
            restart: from.is_none(),
            position,
        })
    }

    /// Notes that the agent closed the terminal showing `id`. The process keeps running.
    pub(in crate::core) fn close(&mut self, id: &str) {
        if !id.is_empty() && self.closed.len() < MAX_CLOSED {
            self.closed.push(id.to_owned());
        }
    }
    pub fn has_closed(&self) -> bool {
        !self.closed.is_empty()
    }
    pub fn take_closed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(out: &AgentOutput, id: &str) -> String {
        out.unread(id, Position::default())
            .map_or_else(String::new, |u| u.text)
    }

    #[test]
    fn readers_get_each_part_once() {
        let mut out = AgentOutput::default();
        out.append("p", "one ");
        let first = out.unread("p", Position::default()).expect("output");
        assert!(first.restart && first.text == "one ");
        assert_eq!(out.unread("p", first.position), None);
        out.append("p", "two");
        let more = out.unread("p", first.position).expect("more");
        assert_eq!((more.text.as_str(), more.restart), ("two", false));
        assert_eq!(out.unread("other", Position::default()), None);
    }

    #[test]
    fn the_list_adds_only_what_was_missed() {
        let mut out = AgentOutput::default();
        out.append("p", "a\nb\n");
        assert!(out.needs_sync("p", "a\nb\n"));
        out.sync("p", "make", "a\nb\n");
        assert_eq!(all(&out, "p"), "$ make\r\na\nb\n");
        assert!(!out.needs_sync("p", "a\nb\n"));
        out.sync("p", "make", "a\nb\nc\n");
        assert_eq!(all(&out, "p"), "$ make\r\na\nb\nc\n");
        // An older copy that is already shown changes nothing.
        out.sync("p", "make", "b\nc\n");
        assert_eq!(all(&out, "p"), "$ make\r\na\nb\nc\n");
        let seen = out
            .unread("p", Position::default())
            .expect("output")
            .position;
        out.sync("p", "make", "x\ny\n");
        let fresh = out.unread("p", seen).expect("replaced");
        assert!(fresh.restart && fresh.text == "$ make\r\nx\ny\n");
    }

    #[test]
    fn memory_is_bounded() {
        let mut out = AgentOutput::default();
        let chunk = "é".repeat(5_000);
        for _ in 0..100 {
            out.append("busy", &chunk);
        }
        let kept = all(&out, "busy");
        assert!(kept.len() <= TRIM_AT && kept.len() >= MAX_TEXT - 2);
        for n in 0..200 {
            out.append(&format!("p{n}"), &"x".repeat(200 * 1024));
        }
        let total: usize = out.streams.iter().map(|s| s.text.len()).sum();
        assert!(total <= MAX_TOTAL && out.streams.len() <= MAX_PROCESSES);
        assert!(!all(&out, "p199").is_empty());
    }
}
