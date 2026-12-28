//! Remembers open terminals between runs: where they were, their names, and their recent text.
//!
//! The shells themselves end with the app. A restored tab starts a new one in the same folder
//! under the old text, and only on the gateway it was opened on. The file is readable only by the
//! user and holds nothing that opens a shell.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, Global, Task};
use serde_json::{Value, json};

use crate::prefs;
use crate::upstream::bridge_ops::themes::atomic_write_0600;

const FILE_NAME: &str = "wings-terminals.json";
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TABS: usize = 32;
const MAX_CLOSED_WINDOWS: usize = 128;
const MAX_FIELD: usize = 8 * 1024;
const MAX_HISTORY: usize = 1024 * 1024;
const SAVE_DELAY: Duration = Duration::from_millis(500);

/// One remembered terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Saved {
    /// The gateway it runs on: its saved name and its address. Both must match, as a name can be
    /// given to another machine later.
    pub(super) connection: String,
    pub(super) url: String,
    pub(super) profile: String,
    pub(super) cwd: String,
    /// The chat it was opened in.
    pub(super) chat: String,
    /// The name the user gave it, if any, and the shell's own.
    pub(super) name: Option<String>,
    pub(super) shell: String,
    pub(super) history: String,
    pub(super) front: bool,
}

impl Saved {
    fn to_value(&self) -> Value {
        json!({
            "connection": self.connection, "url": self.url, "profile": self.profile,
            "cwd": self.cwd, "chat": self.chat, "name": self.name, "shell": self.shell,
            "history": self.history, "front": self.front,
        })
    }
    fn from_value(v: &Value) -> Option<Self> {
        let text = |k: &str, max: usize| {
            let text = v[k].as_str().unwrap_or_default();
            (text.len() <= max).then(|| text.to_owned())
        };
        let clean = |k: &str| text(k, MAX_FIELD).filter(|t| !t.chars().any(char::is_control));
        Some(Self {
            connection: clean("connection")?,
            url: clean("url").filter(|u| !u.is_empty())?,
            profile: clean("profile")?,
            cwd: clean("cwd")?,
            chat: clean("chat").unwrap_or_default(),
            name: clean("name").filter(|n| !n.trim().is_empty()),
            shell: clean("shell").unwrap_or_default(),
            history: text("history", MAX_HISTORY).unwrap_or_default(),
            front: v["front"].as_bool() == Some(true),
        })
    }
}

/// Every window's terminals, and those waiting for their gateway to be used again.
#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    waiting: Vec<Saved>,
    windows: HashMap<u64, Vec<Saved>>,
    /// Recently closed windows; late reports from them are ignored (FIFO-bounded).
    closed: VecDeque<u64>,
    dirty: bool,
    save: Option<Task<()>>,
}

impl Global for Store {}

fn default_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(prefs::default_path()?.with_file_name(FILE_NAME))
}

fn load(path: &Path) -> Vec<Saved> {
    let mut raw = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut raw));
    if read.is_err() || raw.len() as u64 > MAX_FILE_BYTES {
        return Vec::new();
    }
    let value: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let rows = value["terminals"].as_array().map_or(&[][..], Vec::as_slice);
    rows.iter()
        .filter_map(Saved::from_value)
        .take(MAX_TABS)
        .collect()
}

fn write(path: &Path, tabs: &[Saved]) {
    let rows: Vec<Value> = tabs.iter().map(Saved::to_value).collect();
    if let Ok(raw) = serde_json::to_vec(&json!({ "terminals": rows })) {
        // A failure is not worth interrupting for; the next change tries again.
        let _ = atomic_write_0600(path, &raw);
    }
}

impl Store {
    pub(super) fn at(path: Option<PathBuf>) -> Self {
        Self {
            waiting: path.as_deref().map(load).unwrap_or_default(),
            path,
            ..Self::default()
        }
    }
    fn all(&self) -> Vec<Saved> {
        let mut windows: Vec<_> = self.windows.iter().collect();
        windows.sort_by_key(|(id, _)| **id);
        let open = windows.into_iter().flat_map(|(_, tabs)| tabs);
        open.chain(&self.waiting).take(MAX_TABS).cloned().collect()
    }
}

fn store(cx: &mut App) -> &mut Store {
    if !cx.has_global::<Store>() {
        cx.set_global(Store::at(default_file()));
    }
    cx.global_mut::<Store>()
}

/// Whether any terminal still waits for its gateway.
pub(super) fn is_waiting(cx: &mut App) -> bool {
    !store(cx).waiting.is_empty()
}

/// The gateway of this computer has another port each time it starts.
fn is_same_place(saved: &str, url: &str, local: bool) -> bool {
    let here = |u: &str| u.starts_with("http://127.0.0.1:") || u.starts_with("http://[::1]:");
    saved == url || (local && here(saved))
}

/// Hands over the terminals remembered for this gateway; each is given out once.
pub(super) fn take(connection: &str, url: &str, cx: &mut App) -> Vec<Saved> {
    let local = wings_protocol::local_gateway::is_registered_local(url);
    let mine = |s: &Saved| s.connection == connection && is_same_place(&s.url, url, local);
    let waiting = &mut store(cx).waiting;
    let (out, rest) = std::mem::take(waiting).into_iter().partition(mine);
    *waiting = rest;
    out
}

/// Remembers a window's terminals as they are now.
pub(super) fn put(window: u64, tabs: Vec<Saved>, cx: &mut App) {
    let store = store(cx);
    if store.closed.contains(&window) {
        return;
    }
    if store.windows.get(&window).map_or(&[][..], Vec::as_slice) == tabs {
        return;
    }
    store.windows.insert(window, tabs);
    schedule(cx);
}

/// Lets go of a closed window. Its terminals were closed with it, unless it was the last one:
/// then the next window, or the next run, gets them back.
pub(super) fn close(window: u64, last: bool, cx: &mut App) {
    let store = store(cx);
    if !store.closed.contains(&window) {
        if store.closed.len() >= MAX_CLOSED_WINDOWS {
            store.closed.pop_front();
        }
        store.closed.push_back(window);
    }
    let Some(tabs) = store.windows.remove(&window) else {
        return;
    };
    if last {
        store.waiting.extend(tabs);
    }
    schedule(cx);
}

fn schedule(cx: &mut App) {
    let waiting = store(cx);
    waiting.dirty = true;
    if waiting.save.is_some() {
        return;
    }
    let save = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(SAVE_DELAY).await;
            let job = cx.update(|cx| {
                let store = store(cx);
                store.dirty = false;
                store.path.clone().map(|path| (path, store.all()))
            });
            if let Some((path, tabs)) = job {
                let write = async move { write(&path, &tabs) };
                cx.background_executor().spawn(write).await;
            }
            // Letting go of this task stops it, so that is the last thing it does.
            let done = cx.update(|cx| {
                let store = store(cx);
                if !store.dirty {
                    store.save = None;
                }
                !store.dirty
            });
            if done {
                return;
            }
        }
    });
    store(cx).save = Some(save);
}

/// Writes what is still waiting to be written, before the app ends.
pub(super) fn flush(cx: &mut App) {
    let store = store(cx);
    if std::mem::take(&mut store.dirty)
        && let Some(path) = &store.path
    {
        write(path, &store.all());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::right_panel::test_gateway::Dir;

    #[test]
    fn only_the_gateway_of_this_computer_may_change_its_port() {
        let (old, new) = ("http://127.0.0.1:5", "http://127.0.0.1:6");
        assert!(is_same_place(old, new, true));
        assert!(!is_same_place(old, new, false));
        assert!(!is_same_place("https://gateway.example.test", new, true));
    }

    #[test]
    fn damaged_and_oversized_entries_are_dropped() {
        let dir = Dir::new();
        let path = dir.0.join(FILE_NAME);
        assert!(load(&path).is_empty());
        std::fs::write(&path, "{nope").expect("write");
        assert!(load(&path).is_empty());
        let good = Saved {
            connection: "local".into(),
            url: "http://127.0.0.1:1".into(),
            cwd: "/w".into(),
            history: "a\r\n\x1b[1mb".into(),
            name: Some("server".into()),
            ..Saved::default()
        };
        let mut rows = vec![
            json!({ "url": "" }),
            json!(3),
            json!({ "url": "u", "cwd": "/a\nrm -rf /" }),
            good.to_value(),
        ];
        rows.extend((0..100).map(|_| good.to_value()));
        let body = json!({ "terminals": rows }).to_string();
        std::fs::write(&path, body).expect("write");
        let back = load(&path);
        assert_eq!(back.len(), MAX_TABS);
        assert_eq!(back[0], good);
    }

    #[gpui::test]
    fn closed_tombstone_set_is_bounded(cx: &mut gpui::TestAppContext) {
        let total = 200u64;
        cx.update(|cx| {
            for id in 1..=total {
                close(id, false, cx);
            }
            // Most recently closed window must still be ignored by late `put`.
            put(total, vec![Saved::default()], cx);
            let s = store(cx);
            assert!(
                s.closed.len() <= 128,
                "closed tombstone count must stay bounded, got {}",
                s.closed.len()
            );
            assert!(!s.windows.contains_key(&total));
        });
    }
}
