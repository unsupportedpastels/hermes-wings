//! Saves how the user arranged the sidebar in `wings-prefs.json`.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};
use wings_sidebar::model::SidebarState;
use wings_sidebar::sidebar_layout::ChatOrder;
use wings_sidebar::sidebar_order::{MAX_ORDER_ENTRIES, MAX_ORDER_OWNERS};

use crate::prefs;
use crate::workspace::WingsWorkspace;

const ORDERS_KEY: &str = "sidebar_orders";
const ORDER: &str = "order";
const FOLDED: &str = "folded";
/// Heights the Pinned section can be restored to: every pixel it can be dragged to.
const PINNED_STEPS: std::ops::RangeInclusive<u16> = 72..=1200;
const MAX_ID_BYTES: usize = 256;

type Orders = HashMap<String, Vec<String>>;

fn parse_lists(value: Option<&Value>) -> Orders {
    let clean = |s: &str| !s.is_empty() && s.len() <= MAX_ID_BYTES && !s.contains(char::is_control);
    let Some(map) = value.and_then(Value::as_object) else {
        return Orders::new();
    };
    map.iter()
        .filter(|(key, _)| clean(key))
        .take(MAX_ORDER_OWNERS)
        .filter_map(|(key, list)| {
            let ids: Vec<String> = list
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| clean(id))
                .take(MAX_ORDER_ENTRIES)
                .map(str::to_owned)
                .collect();
            (!ids.is_empty()).then(|| (key.clone(), ids))
        })
        .collect()
}

fn encode(sidebar: &SidebarState) -> Value {
    let mut folded: Vec<&String> = sidebar.fleet.closed.iter().collect();
    folded.sort_unstable();
    let saved = &sidebar.layout.chats;
    let chats: HashMap<&String, &Vec<String>> = saved.iter().map(|(k, o)| (k, &o.ids)).collect();
    let at: HashMap<&String, u64> = saved.iter().map(|(k, o)| (k, o.at_ms)).collect();
    json!({
        "projects": sidebar.layout.projects,
        "chats": chats,
        "chatsAt": at,
        "pins": sidebar.layout.pins,
        "pinsCompact": sidebar.layout.pins_compact,
        "pinsHeight": sidebar.layout.pins_height,
        "machines": { ORDER: sidebar.fleet.order, FOLDED: folded },
    })
}

/// Keeps the saved orders when another preference rewrites the file.
pub(crate) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(value) = prev.get(ORDERS_KEY).filter(|v| v.is_object()) {
        obj.insert(ORDERS_KEY.to_owned(), value.clone());
    }
}

fn load_from(path: &Path) -> Option<Value> {
    prefs::read_prefs_object(path).and_then(|mut obj| obj.remove(ORDERS_KEY))
}

fn save_to(path: &Path, sidebar: &SidebarState) -> io::Result<()> {
    prefs::enqueue_key(path, ORDERS_KEY, Some(encode(sidebar)))
}

/// Reads the saved layout once per window.
pub(crate) fn hydrate(ws: &mut WingsWorkspace, path: Option<&Path>) {
    let layout = &mut ws.workspace.sidebar.layout;
    if ws.options.state_preset.is_some() || layout.hydrated {
        return;
    }
    layout.hydrated = true;
    let path = path.map(Path::to_path_buf).or_else(prefs::default_path);
    let Some(saved) = path.and_then(|p| load_from(&p)) else {
        return;
    };
    for (key, list) in parse_lists(saved.get("projects")) {
        layout.projects.entry(key).or_insert(list);
    }
    for (key, list) in parse_lists(saved.get("pins")) {
        layout.pins.entry(key).or_insert(list);
    }
    for (key, ids) in parse_lists(saved.get("chats")) {
        let at_ms = saved["chatsAt"][&key].as_u64().unwrap_or(0);
        layout.chats.entry(key).or_insert(ChatOrder { at_ms, ids });
    }
    layout.pins_compact |= saved["pinsCompact"].as_bool().unwrap_or(false);
    let height = saved["pinsHeight"].as_f64();
    layout.pins_height = layout.pins_height.or_else(|| {
        PINNED_STEPS
            .into_iter()
            .map(<f32 as From<u16>>::from)
            .find(|h| height.is_some_and(|saved| f64::from(*h) >= saved))
    });
    let mut machines = parse_lists(saved.get("machines"));
    let fleet = &mut ws.workspace.sidebar.fleet;
    fleet.order = machines.remove(ORDER).unwrap_or_default();
    fleet
        .closed
        .extend(machines.remove(FOLDED).unwrap_or_default());
}

/// Saves the orders after a reorder.
pub(crate) fn flush(ws: &mut WingsWorkspace, path: Option<&Path>) -> bool {
    let sidebar = &mut ws.workspace.sidebar;
    let dirty =
        std::mem::take(&mut sidebar.layout.dirty) | std::mem::take(&mut sidebar.fleet.dirty);
    if !dirty || ws.options.state_preset.is_some() {
        return false;
    }
    let path = path.map(Path::to_path_buf).or_else(prefs::default_path);
    path.is_some_and(|p| save_to(&p, sidebar).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_sidebar::sidebar_layout::SidebarLayout;

    #[test]
    fn the_layout_survives_a_restart_and_other_saves() {
        let dir = std::env::temp_dir().join(format!("wings-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wings-prefs.json");
        std::fs::write(&path, r#"{"theme":"dark"}"#).unwrap();
        let ids = |raw: &str| raw.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let mut sidebar = SidebarState::default();
        let chats = ChatOrder {
            at_ms: 1_700_000_000_123,
            ids: ids("s-2 s-1"),
        };
        sidebar.layout = SidebarLayout {
            projects: HashMap::from([("local::ops".to_owned(), ids("p_2 p_1"))]),
            chats: HashMap::from([("lab::default".to_owned(), chats)]),
            pins: HashMap::from([("local::default".to_owned(), ids("ops::s default::s"))]),
            pins_compact: true,
            pins_height: Some(240.0),
            ..SidebarLayout::default()
        };
        sidebar.fleet.order = ids("nas lab");
        sidebar.fleet.closed.insert("lab".into());
        save_to(&path, &sidebar).unwrap();

        let saved = load_from(&path).unwrap();
        assert_eq!(parse_lists(saved.get("projects")), sidebar.layout.projects);
        assert_eq!(parse_lists(saved.get("pins")), sidebar.layout.pins);
        assert_eq!(saved["chatsAt"]["lab::default"], 1_700_000_000_123_u64);
        assert_eq!(
            saved["machines"],
            json!({"order": ["nas", "lab"], "folded": ["lab"]})
        );
        let whole = prefs::read_prefs_object(&path).unwrap();
        assert_eq!(whole["theme"], "dark");
        // Another preference rewriting the file keeps it.
        let mut next = Map::new();
        preserve(&whole, &mut next);
        assert_eq!(next[ORDERS_KEY], saved);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn damaged_entries_are_dropped() {
        let raw = json!({"a": ["ok", 3, "", "bad\u{7}"], "b": "text", "": ["x"], "c": []});
        let lists = parse_lists(Some(&raw));
        assert_eq!(
            lists,
            HashMap::from([("a".to_owned(), vec!["ok".to_owned()])])
        );
    }
}
