//! What the plugin host keeps on disk, how it decides whether to start, and the stand-ins the
//! settings page loads instead of the real plugins.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use gpui::App;
use serde_json::{Value, json};
use wings_platform::app_log;
use wings_webview::bridge::PortalBridgeFromWeb;

use super::contrib::UNDRAWN_NOTICE;
use super::known::{self, Guards, Known, Report, SaveOrder};
use super::settings::SettingsPage;
use super::{contrib, get, review_soon};
use crate::live_bridge_helpers::{HostOpReplyTarget, deliver_host_op_reply, owned_host_op_target};
use crate::plugin_decisions::{PluginDecisions, load_decisions_in};
use crate::upstream::bridge_ops::{plugins, themes};
use crate::workspace::WingsWorkspace;

const STORAGE_FILE: &str = "plugin-storage.json";
pub(super) const KNOWN_FILE: &str = "plugin-host.json";
/// What a browser gives one origin.
const MAX_STORAGE_BYTES: usize = 5 * 1024 * 1024;
pub(super) const MAX_KNOWN_BYTES: usize = 256 * 1024;
pub(super) const PLUGIN_FILE: &str = "plugin.js";

/// A plugin as the document last reported it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) error: Option<String>,
    pub(crate) file: Option<String>,
    pub(crate) description: Option<String>,
    /// Whether it is the desktop half of an installed package, which is off until chosen.
    pub(crate) packaged: bool,
}

/// Plugins that are on but only have settings pages, so nothing of theirs needs to run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Quiet {
    pub(super) key: String,
    pub(super) pages: Vec<SettingsPage>,
}

/// Names the surroundings a finding holds in. A plugin may act on any of this, so a change of
/// any of it means looking again.
pub(super) fn quiet_key(context: &str, storage: &BTreeMap<String, String>) -> String {
    let mut hash = DefaultHasher::new();
    (crate::APP_VERSION, context, storage).hash(&mut hash);
    format!("{:016x}", hash.finish())
}

impl Record {
    pub(super) fn parse(raw: &Value) -> Option<Self> {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            id: text("id")?,
            name: text("name")?,
            status: text("status")?,
            error: text("error"),
            file: text("file"),
            description: text("description"),
            packaged: text("packageName").is_some(),
        })
    }
}

impl Found {
    /// Whether any plugin is on, or may be.
    pub(super) fn wanted(&self) -> bool {
        !self.runnable.is_empty()
    }
}

/// Result of looking at the disk.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// Folders of plugins that are on, or may be.
    pub(super) runnable: BTreeSet<String>,
    /// A file that could register a message handler. Only used while waiting for the page.
    pub(super) possible_handler: Option<String>,
    /// Those of them that had a message handler.
    pub(super) guards: Guards,
    /// Those the user was told about.
    pub(super) noticed: BTreeSet<String>,
    pub(super) decisions: PluginDecisions,
    pub(super) storage: BTreeMap<String, String>,
    pub(super) root_watch: Option<String>,
    /// The plugins, when none of those that are on needs a running page.
    pub(super) quiet: Option<(Quiet, Vec<Record>)>,
}

/// The entries of a saved JSON object that `parse` accepts. A damaged file reads as empty.
pub(super) fn read_map<T>(
    path: &Path,
    max: usize,
    parse: impl Fn(&Value) -> Option<T>,
) -> BTreeMap<String, T> {
    let Ok((file, _)) = themes::open_regular_readonly(path) else {
        return BTreeMap::new();
    };
    let mut raw = Vec::new();
    let read = file.take(max as u64 + 1).read_to_end(&mut raw);
    if read.is_err() || raw.len() > max {
        return BTreeMap::new();
    }
    let saved: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let entries = saved.as_object().into_iter().flatten();
    entries
        .filter_map(|(key, value)| Some((key.clone(), parse(value)?)))
        .collect()
}

pub(super) fn write_json(dir: &Path, name: &str, value: &Value, max: usize) {
    let raw = value.to_string().into_bytes();
    let saved = if raw.len() > max {
        Err(format!("{} bytes is over the limit", raw.len()))
    } else {
        themes::ensure_private_dir(dir).and_then(|()| {
            themes::atomic_write_0600(&dir.join(name), &raw).map_err(|e| e.to_string())
        })
    };
    if let Err(error) = saved {
        let line = format!("[plugins] {name} was not saved: {error}");
        let _ = app_log::append_line_in(dir, &line);
    }
}

pub(super) fn stamp(file: &Path) -> Option<String> {
    let meta = std::fs::metadata(file)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    let changed = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}-{}", changed.as_nanos(), meta.len()))
}

/// The folder name that stands for `record`'s plugin.
pub(super) fn folder_of(record: &Record) -> Option<String> {
    let folder = Path::new(record.file.as_deref()?).parent()?.file_name()?;
    Some(folder.to_string_lossy().into_owned())
}

/// Whether the plugin in `folder` may be on. Only running it can tell for a new file, so a new
/// file counts as "may be" unless the installer left it off.
fn may_run(folder: &Path, known: Option<&Known>, decisions: &PluginDecisions) -> bool {
    let Some(state) = known::state_of(folder) else {
        return false;
    };
    if let Some(known) = known {
        return match decisions.get(&known.id) {
            Some(on) => *on,
            None => !known.is_off(&state),
        };
    }
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    match decisions.get(name.as_ref()) {
        Some(on) => *on,
        // An installed package is off until chosen, but its id may differ from its folder.
        None if plugins::reconcile::read_marker(folder).is_some() => {
            decisions.values().any(|on| *on)
        }
        None => true,
    }
}

/// What is known about every plugin that may run, when all of them were found quiet with `key`.
fn all_quiet(
    folders: &[PathBuf],
    known: &BTreeMap<String, Known>,
    decisions: &PluginDecisions,
    key: String,
) -> Option<(Quiet, Vec<Record>)> {
    let (mut quiet, mut records) = (
        Quiet {
            key,
            ..Quiet::default()
        },
        Vec::new(),
    );
    for folder in folders {
        let file = folder.join(PLUGIN_FILE);
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        let known = known.get(name.as_ref());
        let on = may_run(folder, known, decisions);
        let Some(known) = known.filter(|k| Some(&k.stamp) == known::state_of(folder).as_ref())
        else {
            if on {
                return None;
            }
            continue;
        };
        if on {
            let linked = plugins::reconcile::read_marker(folder).is_some_and(|m| m.linked);
            if linked || known.quiet.as_ref() != Some(&quiet.key) {
                return None;
            }
            quiet.pages.extend(known.pages.iter().cloned());
        }
        records.push(Record {
            id: known.id.clone(),
            name: known.name.clone(),
            status: if on { "loaded" } else { "disabled" }.to_owned(),
            file: Some(file.to_string_lossy().into_owned()),
            description: known.description.clone(),
            packaged: known.packaged,
            ..Record::default()
        });
    }
    Some((quiet, records))
}

/// This is a hint for a slow first scan, never evidence against a known handler.
/// Use the same confinement and size limit as the page. Uncertainty means wait.
fn may_handle_messages(root: &Path, folder: &str) -> Option<bool> {
    let path = root.join(folder).join(PLUGIN_FILE);
    let source = plugins::validate_plugin_source_in(root, path.to_str()?).ok()?;
    let (file, size) = themes::open_regular_readonly(&source.canonical_path).ok()?;
    if size != source.byte_size {
        return None;
    }
    let mut text = String::new();
    let read = file.take(size + 1).read_to_string(&mut text).ok()?;
    (read as u64 == size).then(|| text.contains("middleware"))
}

pub(super) fn scan_in(root: &Path, config: &Path, context: &str) -> Found {
    let decisions = load_decisions_in(config);
    let known = known::read(config);
    let folders = std::fs::read_dir(root).into_iter().flatten().flatten();
    let folders: Vec<_> = folders.map(|e| e.path()).collect();
    let runnable = folders.iter().filter_map(|folder| {
        let name = folder.file_name()?.to_string_lossy().into_owned();
        may_run(folder, known.get(&name), &decisions).then_some(name)
    });
    let runnable: BTreeSet<_> = runnable.collect();
    let guards = known
        .iter()
        .filter(|(name, k)| k.handles && runnable.contains(*name));
    let storage = read_map(&config.join(STORAGE_FILE), MAX_STORAGE_BYTES, |v| {
        v.as_str().map(str::to_owned)
    });
    let key = quiet_key(context, &storage);
    let quiet = all_quiet(&folders, &known, &decisions, key).filter(|_| !runnable.is_empty());
    Found {
        possible_handler: runnable
            .iter()
            .find(|name| may_handle_messages(root, name).unwrap_or(true))
            .cloned(),
        guards: guards
            .map(|(name, k)| (name.clone(), k.id.clone()))
            .collect(),
        noticed: known
            .iter()
            .filter(|(_, k)| k.noticed)
            .map(|(name, _)| name.clone())
            .collect(),
        runnable,
        decisions,
        storage,
        root_watch: None,
        quiet,
    }
}

/// Watches the plugin folder once for the life of the app.
fn watch_root(root: &str) -> Option<String> {
    static WATCH: Mutex<Option<String>> = Mutex::new(None);
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    if watch.is_none() {
        let made = plugins::try_handle("watchDirectory", &[json!(root)])?;
        *watch = made.get("id").and_then(Value::as_str).map(str::to_owned);
    }
    watch.clone()
}

static FILES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Watches the plugin files while no page does. Returns whether every one is watched.
pub(super) fn watch_files(records: &[Record]) -> bool {
    let mut watched = FILES.lock().unwrap_or_else(|e| e.into_inner());
    records.iter().filter_map(|r| r.file.as_ref()).all(|file| {
        if watched.values().any(|known| known == file) {
            return true;
        }
        let made = plugins::try_handle("watchPreviewFile", &[json!(file)]);
        let id = made.and_then(|m| Some(m.get("id")?.as_str()?.to_owned()));
        id.is_some_and(|id| watched.insert(id, file.clone()).is_none())
    })
}

/// Whether watch `id` belongs to a plugin file.
pub(super) fn is_plugin_file(id: &str) -> bool {
    FILES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(id)
}

/// Looks for plugins that may be on. `None` when the plugin folder cannot be used.
pub(super) fn scan(context: &str) -> Option<Found> {
    let root = plugins::try_handle("desktopPluginsRoot", &[])?;
    let root = root.as_str().filter(|r| !r.is_empty())?;
    let config = app_log::config_dir()?;
    let mut found = scan_in(Path::new(root), &config, context);
    if found.quiet.is_some() {
        // Otherwise the page does this when it starts. An updated package shows as a new file.
        plugins::try_handle("reconcileDesktopPlugins", &[]);
        found = scan_in(Path::new(root), &config, context);
    }
    if found
        .quiet
        .as_ref()
        .is_some_and(|(_, all)| !watch_files(all))
    {
        found.quiet = None;
    }
    found.root_watch = watch_root(root);
    Some(found)
}

/// Applies the page's `localStorage` changes to the saved copy.
pub(super) fn change_storage(storage: &mut BTreeMap<String, String>, changes: &Value) {
    for (key, value) in changes.as_object().into_iter().flatten() {
        match value.as_str() {
            Some(text) => _ = storage.insert(key.clone(), text.to_owned()),
            None => _ = storage.remove(key),
        }
    }
}

/// Where the app keeps its files, unless this run may not touch them.
fn config_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some((_, config)) = super::tests::DIRS.with_borrow(Option::clone) {
        return Some(config);
    }
    app_log::config_dir().filter(|_| !crate::live_bridge::os_denied())
}

/// Saves off the UI thread. A slow older write never lands on top of a newer one.
pub(super) fn save_storage(storage: BTreeMap<String, String>, cx: &App) {
    static ORDER: SaveOrder = SaveOrder::new();
    let Some(dir) = config_dir() else { return };
    let turn = ORDER.turn();
    let save = async move {
        ORDER.write(turn, || {
            write_json(&dir, STORAGE_FILE, &json!(storage), MAX_STORAGE_BYTES);
        });
    };
    cx.background_executor().spawn(save).detach();
}

/// Remembers what a finished load showed, so a launch without plugins that are on starts nothing.
pub(super) fn save_known(report: Report, cx: &App) {
    static ORDER: SaveOrder = SaveOrder::new();
    let Some(dir) = config_dir() else { return };
    let turn = ORDER.turn();
    let save = async move { known::save(&dir, &ORDER, turn, &report) };
    cx.background_executor().spawn(save).detach();
}

/// A module that looks like `record`'s plugin to the settings page and does nothing.
///
/// The page lists it, switches it on and off, shows its load error and offers its shortcuts
/// for rebinding. The plugin itself runs only in the plugin host.
fn stand_in(
    record: &Record,
    on_by_default: bool,
    undrawn: bool,
    shortcuts: &[contrib::ShortcutInfo],
    pages: &[&SettingsPage],
) -> String {
    let text = |s: &str| json!(s).to_string();
    let error = record.error.as_deref().filter(|_| record.status == "error");
    let register = match error {
        Some(error) => format!("throw new Error({})", text(error)),
        None => format!(
            "for (const data of {}) ctx.register({{ id: data.id, area: 'keybinds', \
             data: {{ ...data, run() {{}} }} }}); {}",
            Value::from_iter(shortcuts.iter().map(contrib::ShortcutInfo::to_json)),
            super::settings::stand_in(pages)
        ),
    };
    let mut description = record.description.clone().unwrap_or_default();
    if undrawn {
        description = format!("{UNDRAWN_NOTICE} {description}");
    }
    format!(
        "import {{ createElement }} from 'react'\nexport default {{ id: {}, name: {}, description: {}, defaultEnabled: {on_by_default}, register(ctx) {{ {register} }} }}\n",
        text(&record.id),
        text(&record.name),
        text(description.trim()),
    )
}

pub(super) fn answer(cx: &App, path: &str) -> Value {
    let folder = Path::new(path).parent().and_then(Path::file_name);
    let folder = folder.unwrap_or_default().to_string_lossy().into_owned();
    let host = get(cx);
    let known = host.and_then(|h| h.inventory.iter().find(|r| r.file.as_deref() == Some(path)));
    let shortcuts = host
        .zip(known)
        .map(|(h, r)| contrib::shortcuts_of(h, &r.id));
    let record = known.cloned().unwrap_or_else(|| Record {
        id: folder.clone(),
        name: folder,
        ..Record::default()
    });
    let on = record.status != "disabled";
    let undrawn = host.is_some_and(|h| h.contributions.undrawn.contains(&record.id));
    let pages = host.into_iter().flat_map(|h| &h.contributions.settings);
    let pages: Vec<_> = pages.filter(|p| p.plugin == record.id).collect();
    let source = stand_in(&record, on, undrawn, &shortcuts.unwrap_or_default(), &pages);
    json!({ "ok": true, "path": path, "byteSize": source.len(), "text": source })
}

/// Answers the settings page's plugin loader while the plugin host runs the plugins.
///
/// Returns `None` for every other message.
pub(crate) fn answer_settings_loader(
    ws: &WingsWorkspace,
    payload: &str,
    cx: &mut App,
) -> Option<PortalBridgeFromWeb> {
    if payload.contains("pluginDecisions.write") {
        review_soon(cx);
        return None;
    }
    if !payload.contains("readPluginSourceTicket") || !get(cx)?.answers_settings() {
        return None;
    }
    let message: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    let PortalBridgeFromWeb::BridgeCall { id, method, args } = &message else {
        return None;
    };
    let path = args
        .first()?
        .as_str()
        .filter(|_| method == "readPluginSourceTicket")?;
    let target: HostOpReplyTarget = owned_host_op_target(&ws.secondary, cx)?;
    let reply = answer(cx, path);
    deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
    Some(message)
}

#[cfg(test)]
#[path = "plugin_host_store_tests.rs"]
pub(super) mod tests;
