//! Auxiliary `wings-prefs.json` keys (`portal_accent`, `composer_autopredict`,
//! `agent_order_by_machine`) and guest `uiPreferences.write` value parsers kept
//! alongside `prefs.rs` so `UiPrefs` stays compatible with struct-literal callers.
use super::{default_path, enqueue_default_key, read_prefs_object, update_prefs};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use wings_sidebar::SidebarStyle;
use wings_sidebar::agents::agent_order::sanitize_agent_order_map;
use wings_ui::PortalAccent;
#[path = "prefs_shared.rs"]
pub(crate) mod prefs_shared;
pub use prefs_shared::*;
/// Auxiliary JSON key storing the persisted [`PortalAccent`] slug.
pub const PORTAL_ACCENT_KEY: &str = "portal_accent";
/// Auxiliary JSON key storing whether composer autopredict is enabled (default `true`).
pub const COMPOSER_AUTOPREDICT_KEY: &str = "composer_autopredict";
/// Auxiliary JSON key storing whether the thread timeline rail is hidden (default `false`).
pub const HIDE_THREAD_TIMELINE_KEY: &str = "hide_thread_timeline";
/// Auxiliary JSON key storing whether clicked links always open externally (default `false`).
pub const ALWAYS_EXTERNAL_LINKS_KEY: &str = "always_external_links";
/// Auxiliary JSON key storing per-machine custom sidebar agent ordering.
pub const AGENT_ORDER_BY_MACHINE_KEY: &str = "agent_order_by_machine";
/// Auxiliary JSON key storing the persisted [`SidebarStyle`] slug (omitted for `cards`).
pub(crate) const SIDEBAR_STYLE_KEY: &str = "sidebar_style";
pub(crate) const PORTAL_ACCENT_PREF_KEY: &str = "hermes.desktop.portalAccent.v1";
pub(crate) const COMPOSER_AUTOPREDICT_PREF_KEY: &str = "hermes.desktop.composerAutopredict.v1";
pub(crate) const HIDE_THREAD_TIMELINE_PREF_KEY: &str = "hermes.desktop.hideThreadTimeline";
pub(crate) const ALWAYS_EXTERNAL_LINKS_PREF_KEY: &str = "hermes.desktop.alwaysExternalLinks.v1";
pub(crate) const PORTAL_SIDEBAR_STYLE_PREF_KEY: &str = "hermes.desktop.portalSidebarStyle.v1";
/// Parses one of the eight canonical [`PortalAccent`] slug names (trimming
/// ASCII whitespace and ignoring ASCII case) or a strict `#rrggbb` custom hex
/// color; rejects unknown or malformed strings.
pub fn parse_portal_accent(raw: &str) -> Option<PortalAccent> {
    if let Some(rgb) = wings_ui::custom_skin::parse_hex_rgb(raw) {
        return Some(PortalAccent::Custom(rgb));
    }
    let normalized = raw.trim().to_ascii_lowercase();
    (!normalized.starts_with('#'))
        .then(|| PortalAccent::from_name(&normalized))
        .flatten()
}
/// Parses an inbound `hermes.desktop.portalAccent.v1` JSON payload into
/// `(resolved_accent, persisted_slot)`.
///
/// Upstream encodes the default `blue` accent as `null` (key removal), so
/// `Value::Null` resolves to `PortalAccent::default()` and clears the stored key.
pub(crate) fn parse_portal_accent_value(
    value: &Value,
) -> Option<(PortalAccent, Option<PortalAccent>)> {
    match value {
        Value::Null => Some((PortalAccent::default(), None)),
        Value::String(raw) => parse_portal_accent(raw).map(|accent| (accent, Some(accent))),
        _ => None,
    }
}
fn parse_bool_pref(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("true") {
                Some(true)
            } else if trimmed.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}
fn parse_bool_write(value: &Value, default: bool) -> Option<bool> {
    if value.is_null() {
        Some(default)
    } else {
        parse_bool_pref(value)
    }
}
/// Parses `hermes.desktop.composerAutopredict.v1` (`null` resets to `true`).
pub(crate) fn parse_composer_autopredict_write(value: &Value) -> Option<bool> {
    parse_bool_write(value, true)
}
/// Parses `hermes.desktop.hideThreadTimeline` (`null` resets to `false`).
pub(crate) fn parse_hide_thread_timeline_write(value: &Value) -> Option<bool> {
    parse_bool_write(value, false)
}
/// Parses `hermes.desktop.alwaysExternalLinks.v1` (`null` resets to `false`).
pub(crate) fn parse_always_external_links_write(value: &Value) -> Option<bool> {
    parse_bool_write(value, false)
}
/// Parses `hermes.desktop.portalSidebarStyle.v1` (`null` and `""` reset to [`SidebarStyle::Cards`]).
pub(crate) fn parse_sidebar_style_write(value: &Value) -> Option<SidebarStyle> {
    match value {
        Value::Null => Some(SidebarStyle::Cards),
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("cards") {
                Some(SidebarStyle::Cards)
            } else if trimmed.eq_ignore_ascii_case("slim") {
                Some(SidebarStyle::Slim)
            } else if trimmed.eq_ignore_ascii_case("rows") {
                Some(SidebarStyle::Rows)
            } else {
                None
            }
        }
        _ => None,
    }
}
fn parse_agent_order_by_machine(value: &Value) -> Option<HashMap<String, Vec<String>>> {
    let raw = value
        .as_object()?
        .iter()
        .filter_map(|(machine, list)| {
            let entries = list
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            Some((machine.clone(), entries))
        })
        .collect();
    Some(sanitize_agent_order_map(&raw))
}
fn encode_agent_order_by_machine(order: &HashMap<String, Vec<String>>) -> Value {
    let sorted: BTreeMap<&str, &Vec<String>> = order.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let mut obj = Map::with_capacity(sorted.len());
    for (machine, entries) in sorted {
        let items = entries.iter().cloned().map(Value::String).collect();
        obj.insert(machine.to_owned(), Value::Array(items));
    }
    Value::Object(obj)
}
/// Copies valid `portal_accent`, `composer_autopredict`, and `agent_order_by_machine`
/// keys from `prev` into `obj` during [`super::save_to`].
pub(crate) fn preserve_aux_keys(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(accent) = prev
        .get(PORTAL_ACCENT_KEY)
        .and_then(Value::as_str)
        .and_then(parse_portal_accent)
    {
        obj.insert(
            PORTAL_ACCENT_KEY.to_owned(),
            Value::String(accent.to_string()),
        );
    }
    for key in [
        COMPOSER_AUTOPREDICT_KEY,
        HIDE_THREAD_TIMELINE_KEY,
        ALWAYS_EXTERNAL_LINKS_KEY,
    ] {
        if let Some(flag) = prev.get(key).and_then(parse_bool_pref) {
            obj.insert(key.to_owned(), Value::Bool(flag));
        }
    }
    if let Some(style) = prev
        .get(SIDEBAR_STYLE_KEY)
        .and_then(parse_sidebar_style_write)
        .filter(|s| *s != SidebarStyle::Cards)
    {
        obj.insert(
            SIDEBAR_STYLE_KEY.to_owned(),
            Value::String(style.as_pref_str().to_owned()),
        );
    }
    if let Some(order) = prev
        .get(AGENT_ORDER_BY_MACHINE_KEY)
        .and_then(parse_agent_order_by_machine)
        .filter(|map| !map.is_empty())
    {
        obj.insert(
            AGENT_ORDER_BY_MACHINE_KEY.to_owned(),
            encode_agent_order_by_machine(&order),
        );
    }
    prefs_shared::preserve_shared_ui_prefs(prev, obj);
    crate::prefs_embeds::preserve_embed_keys(prev, obj);
    crate::sidebar_order_glue::preserve(prev, obj);
    crate::backdrop::preserve_last_artwork(prev, obj);
    crate::usage_offer::preserve_put_away(prev, obj);
    crate::workspace::stage_pill::menu::preserve(prev, obj);
    crate::new_chat_models::preserve(prev, obj);
}
/// Loads persisted `portal_accent` from `path`, returning `None` when missing,
/// unreadable, or not a canonical [`PortalAccent`] slug or strict `#rrggbb` hex
/// (callers should use [`PortalAccent::default`]).
pub fn load_portal_accent_from(path: &Path) -> Option<PortalAccent> {
    read_prefs_object(path)?
        .get(PORTAL_ACCENT_KEY)
        .and_then(Value::as_str)
        .and_then(parse_portal_accent)
}
/// Atomically persists or clears (`None`) `portal_accent` in `path` while
/// preserving sibling `UiPrefs` and auxiliary keys.
pub fn save_portal_accent_to(path: &Path, accent: Option<PortalAccent>) -> io::Result<()> {
    update_prefs(path, |obj| match accent {
        Some(v) => {
            obj.insert(PORTAL_ACCENT_KEY.to_owned(), Value::String(v.to_string()));
        }
        None => {
            obj.remove(PORTAL_ACCENT_KEY);
        }
    })
}
/// Loads persisted `portal_accent` from [`default_path`], returning `None`
/// under isolation guards or when missing/invalid.
pub fn load_portal_accent() -> Option<PortalAccent> {
    default_path().and_then(|p| load_portal_accent_from(&p))
}
/// Atomically persists or clears `portal_accent` in [`default_path`]. Returns
/// `false` under isolation guards (`real_web_view_denied() || os_keychain_denied()`)
/// or on write error.
pub fn save_portal_accent(accent: Option<PortalAccent>) -> bool {
    enqueue_default_key(
        PORTAL_ACCENT_KEY,
        accent.map(|v| Value::String(v.to_string())),
    )
}
fn load_bool_from(path: &Path, key: &str, default: bool) -> bool {
    read_prefs_object(path)
        .and_then(|obj| obj.get(key).and_then(parse_bool_pref))
        .unwrap_or(default)
}
fn save_bool_to(path: &Path, key: &str, value: bool) -> io::Result<()> {
    update_prefs(path, |obj| {
        obj.insert(key.to_owned(), Value::Bool(value));
    })
}
/// Loads persisted `composer_autopredict` from `path`, defaulting to `true`
/// when missing, unreadable, `null`, or unrecognized.
pub fn load_composer_autopredict_from(path: &Path) -> bool {
    load_bool_from(path, COMPOSER_AUTOPREDICT_KEY, true)
}
/// Atomically persists `composer_autopredict` in `path` while preserving
/// sibling `UiPrefs` and auxiliary keys.
pub fn save_composer_autopredict_to(path: &Path, enabled: bool) -> io::Result<()> {
    save_bool_to(path, COMPOSER_AUTOPREDICT_KEY, enabled)
}
/// Loads persisted `composer_autopredict` from [`default_path`], returning
/// `true` under isolation guards or when missing/invalid.
pub fn load_composer_autopredict() -> bool {
    default_path().is_none_or(|p| load_composer_autopredict_from(&p))
}
/// Atomically persists `composer_autopredict` in [`default_path`]. Returns
/// `false` under isolation guards (`real_web_view_denied() || os_keychain_denied()`)
/// or on write error.
pub fn save_composer_autopredict(enabled: bool) -> bool {
    enqueue_default_key(COMPOSER_AUTOPREDICT_KEY, Some(Value::Bool(enabled)))
}
/// Loads persisted `hide_thread_timeline` from `path`, defaulting to `false`.
pub fn load_hide_thread_timeline_from(path: &Path) -> bool {
    load_bool_from(path, HIDE_THREAD_TIMELINE_KEY, false)
}
/// Atomically persists `hide_thread_timeline` in `path`, preserving sibling keys.
pub fn save_hide_thread_timeline_to(path: &Path, hidden: bool) -> io::Result<()> {
    save_bool_to(path, HIDE_THREAD_TIMELINE_KEY, hidden)
}
/// Loads persisted `hide_thread_timeline` from [`default_path`] (default `false`).
pub fn load_hide_thread_timeline() -> bool {
    default_path().is_some_and(|p| load_hide_thread_timeline_from(&p))
}
/// Atomically persists `hide_thread_timeline` in [`default_path`]; returns `false`
/// in `cfg(test)`, under isolation guards, or on write error.
pub fn save_hide_thread_timeline(hidden: bool) -> bool {
    !cfg!(test) && enqueue_default_key(HIDE_THREAD_TIMELINE_KEY, Some(Value::Bool(hidden)))
}
/// Loads persisted `always_external_links` from `path`, defaulting to `false`.
pub fn load_always_external_links_from(path: &Path) -> bool {
    load_bool_from(path, ALWAYS_EXTERNAL_LINKS_KEY, false)
}
/// Atomically persists `always_external_links` in `path`, preserving sibling keys.
pub fn save_always_external_links_to(path: &Path, enabled: bool) -> io::Result<()> {
    save_bool_to(path, ALWAYS_EXTERNAL_LINKS_KEY, enabled)
}
/// Loads persisted `always_external_links` from [`default_path`] (default `false`).
pub fn load_always_external_links() -> bool {
    !cfg!(test) && default_path().is_some_and(|p| load_always_external_links_from(&p))
}
/// Atomically persists `always_external_links` in [`default_path`]; `false` in `cfg(test)`.
pub fn save_always_external_links(enabled: bool) -> bool {
    !cfg!(test) && enqueue_default_key(ALWAYS_EXTERNAL_LINKS_KEY, Some(Value::Bool(enabled)))
}
pub(crate) fn persist_portal_accent_at(path: Option<&Path>, accent: Option<PortalAccent>) {
    let _ = path.map_or_else(
        || save_portal_accent(accent),
        |p| save_portal_accent_to(p, accent).is_ok(),
    );
}
pub(crate) fn persist_bool_at(path: Option<&Path>, key: &str, value: bool) {
    let _ = match path {
        Some(p) => save_bool_to(p, key, value).is_ok(),
        None => !cfg!(test) && enqueue_default_key(key, Some(Value::Bool(value))),
    };
}
pub(crate) fn persist_composer_autopredict_at(path: Option<&Path>, enabled: bool) {
    persist_bool_at(path, COMPOSER_AUTOPREDICT_KEY, enabled);
}
pub(crate) fn persist_hide_thread_timeline_at(path: Option<&Path>, hidden: bool) {
    persist_bool_at(path, HIDE_THREAD_TIMELINE_KEY, hidden);
}
/// Loads persisted `agent_order_by_machine` from `path`, returning an empty map
/// when missing, unreadable, invalid, or rejected by path hardening.
pub fn load_agent_order_by_machine_from(path: &Path) -> HashMap<String, Vec<String>> {
    read_prefs_object(path)
        .and_then(|obj| {
            obj.get(AGENT_ORDER_BY_MACHINE_KEY)
                .and_then(parse_agent_order_by_machine)
        })
        .unwrap_or_default()
}
/// Atomically persists or clears (when empty) sanitized `agent_order_by_machine`
/// in `path` while preserving sibling `UiPrefs` and auxiliary keys.
pub fn save_agent_order_by_machine_to(
    path: &Path,
    order: &HashMap<String, Vec<String>>,
) -> io::Result<()> {
    let clean = sanitize_agent_order_map(order);
    update_prefs(path, |obj| {
        if clean.is_empty() {
            obj.remove(AGENT_ORDER_BY_MACHINE_KEY);
        } else {
            obj.insert(
                AGENT_ORDER_BY_MACHINE_KEY.to_owned(),
                encode_agent_order_by_machine(&clean),
            );
        }
    })
}
/// Loads persisted `agent_order_by_machine` from [`default_path`], returning an
/// empty map under isolation guards or when missing/invalid.
pub fn load_agent_order_by_machine() -> HashMap<String, Vec<String>> {
    default_path().map_or_else(HashMap::new, |p| load_agent_order_by_machine_from(&p))
}
/// Atomically persists sanitized `agent_order_by_machine` in [`default_path`].
/// Returns `false` under isolation guards or on write error.
pub fn save_agent_order_by_machine(order: &HashMap<String, Vec<String>>) -> bool {
    let clean = sanitize_agent_order_map(order);
    let val = (!clean.is_empty()).then(|| encode_agent_order_by_machine(&clean));
    enqueue_default_key(AGENT_ORDER_BY_MACHINE_KEY, val)
}
pub(crate) fn persist_agent_order_by_machine_at(
    path: Option<&Path>,
    order: &HashMap<String, Vec<String>>,
) -> bool {
    match path {
        Some(p) => save_agent_order_by_machine_to(p, order).is_ok(),
        None => save_agent_order_by_machine(order),
    }
}
/// Loads persisted `sidebar_style` from `path`, defaulting to [`SidebarStyle::Cards`].
pub fn load_sidebar_style_from(path: &Path) -> SidebarStyle {
    read_prefs_object(path)
        .and_then(|obj| {
            obj.get(SIDEBAR_STYLE_KEY)
                .and_then(Value::as_str)
                .map(|raw| SidebarStyle::from_pref_str(&raw.trim().to_ascii_lowercase()))
        })
        .unwrap_or_default()
}
/// Atomically persists (`slim`/`rows`) or removes (`cards`) `sidebar_style` in `path`.
pub fn save_sidebar_style_to(path: &Path, style: SidebarStyle) -> io::Result<()> {
    update_prefs(path, |obj| {
        if style == SidebarStyle::Cards {
            obj.remove(SIDEBAR_STYLE_KEY);
        } else {
            obj.insert(
                SIDEBAR_STYLE_KEY.to_owned(),
                Value::String(style.as_pref_str().to_owned()),
            );
        }
    })
}
/// Loads persisted `sidebar_style` from [`default_path`]; returns `Cards` in `cfg(test)`.
pub fn load_sidebar_style() -> SidebarStyle {
    if cfg!(test) {
        return SidebarStyle::Cards;
    }
    default_path().map_or_else(SidebarStyle::default, |p| load_sidebar_style_from(&p))
}
/// Atomically persists `sidebar_style` in [`default_path`]; returns `false` in `cfg(test)`.
pub fn save_sidebar_style(style: SidebarStyle) -> bool {
    let val = (style != SidebarStyle::Cards).then(|| Value::String(style.as_pref_str().to_owned()));
    !cfg!(test) && enqueue_default_key(SIDEBAR_STYLE_KEY, val)
}
pub(crate) fn persist_sidebar_style_at(path: Option<&Path>, style: SidebarStyle) {
    let _ = match path {
        Some(p) => save_sidebar_style_to(p, style).is_ok(),
        None => save_sidebar_style(style),
    };
}

/// Shared UI preference keys read/written by the native model picker.
pub(crate) const PICKER_KEY_VISIBLE: &str = "hermes.desktop.visible-models";
pub(crate) const PICKER_KEY_KNOWN: &str = "hermes.desktop.known-models";
pub(crate) const PICKER_KEY_FAVORITES: &str = "hermes.desktop.favorite-models";
pub(crate) const PICKER_KEY_COLLAPSED: &str = "hermes.desktop.collapsed-providers";
pub(crate) const PICKER_KEY_PRESETS: &str = "hermes.desktop.model-presets";
pub(crate) const PICKER_KEY_CUSTOM: &str = "hermes.desktop.custom-models";
pub(crate) const PICKER_KEY_RECENTS: &str = "hermes.desktop.modelPicker.recents.v1";
pub(crate) const PICKER_KEY_DENSITY: &str = "hermes.desktop.portalDensity.v1";
pub(crate) const PICKER_KEY_PRICES: &str = "hermes.desktop.model-pricing.v1";
const MAX_CUSTOM_MODELS: usize = 256;
const MAX_RECENT_MODELS: usize = 24;

/// Saved per-model preset from `hermes.desktop.model-presets`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct SavedModelPreset {
    pub effort: Option<String>,
    pub service_tier: Option<String>,
}

pub(crate) fn picker_parse_string_array(raw: Option<&String>) -> Option<Vec<String>> {
    let val: Value = serde_json::from_str(raw?).ok()?;
    Some(
        val.as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    )
}

pub(crate) fn picker_parse_ordered_favorites(raw: Option<&String>) -> Vec<String> {
    use std::collections::HashSet;
    use wings_composer::model::model_picker_usage::picker_model_key;
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for item in picker_parse_string_array(raw).unwrap_or_default() {
        let Some((p, m)) = item.split_once("::").filter(|(_, m)| !m.is_empty()) else {
            continue;
        };
        let key = picker_model_key(p, m);
        if seen.insert(key.clone()) {
            out.push(key);
        }
    }
    out
}

pub(crate) fn picker_parse_presets(raw: Option<&String>) -> BTreeMap<String, SavedModelPreset> {
    use wings_composer::model::model_picker_usage::picker_model_key;
    let Some(val) = raw.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return BTreeMap::new();
    };
    let str_opt = |v: &Value, k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let mut out = BTreeMap::new();
    for (k, v) in val.as_object().into_iter().flatten() {
        let Some((p, m)) = k.split_once("::").filter(|(_, m)| !m.is_empty()) else {
            continue;
        };
        let effort = str_opt(v, "effort");
        let fast = |f| if f { "priority" } else { "normal" }.to_owned();
        let service_tier =
            str_opt(v, "serviceTier").or_else(|| v.get("fast").and_then(Value::as_bool).map(fast));
        if effort.is_some() || service_tier.is_some() {
            out.insert(
                picker_model_key(p, m),
                SavedModelPreset {
                    effort,
                    service_tier,
                },
            );
        }
    }
    out
}

pub(crate) fn picker_encode_presets(map: &BTreeMap<String, SavedModelPreset>) -> Option<String> {
    if map.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    for (k, p) in map {
        let mut entry = Map::new();
        if let Some(ref e) = p.effort {
            entry.insert("effort".into(), Value::String(e.clone()));
        }
        if let Some(ref t) = p.service_tier {
            entry.insert("serviceTier".into(), Value::String(t.clone()));
        }
        if !entry.is_empty() {
            obj.insert(k.clone(), Value::Object(entry));
        }
    }
    (!obj.is_empty()).then(|| Value::Object(obj).to_string())
}

pub(crate) fn picker_parse_custom_models(
    raw: Option<&String>,
) -> Vec<wings_composer::model::CustomModelEntry> {
    use std::collections::HashSet;
    use wings_composer::model::CustomModelEntry;
    use wings_protocol::core::picker_usage::is_valid_custom_model_slug;
    let Some(arr) = raw
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
    else {
        return Vec::new();
    };
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for item in arr.into_iter().take(MAX_CUSTOM_MODELS) {
        let Some(provider) = item
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(model) = item
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_custom_model_slug(s))
        else {
            continue;
        };
        if seen.insert((provider.to_ascii_lowercase(), model.to_owned())) {
            out.push(CustomModelEntry {
                provider: provider.to_owned(),
                model: model.to_owned(),
            });
        }
    }
    out
}

pub(crate) fn picker_encode_custom_models(
    items: &[wings_composer::model::CustomModelEntry],
) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let arr: Vec<Value> = items
        .iter()
        .take(MAX_CUSTOM_MODELS)
        .map(|c| {
            let mut m = Map::new();
            m.insert("model".into(), Value::String(c.model.clone()));
            m.insert("provider".into(), Value::String(c.provider.clone()));
            Value::Object(m)
        })
        .collect();
    Some(Value::Array(arr).to_string())
}

pub(crate) fn picker_parse_recent_models(
    raw: Option<&String>,
) -> Vec<wings_composer::model::RecentModelEntry> {
    use std::collections::HashSet;
    use wings_composer::model::RecentModelEntry;
    let Some(arr) = raw
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
    else {
        return Vec::new();
    };
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for item in arr {
        let Some(key) = item
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let at_ms = item.get("at").and_then(Value::as_u64).unwrap_or(0);
        if seen.insert(key.to_owned()) {
            out.push(RecentModelEntry {
                key: key.to_owned(),
                at_ms,
            });
        }
    }
    out.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| a.key.cmp(&b.key)));
    out.truncate(MAX_RECENT_MODELS);
    out
}

pub(crate) fn picker_encode_recent_models(
    items: &[wings_composer::model::RecentModelEntry],
) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let arr: Vec<Value> = items
        .iter()
        .take(MAX_RECENT_MODELS)
        .map(|r| {
            let mut m = Map::new();
            m.insert("at".into(), Value::Number(r.at_ms.into()));
            m.insert("key".into(), Value::String(r.key.clone()));
            Value::Object(m)
        })
        .collect();
    Some(Value::Array(arr).to_string())
}

pub(crate) fn picker_record_recent(
    list: &mut Vec<wings_composer::model::RecentModelEntry>,
    key: String,
    at_ms: u64,
) {
    list.retain(|r| r.key != key);
    list.insert(0, wings_composer::model::RecentModelEntry { key, at_ms });
    list.truncate(MAX_RECENT_MODELS);
}

/// Returns `true` when `key` affects model-picker prefs.
pub(crate) fn is_picker_pref_key(key: &str) -> bool {
    matches!(
        key,
        PICKER_KEY_VISIBLE
            | PICKER_KEY_KNOWN
            | PICKER_KEY_FAVORITES
            | PICKER_KEY_COLLAPSED
            | PICKER_KEY_PRESETS
            | PICKER_KEY_CUSTOM
            | PICKER_KEY_RECENTS
            | PICKER_KEY_DENSITY
            | PICKER_KEY_PRICES
    )
}

/// Parsed subset of Desktop `shared_ui_prefs` consumed by the native model picker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PickerPrefs {
    pub visible: Option<std::collections::BTreeSet<String>>,
    pub known: Option<std::collections::BTreeSet<String>>,
    pub favorites: Vec<String>,
    pub collapsed: std::collections::BTreeSet<String>,
    pub presets: BTreeMap<String, SavedModelPreset>,
    pub custom_models: Vec<wings_composer::model::CustomModelEntry>,
    pub recent_models: Vec<wings_composer::model::RecentModelEntry>,
    pub density: wings_composer::model::ModelPickerDensity,
    /// Settings, Appearance, Model prices; off unless turned on.
    pub show_prices: bool,
}

impl PickerPrefs {
    pub(crate) fn from_shared(shared: &SharedUiPrefs) -> Self {
        use wings_composer::model::ModelPickerDensity;
        let density = match portal_density(shared) {
            PortalDensity::Compact => ModelPickerDensity::Compact,
            PortalDensity::Comfortable => ModelPickerDensity::Comfortable,
        };
        let str_set = |k| picker_parse_string_array(shared.get(k)).map(|v| v.into_iter().collect());
        Self {
            visible: str_set(PICKER_KEY_VISIBLE),
            known: str_set(PICKER_KEY_KNOWN),
            favorites: picker_parse_ordered_favorites(shared.get(PICKER_KEY_FAVORITES)),
            collapsed: picker_parse_string_array(shared.get(PICKER_KEY_COLLAPSED))
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            presets: picker_parse_presets(shared.get(PICKER_KEY_PRESETS)),
            custom_models: picker_parse_custom_models(shared.get(PICKER_KEY_CUSTOM)),
            recent_models: picker_parse_recent_models(shared.get(PICKER_KEY_RECENTS)),
            density,
            show_prices: shared
                .get(PICKER_KEY_PRICES)
                .is_some_and(|raw| raw == "true"),
        }
    }
}

/// Independent field dimension tracked by [`PendingActivePreset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresetDimension {
    Effort,
    ServiceTier,
}

/// Dimension-scoped snapshot used to roll back a failed active-row preset write
/// without clobbering concurrent edits to the other dimension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingActivePreset {
    pub key: String,
    pub dimension: PresetDimension,
    pub previous_value: Option<String>,
    pub written_value: Option<String>,
    pub view_id: u64,
    pub connection_id: String,
    pub connection_generation: u64,
    pub binding: u64,
    pub rpc_id: u64,
    pub write_seq: u64,
    pub confirmed_seq: u64,
    pub superseded: bool,
}

pub(crate) fn picker_non_empty(s: &str, fb: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        fb.to_owned()
    } else {
        t.to_owned()
    }
}

pub(crate) fn picker_fmt_ctx(n: u64) -> String {
    match n {
        1_000_000.. => format!("{}M", n / 1_000_000),
        1_000.. => format!("{}K", n / 1_000),
        _ => n.to_string(),
    }
}

pub(crate) fn picker_make_option(
    p: &wings_protocol::core::CatalogProvider,
    pname: &str,
    id: &str,
    selected: bool,
) -> wings_composer::model::ModelOption {
    use wings_protocol::core::model_label::display_model_name;
    let ctx = p
        .capabilities
        .get(id)
        .and_then(|x| x.context_window)
        .map(picker_fmt_ctx)
        .unwrap_or_default();
    wings_composer::model::ModelOption {
        id: id.to_owned(),
        display_name: picker_non_empty(
            &display_model_name(id),
            &crate::fixture_parse::friendly_model_name(id),
        ),
        provider: pname.to_owned(),
        context_label: ctx,
        is_selected: selected,
        badge: None,
    }
}

pub(crate) fn picker_effort_wire(raw: &str) -> Option<&'static str> {
    if raw.trim().eq_ignore_ascii_case("none") {
        Some("none")
    } else {
        wings_composer::model::EffortLevel::from_wire(raw)
            .map(wings_composer::model::EffortLevel::wire_name)
    }
}

pub(crate) fn picker_send_service_tier_for_view(
    c: &mut wings_protocol::core::Client,
    view_id: u64,
    tier: Option<&str>,
    b: u64,
) -> wings_protocol::core::effort::EffortWriteOutcome {
    use wings_protocol::core::effort::OptionToggle;
    let toggle = match tier {
        Some("ultrafast") => OptionToggle::Ultrafast(true),
        Some("priority") => OptionToggle::Fast(true),
        _ => OptionToggle::Fast(false),
    };
    c.set_model_option_for_view(view_id, toggle, b)
}

#[cfg(test)]
#[path = "prefs_aux_tests.rs"]
mod tests;
