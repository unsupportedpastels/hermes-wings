//! The user's agent sections, which of them are folded, and the activity-notification choice.
//!
//! Desktop keeps the same three in its own storage (`user-sections.ts`, `roster-actions.ts`).
//! Which section an agent is in is not here: that is saved on the agent itself.

use std::collections::HashSet;
use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};
use wings_sidebar::agents::agent_sections::{AgentBots, AgentSection};

use super::{enqueue_key, read_prefs_object};

const KEY: &str = "agent_sections";
const MAX_SECTIONS: usize = 256;

fn read(value: &Value) -> AgentBots {
    let mut seen = HashSet::new();
    let text = |v: &Value| Some(v.as_str()?.trim().to_owned()).filter(|s| !s.is_empty());
    let rows = |key: &str| value[key].as_array().into_iter().flatten();
    let sections = rows("sections")
        .filter_map(|row| {
            let section = AgentSection {
                id: text(&row["id"])?,
                name: text(&row["name"])?,
            };
            seen.insert(section.id.clone()).then_some(section)
        })
        .take(MAX_SECTIONS)
        .collect();
    let folded = rows("folded").filter_map(Value::as_str);
    AgentBots {
        sections,
        folded: folded.take(MAX_SECTIONS).map(str::to_owned).collect(),
        activity_notes: value["activity"] == true,
        ..AgentBots::default()
    }
}

/// Loads what [`save_to`] wrote; empty when nothing was saved.
pub(crate) fn load_from(path: &Path) -> AgentBots {
    read_prefs_object(path)
        .and_then(|obj| obj.get(KEY).map(read))
        .unwrap_or_default()
}

fn encode(bots: &AgentBots) -> Value {
    let sections = bots.sections.iter();
    let sections: Vec<Value> = sections
        .map(|s| json!({"id": s.id, "name": s.name}))
        .collect();
    let mut folded: Vec<&String> = bots.folded.iter().collect();
    folded.sort();
    json!({
        "sections": sections,
        "folded": folded,
        "activity": bots.activity_notes,
    })
}

pub(crate) fn save_to(path: &Path, bots: &AgentBots) -> io::Result<()> {
    enqueue_key(path, KEY, Some(encode(bots)))
}

/// Carries the entry across whole-file saves of the other preferences.
pub(super) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(value) = prev.get(KEY).filter(|v| v.is_object()) {
        obj.insert(KEY.to_owned(), value.clone());
    }
}
