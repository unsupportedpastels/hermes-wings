//! `wings-tabs.json`: the open tabs of every window, per gateway.
//!
//! ```text
//! { "version": 1, "gateways": { "<url>": [ {            one entry per window, the main one first
//!     "bounds": { … } or null,
//!     "front": 1,                                       the tab shown, if it is one of these
//!     "pinned": [0],
//!     "tabs": [ { "agent", "chat", "title", "draft" } ], in strip order
//!     "splits": "wings-splits 1\n…" or null            how the tabs are arranged side by side
//! } ] } }
//! ```
//!
//! `splits` is the text of `wings_shell::split_layout::SplitLayout::save`. Its chats are named by
//! [`split_id`], so every chat in it is one of `tabs`. `null` means one pane.
//!
//! Saved text is not trusted: a window that makes no sense is left out.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use wings_protocol::core::saved_tabs::SavedTab;

use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::window_bounds::{self, SavedWindowBounds};

const FILE_NAME: &str = "wings-tabs.json";
const VERSION: u64 = 1;
const MAX_BYTES: u64 = 1 << 20;
const MAX_WINDOWS: usize = 32;
const MAX_TABS: usize = 512;
const MAX_TEXT: usize = 2048;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SavedWindow {
    pub(crate) bounds: Option<SavedWindowBounds>,
    pub(crate) front: Option<usize>,
    pub(crate) pinned: Vec<usize>,
    pub(crate) tabs: Vec<SavedTab>,
    pub(crate) splits: Option<String>,
}

pub(crate) type Gateways = BTreeMap<String, Vec<SavedWindow>>;

/// The name of a chat inside `splits`.
pub(crate) fn split_id(tab: &SavedTab) -> String {
    // A valid agent never contains a slash. Keep stored names compatible and
    // put unsent drafts in a disjoint namespace, even across identical agents.
    if tab.chat.is_empty() {
        format!("/{}/{}", tab.agent, tab.draft)
    } else {
        format!("{}/{}", tab.agent, tab.chat)
    }
}

pub(crate) fn default_path() -> Option<PathBuf> {
    window_bounds::default_path().map(|path| path.with_file_name(FILE_NAME))
}

fn usable(text: &str) -> bool {
    text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
}

fn read_tab(value: &Value) -> Option<SavedTab> {
    let text = |key: &str| {
        let text = value[key].as_str().unwrap_or_default();
        usable(text).then(|| text.to_owned())
    };
    let tab = SavedTab {
        agent: text("agent")?,
        chat: text("chat")?,
        title: text("title").unwrap_or_default(),
        draft: text("draft")?,
    };
    (!tab.agent.is_empty() && tab.chat.is_empty() != tab.draft.is_empty()).then_some(tab)
}

fn read_window(value: &Value) -> Option<SavedWindow> {
    let raw = value["tabs"].as_array()?;
    // Positions shift when a damaged tab is left out.
    let mut places = vec![None; raw.len()];
    let mut tabs = Vec::new();
    for (at, tab) in raw.iter().enumerate().take(MAX_TABS) {
        if let Some(tab) = read_tab(tab) {
            places[at] = Some(tabs.len());
            tabs.push(tab);
        }
    }
    let place = |v: &Value| {
        let at = usize::try_from(v.as_u64()?).ok()?;
        places.get(at).copied().flatten()
    };
    let bounds = serde_json::to_vec(&value["bounds"]).ok();
    let pinned = value["pinned"].as_array();
    Some(SavedWindow {
        bounds: bounds.and_then(|text| window_bounds::parse_json_bytes(&text)),
        front: place(&value["front"]),
        pinned: pinned.map_or_else(Vec::new, |all| all.iter().filter_map(place).collect()),
        tabs,
        splits: value["splits"].as_str().map(str::to_owned),
    })
}

fn write_window(window: &SavedWindow) -> Value {
    let bounds = window
        .bounds
        .and_then(|b| window_bounds::serialize_json(b).ok());
    let bounds: Option<Value> = bounds.and_then(|text| serde_json::from_slice(&text).ok());
    let tabs: Vec<Value> = window
        .tabs
        .iter()
        .map(|t| json!({"agent": t.agent, "chat": t.chat, "title": t.title, "draft": t.draft}))
        .collect();
    json!({
        "bounds": bounds,
        "front": window.front,
        "pinned": window.pinned,
        "tabs": tabs,
        "splits": window.splits,
    })
}

pub(crate) fn parse(text: &[u8]) -> Gateways {
    let root: Value = serde_json::from_slice(text).unwrap_or_default();
    if root["version"].as_u64() != Some(VERSION) {
        return Gateways::new();
    }
    let gateways = root["gateways"].as_object().into_iter().flatten();
    gateways
        .filter(|(url, _)| usable(url))
        .map(|(url, windows)| {
            let windows = windows.as_array().into_iter().flatten().take(MAX_WINDOWS);
            (url.clone(), windows.filter_map(read_window).collect())
        })
        .collect()
}

pub(crate) fn serialize(gateways: &Gateways) -> String {
    let all: Map<String, Value> = gateways
        .iter()
        .filter(|(_, windows)| windows.iter().any(|w| !w.tabs.is_empty()))
        .map(|(url, windows)| (url.clone(), windows.iter().map(write_window).collect()))
        .collect();
    let mut root = json!({"version": VERSION, "gateways": all});
    let text = root.to_string();
    if text.len() as u64 <= MAX_BYTES {
        return text;
    }
    // Optional layout data must never make a readable flat list too large
    // for this version or an older version to load.
    for windows in root["gateways"]
        .as_object_mut()
        .into_iter()
        .flatten()
        .map(|(_, v)| v)
    {
        for window in windows.as_array_mut().into_iter().flatten() {
            window["splits"] = Value::Null;
        }
    }
    root.to_string()
}

pub(crate) fn load(path: &Path) -> Gateways {
    let read = || {
        is_real_dir(path.parent()?).then_some(())?;
        let (file, len) = open_regular_readonly(path).ok()?;
        let mut text = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut text).ok()?;
        (len <= MAX_BYTES && text.len() as u64 <= MAX_BYTES).then_some(text)
    };
    read().map_or_else(Gateways::new, |text| parse(&text))
}

pub(crate) fn save(path: &Path, text: &str) -> io::Result<()> {
    let bad = |m: String| io::Error::new(io::ErrorKind::InvalidInput, m);
    let dir = path.parent().ok_or_else(|| bad("no folder".into()))?;
    ensure_private_dir(dir).map_err(bad)?;
    atomic_write_0600(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_shell::split_layout::{Edge, Place, SplitLayout};

    fn tab(chat: &str) -> SavedTab {
        SavedTab {
            agent: "lab".into(),
            chat: chat.into(),
            title: format!("T {chat}"),
            draft: String::new(),
        }
    }

    #[test]
    fn a_window_comes_back_as_it_was_and_damage_is_left_out() {
        let window = SavedWindow {
            bounds: Some(SavedWindowBounds {
                mode: window_bounds::WindowMode::Maximized,
                x: 10.0,
                y: 20.0,
                width: 1400.0,
                height: 900.0,
            }),
            front: Some(1),
            pinned: vec![0],
            tabs: vec![tab("a"), tab("b")],
            splits: None,
        };
        let all = Gateways::from([
            ("http://a".to_owned(), vec![window.clone()]),
            ("http://empty".to_owned(), vec![SavedWindow::default()]),
        ]);
        let back = parse(serialize(&all).as_bytes());
        assert_eq!(back.len(), 1);
        assert_eq!(back["http://a"], [window]);

        // A damaged tab goes, and the others keep their marks.
        let text = json!({"version": 1, "gateways": {"g": [{
            "front": 2, "pinned": [0, 2, 9],
            "tabs": [{"agent": "", "chat": "x"}, {"agent": "m", "chat": "a"},
                     {"agent": "m", "chat": "b"}, {"agent": "m"}, {"agent": "m", "chat": "bad\nid"}],
        }, {"tabs": 4}]}});
        let back = parse(text.to_string().as_bytes());
        let window = &back["g"][0];
        assert_eq!((back["g"].len(), window.tabs.len()), (1, 2));
        assert_eq!((window.front, &window.pinned), (Some(1), &vec![1]));
        for text in ["", "[]", "{\"version\":2,\"gateways\":{\"g\":[]}}"] {
            assert!(parse(text.as_bytes()).is_empty());
        }
    }

    /// Splits can use the same file: their text survives, and names only saved tabs.
    #[test]
    fn a_split_layout_fits_beside_the_tabs() {
        let tabs = vec![tab("a"), tab("b")];
        let mut layout = SplitLayout::new(Some(split_id(&tabs[0])));
        layout.open(
            &split_id(&tabs[1]),
            Some(layout.panes()[0].id()),
            Place::Edge(Edge::Right),
        );
        let window = SavedWindow {
            tabs,
            splits: Some(layout.save()),
            ..SavedWindow::default()
        };
        let all = Gateways::from([("g".to_owned(), vec![window])]);
        let back = parse(serialize(&all).as_bytes())
            .remove("g")
            .expect("gateway")
            .remove(0);
        let text = back.splits.expect("splits");
        let known = |id: &str| back.tabs.iter().any(|t| split_id(t) == id);
        let restored = SplitLayout::restore(&text, known).expect("layout");
        assert_eq!(restored.save(), layout.save());
    }
}
