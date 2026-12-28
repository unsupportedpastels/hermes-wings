//! Bounded pass-through persistence, snapshot seeding, status-bar bridging, and
//! typed readers for Hermes Desktop's shared UI preference keys.
//!
//! Persisted under `"shared_ui_prefs"` in `wings-prefs.json`. Excludes secret
//! keys, the 7 dedicated typed loaders (`prefs.rs` / `prefs_aux.rs`), the 2
//! host-pinned static seeds (`agentShell.v1`, `guidance.v1`), and the 2
//! status-bar keys bridged directly to `status_bar_open` / `hidden_status_items`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use gpui::Context;
use serde_json::{Map, Value};
use wings_shell::status_bar::{default_hidden_status_items, is_status_bar_layout_default};
use wings_sidebar::filter::SidebarOrdering;

use super::super::{
    HIDDEN_STATUS_ITEMS_KEY, MAX_PREFS_BYTES, SAVE_DEBOUNCE, StartupPrefsBundle, default_path,
    enqueue_key, enqueue_update, flush_pending_saves, load_startup_bundle,
    load_startup_bundle_from, read_prefs_object, read_prefs_object_disk, sanitize_status_item_id,
    save_hidden_status_items, save_hidden_status_items_to, schedule_shared_ui_prefs_update,
    update_prefs, with_prefs_io_lock, write_prefs_object,
};
use super::parse_bool_write;
use crate::workspace::WingsWorkspace;

/// Auxiliary JSON key in `wings-prefs.json` storing allowed shared UI preferences.
pub const SHARED_UI_PREFS_KEY: &str = "shared_ui_prefs";
/// Scoped prefix from Desktop `SHARED_PREFIXES` (gateway aliases/order/collapsed).
pub const SHARED_UI_PREF_PREFIX: &str = "hermes.desktop.sidebar.gatewayGroups.v1.";
/// Maximum number of entries persisted in `shared_ui_prefs`.
pub const MAX_SHARED_UI_PREF_ENTRIES: usize = 128;
/// Maximum byte length of a single shared UI preference key.
pub const MAX_SHARED_UI_PREF_KEY_BYTES: usize = 128;
/// Maximum byte length of a single shared UI preference value.
pub const MAX_SHARED_UI_PREF_VALUE_BYTES: usize = 16_384;
/// Maximum number of status-bar item IDs accepted in `statusbarHidden.v2`.
pub const MAX_HIDDEN_STATUS_ITEMS: usize = 32;
/// Desktop preference key bridged to `UiPrefs::status_bar_open`.
pub const STATUSBAR_VISIBLE_PREF_KEY: &str = "hermes.desktop.statusbarVisible.v2";
/// Desktop preference key bridged to `hidden_status_items` in `wings-prefs.json`.
pub const STATUSBAR_HIDDEN_PREF_KEY: &str = "hermes.desktop.statusbarHidden.v2";

const STATUS_BAR_OPEN_KEY: &str = "status_bar_open";
/// Reserve headroom inside [`MAX_PREFS_BYTES`] for native `UiPrefs` and aux keys.
const MAX_SHARED_UI_PREFS_JSON_BYTES: usize = (MAX_PREFS_BYTES as usize).saturating_sub(64 * 1024);
const MAX_HOST_OVERLAY_ENTRIES: usize = MAX_SHARED_UI_PREF_ENTRIES * 2;
const PORTAL_DENSITY_KEY: &str = "hermes.desktop.portalDensity.v1";
const PORTAL_READING_WIDTH_KEY: &str = "hermes.desktop.portalReadingWidth.v1";
const REASONING_COLLAPSED_KEY: &str = "hermes.desktop.reasoning.collapsedByDefault";
const TOOL_HIDE_CODE_DIFFS_KEY: &str = "hermes.desktop.toolView.hideCodeDiffs";
const TOOL_TECHNICAL_KEY: &str = "hermes.desktop.toolView.technical";
const SIDEBAR_HIDE_MESSAGING_KEY: &str = "hermes.desktop.sidebarHideMessaging";
const SIDEBAR_SHOW_ARCHIVED_KEY: &str = "hermes.desktop.sidebarShowArchived";
const SIDEBAR_SORT_KEY: &str = "hermes.desktop.sidebarSortKey";
const SECRET_SUFFIX_TOKENS: &[&str] = &["token", "secret", "password", "credential"];

/// Sorted byte-order allowlist of the 65 non-secret, pass-through Desktop `SHARED_KEYS` (plus
/// `custom-models`, `modelPicker.recents.v1`, `intro-splash.v1` and `model-pricing.v1`).
pub const ALLOWED_SHARED_UI_PREF_KEYS: &[&str] = &[
    "hermes-desktop-profile-modes-v1",
    "hermes-desktop-profile-themes-v1",
    "hermes-desktop-user-themes-v1",
    "hermes-onboarding-skipped-v1",
    "hermes.desktop.agentsGroupedByWorkspace",
    "hermes.desktop.autoSpeakReplies",
    "hermes.desktop.backdrop.v1",
    "hermes.desktop.capabilities.catalogCardView",
    "hermes.desktop.chat-text-scale.v1",
    "hermes.desktop.collapsed-providers",
    "hermes.desktop.completionSoundVariantId",
    "hermes.desktop.completionSoundVolume",
    "hermes.desktop.composerPopout.enabled",
    "hermes.desktop.composerPopout.gesturesEnabled",
    "hermes.desktop.custom-models",
    "hermes.desktop.edgeHoverReveal.v1",
    "hermes.desktop.favorite-models",
    "hermes.desktop.files.showIgnored",
    "hermes.desktop.hapticsMuted",
    "hermes.desktop.interfaceMode.v1",
    "hermes.desktop.intro-splash.v1",
    "hermes.desktop.keybinds",
    "hermes.desktop.known-models",
    "hermes.desktop.layoutPresets.v2",
    "hermes.desktop.mdTableColumns.v1",
    "hermes.desktop.model-presets",
    "hermes.desktop.model-pricing.v1",
    "hermes.desktop.modelPicker.recents.v1",
    "hermes.desktop.panesFlipped",
    "hermes.desktop.portalArtwork.v1",
    "hermes.desktop.portalDensity.v1",
    "hermes.desktop.portalReadingWidth.v1",
    "hermes.desktop.profileColors",
    "hermes.desktop.profileOrder",
    "hermes.desktop.profileRailVisible",
    "hermes.desktop.promptPinned",
    "hermes.desktop.reasoning.collapsedByDefault",
    "hermes.desktop.sessionColors",
    "hermes.desktop.sessionListDensity",
    "hermes.desktop.sessionOrder",
    "hermes.desktop.sessionOrder.manual",
    "hermes.desktop.showAllProfiles",
    "hermes.desktop.sidebarAgentsGrouped.allProfiles",
    "hermes.desktop.sidebarCardRows",
    "hermes.desktop.sidebarGrouping",
    "hermes.desktop.sidebarGrouping.allProfiles",
    "hermes.desktop.sidebarHideMessaging",
    "hermes.desktop.sidebarRowMeta",
    "hermes.desktop.sidebarShowAllSessions",
    "hermes.desktop.sidebarShowArchived",
    "hermes.desktop.sidebarSortKey",
    "hermes.desktop.statusbarOrder.v1",
    "hermes.desktop.tabStripDefault",
    "hermes.desktop.textDirection",
    "hermes.desktop.tips.last.v1",
    "hermes.desktop.tips.next.v1",
    "hermes.desktop.tips.retired.v1",
    "hermes.desktop.tips.rotation.v1",
    "hermes.desktop.tips.shownAt.v1",
    "hermes.desktop.titlebarAppActions",
    "hermes.desktop.toolView.hideCodeDiffs",
    "hermes.desktop.toolView.technical",
    "hermes.desktop.tours.v1",
    "hermes.desktop.translucency.v2",
    "hermes.desktop.tutorials.lifetime.v1",
    "hermes.desktop.user-bubble-transparency.v1",
    "hermes.desktop.videoPlaybackSpeed",
    "hermes.desktop.visible-models",
    "hermes.desktop.wings.pinnedOrder",
];

/// Bounded pass-through map of persisted Desktop shared UI preferences.
pub type SharedUiPrefs = BTreeMap<String, String>;
type SharedUpdates = BTreeMap<String, Option<String>>;

/// Redesign density preference matching Desktop `portal-density.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortalDensity {
    #[default]
    Comfortable,
    Compact,
}

/// Redesign reading-width preference matching Desktop `portal-reading-width.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortalReadingWidth {
    #[default]
    Comfortable,
    Wide,
    Full,
}

/// Per-host in-memory overlay keeping the next embedded webview snapshot in sync
/// across same-session edits, idle eviction, `state_preset`, and test isolation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SharedPrefsHostState {
    entries: SharedUpdates,
    status_bar_open: Option<bool>,
    hidden_status_items: Option<Option<Vec<String>>>,
}

impl SharedPrefsHostState {
    /// Mirrors live native status-bar state into the overlay before opening a route.
    pub(crate) fn sync_status_bar(&mut self, open: bool, hidden_items: &BTreeSet<String>) {
        self.status_bar_open = Some(open);
        self.hidden_status_items = if is_status_bar_layout_default(hidden_items) {
            Some(None)
        } else {
            let list = hidden_items.iter().take(MAX_HIDDEN_STATUS_ITEMS);
            Some(Some(list.cloned().collect()))
        };
    }

    fn record_updates(&mut self, updates: &SharedUpdates) {
        let cap = MAX_HOST_OVERLAY_ENTRIES;
        for (k, _) in updates.iter().filter(|(_, v)| v.is_none()) {
            if self.entries.contains_key(k) || self.entries.len() < cap {
                self.entries.insert(k.clone(), None);
            }
        }
        let mut active = self.entries.values().filter(|v| v.is_some()).count();
        for (k, v) in updates {
            let Some(text) = v else { continue };
            if self.entries.get(k).is_some_and(Option::is_some) {
                self.entries.insert(k.clone(), Some(text.clone()));
                continue;
            }
            if active >= MAX_SHARED_UI_PREF_ENTRIES {
                continue;
            }
            if !self.entries.contains_key(k) && self.entries.len() >= cap {
                let Some(old) = self
                    .entries
                    .iter()
                    .find_map(|(ek, ev)| ev.is_none().then(|| ek.clone()))
                else {
                    continue;
                };
                self.entries.remove(&old);
            }
            self.entries.insert(k.clone(), Some(text.clone()));
            active += 1;
        }
    }

    /// Applies recorded in-memory overrides onto `target`.
    pub(crate) fn apply_to_prefs(&self, target: &mut SharedUiPrefs) {
        if !self.entries.is_empty() {
            apply_shared_updates(target, &self.entries);
        }
    }

    /// Records a single allowlisted in-memory override entry.
    pub(crate) fn set_entry(&mut self, key: String, value: Option<String>) {
        let mut updates = SharedUpdates::new();
        updates.insert(key, value);
        self.record_updates(&updates);
    }

    /// Applies recorded in-memory overrides onto `snapshot["values"]`.
    pub(crate) fn apply_to_snapshot(&self, snapshot: &mut Value) {
        let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
            return;
        };
        if !self.entries.is_empty() {
            let mut merged = collect_allowed_entries(values);
            apply_shared_updates(&mut merged, &self.entries);
            for (k, v) in &self.entries {
                if v.is_none() {
                    values.remove(k);
                }
            }
            for (k, v) in merged {
                values.insert(k, Value::String(v));
            }
        }
        if let Some(open) = self.status_bar_open {
            values.insert(
                STATUSBAR_VISIBLE_PREF_KEY.into(),
                Value::String(bool_str(open).into()),
            );
        }
        match &self.hidden_status_items {
            Some(Some(items)) => {
                if let Ok(enc) = serde_json::to_string(items) {
                    values.insert(STATUSBAR_HIDDEN_PREF_KEY.into(), Value::String(enc));
                }
            }
            Some(None) => {
                values.remove(STATUSBAR_HIDDEN_PREF_KEY);
            }
            None => {}
        }
    }
}

fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn has_secret_token(suffix: &str) -> bool {
    let lower = suffix.to_ascii_lowercase();
    SECRET_SUFFIX_TOKENS.iter().any(|tok| lower.contains(tok))
}

/// Returns `true` when `key` is a valid, bounded, printable-ASCII, non-secret
/// pass-through Desktop shared preference key.
pub fn is_allowed_shared_ui_pref_key(key: &str) -> bool {
    if key.is_empty()
        || key.len() > MAX_SHARED_UI_PREF_KEY_BYTES
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return false;
    }
    ALLOWED_SHARED_UI_PREF_KEYS.binary_search(&key).is_ok()
        || key
            .strip_prefix(SHARED_UI_PREF_PREFIX)
            .is_some_and(|s| !s.is_empty() && !has_secret_token(s))
}

/// Returns `true` when `value` is within [`MAX_SHARED_UI_PREF_VALUE_BYTES`] and
/// contains only valid UTF-8 without control chars (except `\n`, `\r`, `\t`).
pub fn is_valid_shared_ui_pref_value(value: &str) -> bool {
    value.len() <= MAX_SHARED_UI_PREF_VALUE_BYTES
        && value
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

fn entry_json_bytes(key: &str, value: &str) -> usize {
    let k = serde_json::to_vec(key).map_or(usize::MAX, |b| b.len());
    let v = serde_json::to_vec(value).map_or(usize::MAX, |b| b.len());
    k.saturating_add(v).saturating_add(8)
}

fn collect_allowed_entries(raw: &Map<String, Value>) -> SharedUiPrefs {
    let (mut out, mut total) = (SharedUiPrefs::new(), 4usize);
    for (k, v) in raw {
        if out.len() >= MAX_SHARED_UI_PREF_ENTRIES {
            break;
        }
        let Some(text) = v.as_str() else { continue };
        if !is_allowed_shared_ui_pref_key(k) || !is_valid_shared_ui_pref_value(text) {
            continue;
        }
        let cost = entry_json_bytes(k, text);
        if total.saturating_add(cost) <= MAX_SHARED_UI_PREFS_JSON_BYTES {
            total = total.saturating_add(cost);
            out.insert(k.clone(), text.to_owned());
        }
    }
    out
}

pub(crate) fn parse_shared_ui_prefs(obj: &Map<String, Value>) -> SharedUiPrefs {
    obj.get(SHARED_UI_PREFS_KEY)
        .and_then(Value::as_object)
        .map_or_else(SharedUiPrefs::new, collect_allowed_entries)
}

pub(crate) fn write_shared_field(obj: &mut Map<String, Value>, prefs: &SharedUiPrefs) {
    if prefs.is_empty() {
        obj.remove(SHARED_UI_PREFS_KEY);
    } else {
        let map = prefs
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        obj.insert(SHARED_UI_PREFS_KEY.to_owned(), Value::Object(map));
    }
}

pub(crate) fn apply_shared_updates(map: &mut SharedUiPrefs, updates: &SharedUpdates) -> bool {
    let mut changed = false;
    for (k, v) in updates {
        if v.is_none() && is_allowed_shared_ui_pref_key(k) {
            changed |= map.remove(k).is_some();
        }
    }
    let mut total = map.iter().fold(4usize, |acc, (k, v)| {
        acc.saturating_add(entry_json_bytes(k, v))
    });
    for (k, v) in updates {
        let Some(text) = v else { continue };
        if !is_allowed_shared_ui_pref_key(k) || !is_valid_shared_ui_pref_value(text) {
            continue;
        }
        let new_cost = entry_json_bytes(k, text);
        let (old_cost, existing) = match map.get(k) {
            Some(old) if old == text => continue,
            Some(old) => (entry_json_bytes(k, old), true),
            None => (0, false),
        };
        let next = total.saturating_sub(old_cost).saturating_add(new_cost);
        if (existing || map.len() < MAX_SHARED_UI_PREF_ENTRIES)
            && next <= MAX_SHARED_UI_PREFS_JSON_BYTES
        {
            total = next;
            map.insert(k.clone(), text.clone());
            changed = true;
        }
    }
    changed
}

fn extract_shared_ui_pref_updates(values: &Map<String, Value>) -> SharedUpdates {
    let mut updates = SharedUpdates::new();
    for (k, v) in values {
        if !is_allowed_shared_ui_pref_key(k) {
            continue;
        }
        match v {
            Value::Null => {
                updates.insert(k.clone(), None);
            }
            Value::String(s) if is_valid_shared_ui_pref_value(s) => {
                updates.insert(k.clone(), Some(s.clone()));
            }
            _ => {}
        }
    }
    updates
}

/// Preserves valid, bounded `shared_ui_prefs` entries across `prefs::save_to`.
pub(super) fn preserve_shared_ui_prefs(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    write_shared_field(obj, &parse_shared_ui_prefs(prev));
}

/// Loads persisted, validated `shared_ui_prefs` from `path`.
pub fn load_shared_ui_prefs_from(path: &Path) -> SharedUiPrefs {
    read_prefs_object(path).map_or_else(SharedUiPrefs::new, |o| parse_shared_ui_prefs(&o))
}

/// Loads persisted `shared_ui_prefs` from `default_path` (empty in `cfg(test)`).
pub fn load_shared_ui_prefs() -> SharedUiPrefs {
    if cfg!(test) {
        return SharedUiPrefs::new();
    }
    default_path().map_or_else(SharedUiPrefs::new, |p| load_shared_ui_prefs_from(&p))
}

/// Replaces `shared_ui_prefs` in `path` with the sanitized contents of `prefs`.
pub fn save_shared_ui_prefs_to(path: &Path, prefs: &SharedUiPrefs) -> io::Result<()> {
    let updates: SharedUpdates = prefs
        .iter()
        .map(|(k, v)| (k.clone(), Some(v.clone())))
        .collect();
    let mut clean = SharedUiPrefs::new();
    apply_shared_updates(&mut clean, &updates);
    update_prefs(path, |obj| write_shared_field(obj, &clean))
}

/// Replaces `shared_ui_prefs` in `default_path`; `false` in `cfg(test)` or on error.
pub fn save_shared_ui_prefs(prefs: &SharedUiPrefs) -> bool {
    let mut clean = SharedUiPrefs::new();
    let all = prefs.iter().map(|(k, v)| (k.clone(), Some(v.clone())));
    apply_shared_updates(&mut clean, &all.collect());
    !cfg!(test)
        && default_path().is_some_and(|p| {
            enqueue_update(&p, SHARED_UI_PREFS_KEY, SAVE_DEBOUNCE, move |o| {
                write_shared_field(o, &clean);
            })
            .is_ok()
        })
}

/// Merges `updates` (`Some` sets, `None` deletes) into `shared_ui_prefs` at `path`.
pub fn update_shared_ui_prefs_to(path: &Path, updates: &SharedUpdates) -> io::Result<bool> {
    if updates.is_empty() {
        return Ok(false);
    }
    flush_pending_saves();
    with_prefs_io_lock(|| {
        let mut obj = read_prefs_object_disk(path).unwrap_or_default();
        let mut current = parse_shared_ui_prefs(&obj);
        if !apply_shared_updates(&mut current, updates) {
            return Ok(false);
        }
        write_shared_field(&mut obj, &current);
        write_prefs_object(path, &obj)?;
        Ok(true)
    })
}

fn resolve_persist_path(path: Option<&Path>) -> Option<std::path::PathBuf> {
    match path {
        Some(p) => Some(p.to_path_buf()),
        None if !cfg!(test) => default_path(),
        None => None,
    }
}

/// Parses `hermes.desktop.statusbarHidden.v2`: `null` clears to defaults
/// (`Some(None)`); a JSON array string of up to 32 valid IDs yields `Some(Some)`.
pub(crate) fn parse_statusbar_hidden_write(value: &Value) -> Option<Option<Vec<String>>> {
    match value {
        Value::Null => Some(None),
        Value::String(raw) => {
            if raw.len() > MAX_SHARED_UI_PREF_VALUE_BYTES {
                return None;
            }
            let parsed: Value = serde_json::from_str(raw).ok()?;
            let arr = parsed.as_array()?;
            if arr.len() > MAX_HIDDEN_STATUS_ITEMS {
                return None;
            }
            let (mut seen, mut out) = (BTreeSet::new(), Vec::with_capacity(arr.len()));
            for item in arr {
                let s = item
                    .as_str()
                    .filter(|s| s.len() <= MAX_SHARED_UI_PREF_KEY_BYTES)?;
                let clean = sanitize_status_item_id(s)?;
                if clean.chars().any(char::is_control) {
                    return None;
                }
                if seen.insert(clean.clone()) {
                    out.push(clean);
                }
            }
            Some(Some(out))
        }
        _ => None,
    }
}

/// Applies and (outside `state_preset`) persists status-bar bridge keys and
/// bounded pass-through `shared_ui_prefs` from a guest `uiPreferences.write`.
pub(crate) fn apply_guest_shared_and_status_prefs_at(
    ws: &mut WingsWorkspace,
    values: &Map<String, Value>,
    pp: Option<&Path>,
    cx: &mut Context<WingsWorkspace>,
) {
    let persist = ws.options.state_preset.is_none();
    if let Some(vis) = values
        .get(STATUSBAR_VISIBLE_PREF_KEY)
        .and_then(|v| parse_bool_write(v, true))
    {
        ws.secondary.shared_prefs.status_bar_open = Some(vis);
        if ws.shell.status_bar_open != vis {
            ws.shell.status_bar_open = vis;
            ws.sync_status_bar(cx);
            cx.notify();
        }
        if persist {
            super::persist_bool_at(pp, STATUS_BAR_OPEN_KEY, vis);
        }
    }
    if let Some(hidden) = values
        .get(STATUSBAR_HIDDEN_PREF_KEY)
        .and_then(parse_statusbar_hidden_write)
    {
        let next_set: BTreeSet<String> = hidden
            .as_ref()
            .map_or_else(default_hidden_status_items, |v| v.iter().cloned().collect());
        ws.secondary.shared_prefs.hidden_status_items = Some(hidden.clone());
        if ws.shell.hidden_items != next_set {
            ws.shell.hidden_items = next_set;
            ws.sync_status_bar(cx);
            cx.notify();
        }
        if persist && let Some(target) = resolve_persist_path(pp) {
            if pp.is_none() {
                match hidden.as_deref() {
                    Some(list) => _ = save_hidden_status_items(list),
                    None => _ = enqueue_key(&target, HIDDEN_STATUS_ITEMS_KEY, None),
                }
            } else {
                let _ = match hidden.as_deref() {
                    Some(list) => save_hidden_status_items_to(&target, list),
                    None => update_prefs(&target, |o| _ = o.remove(HIDDEN_STATUS_ITEMS_KEY)),
                };
            }
        }
    }
    let updates = extract_shared_ui_pref_updates(values);
    if !updates.is_empty() {
        let picker_touched = updates.keys().any(|k| {
            crate::live_project::live_project_glue::picker_usage_glue::is_picker_pref_key(k)
        });
        ws.secondary.shared_prefs.record_updates(&updates);
        if let Some(keys) = updates.get(crate::keymap::KEYBINDS_PREF) {
            crate::keymap_glue::set_stored(keys.as_deref(), cx);
        }
        if persist && let Some(target) = resolve_persist_path(pp) {
            let _ = if pp.is_none() {
                schedule_shared_ui_prefs_update(&target, &updates).map(|()| true)
            } else {
                update_shared_ui_prefs_to(&target, &updates)
            };
        }
        crate::backdrop::apply_prefs(ws, &updates, cx);
        if picker_touched {
            crate::live_project::live_project_glue::picker_usage_glue::notify_shared_prefs_updated(
                ws, persist,
            );
        }
    }
}

/// Injects persisted `shared_ui_prefs` and status-bar keys into `snapshot["values"]`.
pub(crate) fn seed_snapshot_shared_and_status(snapshot: &mut Value, prefs_path: Option<&Path>) {
    let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
        return;
    };
    let bundle = match prefs_path {
        Some(path) => load_startup_bundle_from(path),
        None if !cfg!(test) => load_startup_bundle(),
        None => StartupPrefsBundle::default(),
    };
    for (k, v) in parse_shared_ui_prefs(&bundle.raw) {
        values.insert(k, Value::String(v));
    }
    if let Some(themes) = super::super::theme::user_themes(&bundle.raw) {
        values.insert(
            crate::theme_glue::USER_THEMES_PREF_KEY.into(),
            themes.into(),
        );
    }
    let vis = bundle.ui.status_bar_open.unwrap_or(true);
    values.insert(
        STATUSBAR_VISIBLE_PREF_KEY.into(),
        Value::String(bool_str(vis).into()),
    );
    if let Some(items) = bundle.hidden_status_items.as_deref() {
        let capped = &items[..items.len().min(MAX_HIDDEN_STATUS_ITEMS)];
        if let Ok(enc) = serde_json::to_string(capped) {
            values.insert(STATUSBAR_HIDDEN_PREF_KEY.into(), Value::String(enc));
        }
    }
}

fn read_bool_pref(prefs: &SharedUiPrefs, key: &str, default: bool) -> bool {
    match prefs.get(key).map(|s| s.trim()) {
        Some(s) if s.eq_ignore_ascii_case("true") => true,
        Some(s) if s.eq_ignore_ascii_case("false") => false,
        _ => default,
    }
}

/// Reads `hermes.desktop.portalDensity.v1` (default [`PortalDensity::Comfortable`]).
pub fn portal_density(prefs: &SharedUiPrefs) -> PortalDensity {
    match prefs.get(PORTAL_DENSITY_KEY).map(|s| s.trim()) {
        Some(s) if s.eq_ignore_ascii_case("compact") => PortalDensity::Compact,
        _ => PortalDensity::Comfortable,
    }
}

/// Reads `hermes.desktop.portalReadingWidth.v1` (default [`PortalReadingWidth::Comfortable`]).
pub fn portal_reading_width(prefs: &SharedUiPrefs) -> PortalReadingWidth {
    match prefs.get(PORTAL_READING_WIDTH_KEY).map(|s| s.trim()) {
        Some(s) if s.eq_ignore_ascii_case("wide") => PortalReadingWidth::Wide,
        Some(s) if s.eq_ignore_ascii_case("full") => PortalReadingWidth::Full,
        _ => PortalReadingWidth::Comfortable,
    }
}

/// Reads `hermes.desktop.reasoning.collapsedByDefault` (default `true`).
pub fn reasoning_collapsed_by_default(prefs: &SharedUiPrefs) -> bool {
    read_bool_pref(prefs, REASONING_COLLAPSED_KEY, true)
}
/// Reads `hermes.desktop.toolView.hideCodeDiffs` (default `false`).
pub fn tool_hide_code_diffs(prefs: &SharedUiPrefs) -> bool {
    read_bool_pref(prefs, TOOL_HIDE_CODE_DIFFS_KEY, false)
}
/// Reads `hermes.desktop.toolView.technical` (default `false`).
pub fn tool_technical(prefs: &SharedUiPrefs) -> bool {
    read_bool_pref(prefs, TOOL_TECHNICAL_KEY, false)
}
/// Reads `hermes.desktop.sidebarHideMessaging` (default `false`).
pub fn sidebar_hide_messaging(prefs: &SharedUiPrefs) -> bool {
    read_bool_pref(prefs, SIDEBAR_HIDE_MESSAGING_KEY, false)
}
/// Reads `hermes.desktop.sidebarShowArchived` (default `false`).
pub fn sidebar_show_archived(prefs: &SharedUiPrefs) -> bool {
    read_bool_pref(prefs, SIDEBAR_SHOW_ARCHIVED_KEY, false)
}
/// Reads `hermes.desktop.sidebarSortKey` (default [`SidebarOrdering::Updated`]).
pub fn sidebar_sort_key(prefs: &SharedUiPrefs) -> SidebarOrdering {
    match prefs
        .get(SIDEBAR_SORT_KEY)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("created") => SidebarOrdering::Created,
        Some("status") => SidebarOrdering::Status,
        Some("tokens") => SidebarOrdering::Tokens,
        Some("cost") => SidebarOrdering::Cost,
        _ => SidebarOrdering::Updated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_test_guards;
    use crate::prefs::{PREFS_FILE_NAME, TMP_SEQ, UiPrefs, load_from, save_to};
    use std::fs;
    use std::sync::atomic::Ordering;

    fn tmp(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("wings-sp-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        (d.clone(), d.join(PREFS_FILE_NAME))
    }

    #[test]
    fn allowlist_bounds_delete_and_preserves_siblings() {
        install_test_guards();
        assert_eq!(ALLOWED_SHARED_UI_PREF_KEYS.len(), 69);
        assert!(ALLOWED_SHARED_UI_PREF_KEYS.windows(2).all(|w| w[0] < w[1]));
        assert!(
            ALLOWED_SHARED_UI_PREF_KEYS
                .iter()
                .all(|k| is_allowed_shared_ui_pref_key(k))
        );
        assert!(is_allowed_shared_ui_pref_key(
            "hermes.desktop.sidebar.gatewayGroups.v1.order"
        ));
        let bad_keys = [
            "hermes-desktop-theme-v2",
            "hermes-desktop-mode-v1",
            "hermes.desktop.portalAccent.v1",
            "hermes.desktop.composerAutopredict.v1",
            "hermes.desktop.portalSidebarStyle.v1",
            "hermes.desktop.hideThreadTimeline",
            "hermes.desktop.alwaysExternalLinks.v1",
            "hermes.desktop.agentShell.v1",
            "hermes.desktop.guidance.v1",
            STATUSBAR_VISIBLE_PREF_KEY,
            STATUSBAR_HIDDEN_PREF_KEY,
            SHARED_UI_PREF_PREFIX,
            "hermes.desktop.unknown",
            "hermes.desktop.apiToken",
            "__proto__",
            "constructor",
            "hermes.desktop.sidebar.gatewayGroups.v1.token",
            "hermes.desktop.sidebar.gatewayGroups.v1.my_secret",
            "hermes.desktop.sidebar.gatewayGroups.v1.password",
            "hermes.desktop.sidebar.gatewayGroups.v1.credential",
            "hermes.desktop.sidebar.gatewayGroups.v1.bad space",
            "hermes.desktop.sidebar.gatewayGroups.v1.caf\u{00e9}",
        ];
        assert!(bad_keys.iter().all(|k| !is_allowed_shared_ui_pref_key(k)));
        let mk = format!(
            "{SHARED_UI_PREF_PREFIX}{}",
            "a".repeat(MAX_SHARED_UI_PREF_KEY_BYTES - SHARED_UI_PREF_PREFIX.len())
        );
        assert!(
            is_allowed_shared_ui_pref_key(&mk) && !is_allowed_shared_ui_pref_key(&format!("{mk}a"))
        );
        assert!(
            is_valid_shared_ui_pref_value("a\nb\tc")
                && !is_valid_shared_ui_pref_value("a\0b")
                && !is_valid_shared_ui_pref_value("a\x1bb")
                && !is_valid_shared_ui_pref_value("a\x7fb")
        );
        assert!(load_shared_ui_prefs().is_empty());
        assert!(!save_shared_ui_prefs(&SharedUiPrefs::from([(
            PORTAL_DENSITY_KEY.into(),
            "compact".into()
        )])));
        let (dir, p) = tmp("rt");
        let base = UiPrefs {
            skin: "noir".into(),
            theme_dark: Some(false),
            ..Default::default()
        };
        save_to(&p, &base).unwrap();
        let (exact, over) = (
            "x".repeat(MAX_SHARED_UI_PREF_VALUE_BYTES),
            "x".repeat(MAX_SHARED_UI_PREF_VALUE_BYTES + 1),
        );
        let mut b = SharedUpdates::from([
            (PORTAL_DENSITY_KEY.into(), Some("compact".into())),
            ("hermes.desktop.known-models".into(), Some(exact.clone())),
            ("hermes.desktop.keybinds".into(), Some(over)),
            ("hermes.desktop.tours.v1".into(), Some("bad\0val".into())),
            ("hermes.desktop.apiSecret".into(), Some("nope".into())),
            (
                format!("{SHARED_UI_PREF_PREFIX}aliases"),
                Some("{\"a\":\"\u{65e5}\"}".into()),
            ),
        ]);
        assert!(update_shared_ui_prefs_to(&p, &b).unwrap());
        assert_eq!(load_shared_ui_prefs_from(&p).len(), 3);
        assert_eq!(
            load_shared_ui_prefs_from(&p)["hermes.desktop.known-models"],
            exact
        );
        save_to(&p, &base).unwrap();
        assert!(load_shared_ui_prefs_from(&p).len() == 3 && load_from(&p) == base);
        b = SharedUpdates::from([(PORTAL_DENSITY_KEY.into(), None)]);
        assert!(
            update_shared_ui_prefs_to(&p, &b).unwrap()
                && !update_shared_ui_prefs_to(&p, &b).unwrap()
        );
        assert!(!load_shared_ui_prefs_from(&p).contains_key(PORTAL_DENSITY_KEY));
        save_shared_ui_prefs_to(&p, &SharedUiPrefs::new()).unwrap();
        assert!(
            serde_json::from_slice::<Value>(&fs::read(&p).unwrap())
                .unwrap()
                .get(SHARED_UI_PREFS_KEY)
                .is_none()
        );
        let many: SharedUpdates = (0..=MAX_SHARED_UI_PREF_ENTRIES)
            .map(|i| (format!("{SHARED_UI_PREF_PREFIX}g{i:03}"), Some("1".into())))
            .collect();
        assert!(update_shared_ui_prefs_to(&p, &many).unwrap());
        let capped = load_shared_ui_prefs_from(&p);
        assert!(
            capped.len() == MAX_SHARED_UI_PREF_ENTRIES
                && !capped.contains_key(&format!("{SHARED_UI_PREF_PREFIX}g128"))
        );
        let swap = SharedUpdates::from([
            (format!("{SHARED_UI_PREF_PREFIX}g000"), None),
            (format!("{SHARED_UI_PREF_PREFIX}g001"), Some("2".into())),
            (format!("{SHARED_UI_PREF_PREFIX}g128"), Some("3".into())),
        ]);
        assert!(update_shared_ui_prefs_to(&p, &swap).unwrap());
        let after = load_shared_ui_prefs_from(&p);
        assert!(
            after.len() == MAX_SHARED_UI_PREF_ENTRIES
                && !after.contains_key(&format!("{SHARED_UI_PREF_PREFIX}g000"))
        );
        assert!(
            after[&format!("{SHARED_UI_PREF_PREFIX}g001")] == "2"
                && after[&format!("{SHARED_UI_PREF_PREFIX}g128")] == "3"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
