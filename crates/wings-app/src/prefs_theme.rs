//! Saved theme: name, palette and whether light or dark follows the system.
//!
//! The palette is stored beside the name so a theme Wings does not ship paints on the first frame.
use super::{
    MAX_PREFS_BYTES, SAVE_DEBOUNCE, UiPrefs, default_path, enqueue_key, enqueue_update,
    prefs_aux::prefs_shared::update_shared_ui_prefs_to, read_prefs_object,
    schedule_shared_ui_prefs_update, update_prefs,
};
use crate::parse_skin;
use crate::theme_glue::agents::{MAX_PALETTES, Palettes, Records};
use serde_json::{Map, Value, json};
use std::{io, path::Path};
use wings_ui::custom_skin::validate_skin_name;
use wings_ui::theme_seeds::{CustomSkin, SkinSeeds};

const THEME_SYSTEM_KEY: &str = "theme_system";
const THEME_PALETTE_KEY: &str = "theme_palette";
const USER_THEMES_KEY: &str = "theme_user_themes";
const AGENT_KEY: &str = "theme_agent";
const PALETTES_KEY: &str = "theme_palettes";
/// Largest installed-theme record that is kept; a quarter of the whole preferences file.
pub(crate) const MAX_USER_THEMES_BYTES: usize = MAX_PREFS_BYTES as usize / 4;

fn encode_seeds(seeds: &SkinSeeds) -> Value {
    let mut all = seeds.colors().to_vec();
    all.push(seeds.window());
    json!(all)
}

fn parse_seeds(value: &Value) -> Option<SkinSeeds> {
    let all: Vec<u32> = value
        .as_array()?
        .iter()
        .map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
        .collect::<Option<_>>()?;
    let (window, colors) = all.split_last()?;
    Some(SkinSeeds::from_saved(colors.try_into().ok()?, *window))
}

fn encode_palette(palette: &CustomSkin) -> Value {
    json!({"light": encode_seeds(&palette.light), "dark": encode_seeds(&palette.dark)})
}

fn parse_palette(value: &Value) -> Option<CustomSkin> {
    Some(CustomSkin {
        light: parse_seeds(value.get("light")?)?,
        dark: parse_seeds(value.get("dark")?)?,
    })
}

/// Fills the theme fields of `ui`. An unknown theme without its palette reads as unset.
pub(super) fn parse(obj: &Map<String, Value>, ui: &mut UiPrefs) {
    ui.theme_system = obj.get(THEME_SYSTEM_KEY).and_then(Value::as_bool);
    let Some(name) = obj
        .get("skin")
        .and_then(Value::as_str)
        .and_then(validate_skin_name)
    else {
        return;
    };
    if let Ok(slug) = parse_skin(name) {
        ui.skin = slug.to_owned();
    } else if let Some(palette) = obj.get(THEME_PALETTE_KEY).and_then(parse_palette) {
        ui.skin = name.to_owned();
        ui.theme_palette = Some(palette);
    }
}

/// Writes the theme fields of `ui` and carries the installed themes over from `prev`.
pub(super) fn write(prev: &Map<String, Value>, ui: &UiPrefs, obj: &mut Map<String, Value>) {
    let system = ui
        .theme_system
        .or_else(|| prev.get(THEME_SYSTEM_KEY).and_then(Value::as_bool));
    if let Some(system) = system {
        obj.insert(THEME_SYSTEM_KEY.to_owned(), Value::Bool(system));
    }
    if let Some(palette) = &ui.theme_palette {
        obj.insert(THEME_PALETTE_KEY.to_owned(), encode_palette(palette));
    }
    for key in [AGENT_KEY, PALETTES_KEY] {
        if let Some(value) = prev.get(key) {
            obj.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(record) = user_themes(prev) {
        obj.insert(USER_THEMES_KEY.to_owned(), json!(record));
    }
}

/// The page's installed-theme record from an already read preferences file.
pub(crate) fn user_themes(obj: &Map<String, Value>) -> Option<&str> {
    obj.get(USER_THEMES_KEY)?
        .as_str()
        .filter(|record| record.len() <= MAX_USER_THEMES_BYTES)
}

/// Reads the installed-theme record from `path`, or from the default file.
pub(crate) fn load_user_themes(path: Option<&Path>) -> Option<String> {
    let read = |p: &Path| read_prefs_object(p).and_then(|obj| user_themes(&obj).map(str::to_owned));
    path.map_or_else(|| default_path().and_then(|p| read(&p)), read)
}

/// Saves or clears the installed-theme record in `path`, or in the default file.
pub(crate) fn save_user_themes(path: Option<&Path>, record: Option<&str>) -> io::Result<()> {
    let val = record
        .filter(|r| r.len() <= MAX_USER_THEMES_BYTES)
        .map(|r| json!(r));
    if let Some(p) = path {
        return update_prefs(p, |obj| {
            obj.remove(USER_THEMES_KEY);
            if let Some(v) = val.clone() {
                obj.insert(USER_THEMES_KEY.to_owned(), v);
            }
        });
    }
    let Some(p) = default_path() else {
        return Ok(());
    };
    enqueue_key(&p, USER_THEMES_KEY, val)
}

/// The agent shown last and the palettes of themes Wings does not ship.
pub(crate) fn load_looks(path: Option<&Path>) -> (String, Palettes) {
    let default = default_path();
    let obj = path.or(default.as_deref()).and_then(read_prefs_object);
    let obj = obj.unwrap_or_default();
    let agent = obj.get(AGENT_KEY).and_then(Value::as_str);
    let agent = crate::workspace_mutations::norm_profile(agent.unwrap_or_default()).to_owned();
    let palettes = obj.get(PALETTES_KEY).and_then(Value::as_object);
    let palettes = palettes.into_iter().flatten().filter_map(|(name, value)| {
        let name = validate_skin_name(name)?.to_owned();
        Some((name, parse_palette(value)?))
    });
    (agent, palettes.take(MAX_PALETTES).collect())
}

/// Saves what [`load_looks`] reads, and the per-agent picks when they changed.
pub(crate) fn save_looks(
    path: Option<&Path>,
    agent: &str,
    palettes: &Palettes,
    records: Option<&Records>,
) -> io::Result<()> {
    let encoded: Map<String, Value> = palettes
        .iter()
        .map(|(k, v)| (k.clone(), encode_palette(v)))
        .collect();
    if let Some(p) = path {
        update_prefs(p, |obj| {
            obj.insert(AGENT_KEY.to_owned(), json!(agent));
            obj.insert(PALETTES_KEY.to_owned(), Value::Object(encoded.clone()));
        })?;
        return match records {
            Some(records) => update_shared_ui_prefs_to(p, records).map(|_| ()),
            None => Ok(()),
        };
    }
    let Some(p) = default_path() else {
        return Ok(());
    };
    let agent = agent.to_owned();
    enqueue_update(&p, "theme_looks", SAVE_DEBOUNCE, move |obj| {
        obj.insert(AGENT_KEY.to_owned(), json!(agent));
        obj.insert(PALETTES_KEY.to_owned(), Value::Object(encoded.clone()));
    })?;
    match records {
        Some(records) => schedule_shared_ui_prefs_update(&p, records),
        None => Ok(()),
    }
}
