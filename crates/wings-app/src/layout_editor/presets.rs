//! Built-in layout presets and persistence for user-saved geometry templates.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, open_regular_readonly,
};

use super::grid::GridNode;

pub(crate) const FILE_NAME: &str = "wings-layout-presets.json";
const VERSION: u64 = 1;
const MAX_BYTES: u64 = 1 << 18;
pub(crate) const MAX_PRESETS: usize = 32;
const MAX_NAME_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnreadableReason {
    NewerVersion,
    Damaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadStatus {
    Ok,
    Missing,
    Unreadable(UnreadableReason),
}

#[derive(Debug)]
pub(crate) struct Loaded {
    pub(crate) presets: Vec<LayoutPreset>,
    pub(crate) status: LoadStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveError {
    TooMany,
    Unreadable(UnreadableReason),
    Io,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutPreset {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) sidebar_open: bool,
    pub(crate) right_open: bool,
    pub(crate) flipped: bool,
    pub(crate) grid: Option<GridNode>,
}

pub(crate) fn builtin(simple: bool) -> Vec<LayoutPreset> {
    if simple {
        vec![
            LayoutPreset {
                id: "sidebar-left".into(),
                name: "Sidebar left".into(),
                sidebar_open: true,
                right_open: false,
                flipped: false,
                grid: None,
            },
            LayoutPreset {
                id: "sidebar-right".into(),
                name: "Sidebar right".into(),
                sidebar_open: true,
                right_open: false,
                flipped: true,
                grid: None,
            },
        ]
    } else {
        vec![
            LayoutPreset {
                id: "default".into(),
                name: "Default".into(),
                sidebar_open: true,
                right_open: false,
                flipped: false,
                grid: None,
            },
            LayoutPreset {
                id: "overview".into(),
                name: "Overview".into(),
                sidebar_open: true,
                right_open: true,
                flipped: false,
                grid: None,
            },
            LayoutPreset {
                id: "focus".into(),
                name: "Focus".into(),
                sidebar_open: false,
                right_open: false,
                flipped: false,
                grid: None,
            },
            LayoutPreset {
                id: "sidebar-right".into(),
                name: "Sidebar right".into(),
                sidebar_open: true,
                right_open: false,
                flipped: true,
                grid: None,
            },
        ]
    }
}

pub(crate) fn is_user_id(id: &str) -> bool {
    id.starts_with("user-") && id.len() > 5
}

pub(crate) fn clean_name(raw: &str) -> String {
    let trimmed: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    if trimmed.is_empty() {
        "Custom layout".into()
    } else {
        trimmed
    }
}

pub(crate) fn make_user_id(name: &str, existing: &[LayoutPreset]) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !dash && !slug.is_empty() {
            slug.push('-');
            dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() {
        "user-custom".to_owned()
    } else {
        format!("user-{slug}")
    };
    if existing.iter().all(|p| p.id != base) {
        return base;
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if existing.iter().all(|p| p.id != candidate) {
            return candidate;
        }
    }
    format!("{base}-next")
}

pub(crate) fn default_path() -> Option<PathBuf> {
    crate::window_bounds::default_path().map(|p| p.with_file_name(FILE_NAME))
}

fn parse_preset(value: &Value) -> Option<LayoutPreset> {
    let obj = value.as_object()?;
    let id = obj.get("id")?.as_str()?;
    if !is_user_id(id) || id.len() > 80 || id.chars().any(char::is_control) {
        return None;
    }
    let name = obj.get("name")?.as_str()?;
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return None;
    }
    let sidebar_open = obj.get("sidebarOpen")?.as_bool()?;
    let right_open = obj.get("rightOpen")?.as_bool()?;
    let flipped = obj.get("flipped")?.as_bool()?;
    let grid = match obj.get("grid") {
        None | Some(Value::Null) => None,
        Some(v) => Some(GridNode::from_json(v, 0)?),
    };
    Some(LayoutPreset {
        id: id.to_owned(),
        name: clean_name(name),
        sidebar_open,
        right_open,
        flipped,
        grid,
    })
}

#[cfg(test)]
pub(crate) fn load_from(path: &Path) -> Vec<LayoutPreset> {
    load_with_status(path).presets
}

pub(crate) fn load_with_status(path: &Path) -> Loaded {
    let bad = |reason| Loaded {
        presets: Vec::new(),
        status: LoadStatus::Unreadable(reason),
    };
    let (file, len) = match open_regular_readonly(path) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                presets: Vec::new(),
                status: LoadStatus::Missing,
            };
        }
        Err(_) => return bad(UnreadableReason::Damaged),
    };
    if len > MAX_BYTES {
        return bad(UnreadableReason::Damaged);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
        return bad(UnreadableReason::Damaged);
    }
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return bad(UnreadableReason::Damaged);
    };
    match root.get("version").and_then(Value::as_u64) {
        Some(v) if v == VERSION => {}
        Some(v) if v > VERSION => return bad(UnreadableReason::NewerVersion),
        _ => return bad(UnreadableReason::Damaged),
    }
    let Some(Value::Array(items)) = root.get("presets") else {
        return bad(UnreadableReason::Damaged);
    };
    let mut out = Vec::new();
    for item in items.iter().take(MAX_PRESETS) {
        if let Some(parsed) = parse_preset(item)
            && out.iter().all(|p: &LayoutPreset| p.id != parsed.id)
        {
            out.push(parsed);
        }
    }
    Loaded {
        presets: out,
        status: LoadStatus::Ok,
    }
}

pub(crate) fn save_to(path: &Path, presets: &[LayoutPreset]) -> Result<(), SaveError> {
    if presets.len() > MAX_PRESETS {
        return Err(SaveError::TooMany);
    }
    if let LoadStatus::Unreadable(reason) = load_with_status(path).status {
        return Err(SaveError::Unreadable(reason));
    }
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent).map_err(|_| SaveError::Io)?;
    }
    let list: Vec<Value> = presets
        .iter()
        .filter(|p| is_user_id(&p.id))
        .take(MAX_PRESETS)
        .map(|p| {
            json!({
                "id": p.id,
                "name": clean_name(&p.name),
                "sidebarOpen": p.sidebar_open,
                "rightOpen": p.right_open,
                "flipped": p.flipped,
                "grid": p.grid.as_ref().map(GridNode::to_json),
            })
        })
        .collect();
    let payload = json!({ "version": VERSION, "presets": list });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|_| SaveError::Io)?;
    atomic_write_0600(path, &bytes).map_err(|_| SaveError::Io)
}
