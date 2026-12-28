//! Saved state of the tool panel: its width, each chat's tabs, and per-project tree options.
//!
//! Kept in its own file beside the preferences file, so rewriting one never drops the other.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::review::api::DiffScope;
use super::{Layout, Tool};
use crate::prefs;
use crate::upstream::bridge_ops::themes::atomic_write_0600;

const FILE_NAME: &str = "wings-right-panel.json";
const MAX_FILE_BYTES: u64 = 512 * 1024;
/// Most chats and projects remembered; the oldest are dropped first.
const MAX_REMEMBERED: usize = 200;
const MAX_KEY_BYTES: usize = 4_096;

/// How the Review tool lists changes and what its commit shortcut does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReviewPrefs {
    pub(crate) scope: DiffScope,
    pub(crate) flat: bool,
    pub(crate) push: bool,
}

/// Everything the panel remembers between runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Saved {
    pub(crate) width: Option<f32>,
    chats: Vec<(String, Layout)>,
    show_ignored: Vec<String>,
    pub(crate) review: ReviewPrefs,
}

fn push_recent<T>(list: &mut Vec<T>, item: T) {
    list.push(item);
    let extra = list.len().saturating_sub(MAX_REMEMBERED);
    list.drain(..extra);
}

impl Saved {
    pub(crate) fn layout(&self, chat: &str) -> Option<&Layout> {
        self.chats.iter().find(|(k, _)| k == chat).map(|(_, l)| l)
    }

    /// Remembers `layout` for `chat`, returning `true` when anything changed.
    pub(crate) fn set_layout(&mut self, chat: &str, layout: &Layout) -> bool {
        if chat.len() > MAX_KEY_BYTES || self.layout(chat).cloned().unwrap_or_default() == *layout {
            return false;
        }
        self.chats.retain(|(k, _)| k != chat);
        if *layout != Layout::default() {
            push_recent(&mut self.chats, (chat.to_owned(), layout.clone()));
        }
        true
    }

    pub(crate) fn shows_ignored(&self, project: &str) -> bool {
        self.show_ignored.iter().any(|k| k == project)
    }

    pub(crate) fn set_shows_ignored(&mut self, project: &str, show: bool) {
        self.show_ignored.retain(|k| k != project);
        if show && project.len() <= MAX_KEY_BYTES {
            push_recent(&mut self.show_ignored, project.to_owned());
        }
    }

    fn to_value(&self) -> Value {
        let chats: Vec<Value> = self
            .chats
            .iter()
            .map(|(key, l)| {
                let kept = |t: &Tool| Tool::ALL.contains(t);
                let tabs = l.tabs.iter().copied().filter(kept).map(Tool::key);
                let front = l.front.filter(kept).map(Tool::key);
                json!({ "chat": key, "tabs": tabs.collect::<Vec<_>>(), "front": front })
            })
            .collect();
        let review = json!({
            "scope": self.review.scope.key(),
            "flat": self.review.flat,
            "push": self.review.push,
        });
        json!({
            "width": self.width,
            "chats": chats,
            "showIgnored": self.show_ignored,
            "review": review,
        })
    }

    fn from_value(value: &Value) -> Self {
        let width = value["width"].as_f64().map(|w| w as f32);
        let mut out = Self {
            width: width.filter(|w| w.is_finite() && *w > 0.0),
            ..Self::default()
        };
        let review = &value["review"];
        out.review = ReviewPrefs {
            scope: review["scope"]
                .as_str()
                .and_then(DiffScope::from_key)
                .unwrap_or_default(),
            flat: review["flat"].as_bool() == Some(true),
            push: review["push"].as_bool() == Some(true),
        };
        for row in value["chats"].as_array().map_or(&[][..], Vec::as_slice) {
            let Some(chat) = row["chat"].as_str() else {
                continue;
            };
            let mut layout = Layout::default();
            for tab in row["tabs"].as_array().map_or(&[][..], Vec::as_slice) {
                if let Some(tool) = tab.as_str().and_then(Tool::from_key) {
                    layout.add(tool);
                }
            }
            let front = row["front"].as_str().and_then(Tool::from_key);
            layout.front = front.filter(|t| layout.tabs.contains(t));
            out.set_layout(chat, &layout);
        }
        for key in value["showIgnored"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
        {
            if let Some(key) = key.as_str() {
                out.set_shows_ignored(key, true);
            }
        }
        out
    }

    pub(crate) fn load_from(path: &Path) -> Self {
        let mut raw = Vec::new();
        let read = std::fs::File::open(path)
            .and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut raw));
        if read.is_err() || raw.len() as u64 > MAX_FILE_BYTES {
            return Self::default();
        }
        serde_json::from_slice(&raw).map_or_else(|_| Self::default(), |v| Self::from_value(&v))
    }

    pub(crate) fn save_to(&self, path: &Path) -> bool {
        serde_json::to_vec(&self.to_value()).is_ok_and(|raw| atomic_write_0600(path, &raw).is_ok())
    }
}

/// Where the panel's file lives; `None` under the test isolation guards.
pub(crate) fn default_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(prefs::default_path()?.with_file_name(FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_drops_the_oldest() {
        let dir = crate::right_panel::test_gateway::Dir::new();
        let path = dir.0.join(FILE_NAME);
        let mut saved = Saved {
            width: Some(512.0),
            ..Saved::default()
        };
        let layout = Layout {
            tabs: vec![Tool::Files],
            front: Some(Tool::Files),
        };
        for n in 0..MAX_REMEMBERED + 5 {
            assert!(saved.set_layout(&format!("chat-{n}"), &layout));
        }
        saved.set_shows_ignored("p", true);
        assert!(!saved.set_layout("chat-9", &layout));
        assert!(saved.save_to(&path));
        let back = Saved::load_from(&path);
        assert_eq!(back, saved);
        assert!(back.layout("chat-0").is_none() && back.layout("chat-9").is_some());
        assert!(back.shows_ignored("p"));
        assert!(saved.set_layout("chat-9", &Layout::default()));
        assert!(saved.layout("chat-9").is_none());
    }

    #[test]
    fn damaged_files_load_as_defaults() {
        let dir = crate::right_panel::test_gateway::Dir::new();
        let path = dir.0.join(FILE_NAME);
        assert_eq!(Saved::load_from(&path), Saved::default());
        std::fs::write(&path, b"{not json").expect("write");
        assert_eq!(Saved::load_from(&path), Saved::default());
        let odd = r#"{"width":-3,"chats":[{"chat":"a","tabs":["files","nope"],"front":"nope"}]}"#;
        std::fs::write(&path, odd).expect("write");
        let saved = Saved::load_from(&path);
        assert_eq!(saved.width, None);
        let layout = saved.layout("a").expect("layout");
        assert_eq!((layout.tabs.len(), layout.front), (1, None));
    }
}
