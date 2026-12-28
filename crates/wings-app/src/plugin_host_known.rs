//! What earlier runs learned about each plugin file, and the plugins messages may not skip.
//!
//! A saved "off" keeps a plugin from running, so only two things may say it: the user's choice,
//! which lives in its own file and always wins, and a finished load in which the plugin was off
//! without any choice. A load that is unfinished, failed or interrupted never does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use super::PluginHost;
use super::settings::SettingsPage;
use super::store::{
    KNOWN_FILE, MAX_KNOWN_BYTES, Quiet, Record, folder_of, read_map, stamp, write_json,
};
use crate::upstream::bridge_ops::plugins::reconcile::read_marker;

/// What loading a plugin file taught us.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Known {
    pub(super) id: String,
    /// The file and package state the finding is about.
    pub(super) stamp: String,
    /// Whether it is on when the user chose nothing. `None` when that was never seen.
    pub(super) own_default: Option<bool>,
    /// Whether it had a message handler when it last ran.
    pub(super) handles: bool,
    /// Set when it needed no running page, and in what surroundings that was found out.
    pub(super) quiet: Option<String>,
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) packaged: bool,
    pub(super) pages: Vec<SettingsPage>,
    /// The user was told that it runs because its file is there.
    pub(super) noticed: bool,
}

/// Identifies the file in `folder` and whether an installer put it there.
pub(super) fn state_of(folder: &Path) -> Option<String> {
    let file = stamp(&folder.join(super::store::PLUGIN_FILE))?;
    Some(match read_marker(folder) {
        Some(_) => format!("{file}-package"),
        None => file,
    })
}

impl Known {
    /// Files of earlier versions have an `on` that a mere start could write; it is not read.
    fn parse(raw: &Value) -> Option<Self> {
        Some(Self {
            id: raw["id"].as_str()?.to_owned(),
            stamp: raw["stamp"].as_str()?.to_owned(),
            own_default: raw["ownDefault"].as_bool(),
            handles: raw["handlesMessages"] == true,
            // Without its pages, as an earlier version saved it, it would vanish from the settings.
            quiet: raw["quiet"]
                .as_str()
                .filter(|_| raw["pages"].is_array())
                .map(str::to_owned),
            name: raw["name"].as_str().unwrap_or_default().to_owned(),
            description: raw["description"].as_str().map(str::to_owned),
            packaged: raw["packaged"] == true,
            noticed: raw["noticed"] == true,
            pages: raw["pages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(SettingsPage::parse)
                .collect(),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "stamp": self.stamp,
            "ownDefault": self.own_default,
            "handlesMessages": self.handles,
            "quiet": self.quiet,
            "name": self.name,
            "description": self.description,
            "packaged": self.packaged,
            "noticed": self.noticed,
            "pages": self.pages.iter().map(SettingsPage::to_json).collect::<Vec<_>>(),
            // For earlier versions.
            "on": self.own_default != Some(false),
        })
    }

    /// Whether it is certain to stay off without a choice.
    pub(super) fn is_off(&self, state: &str) -> bool {
        self.own_default == Some(false) && self.stamp == state
    }
}

pub(super) fn read(config: &Path) -> BTreeMap<String, Known> {
    read_map(&config.join(KNOWN_FILE), MAX_KNOWN_BYTES, Known::parse)
}

/// One finished report of the document.
#[derive(Clone, Debug, Default)]
pub(super) struct Report {
    pub(super) records: Vec<Record>,
    pub(super) decisions: Value,
    /// Plugins with a message handler.
    pub(super) handlers: Vec<String>,
    /// Set when none of the plugins that are on needs a running page.
    pub(super) quiet: Option<Quiet>,
    /// Folders of plugins the user was told about.
    pub(super) noticed: BTreeSet<String>,
}

/// Adds what `report` shows to what was known.
pub(super) fn learn(before: &BTreeMap<String, Known>, report: &Report) -> BTreeMap<String, Known> {
    let mut known = before.clone();
    // One folder can have two rows; the one that says most comes last.
    let rank = |r: &&Record| ["disabled", "error"].iter().rposition(|s| r.status == *s);
    let mut records: Vec<_> = report.records.iter().collect();
    records.sort_by_key(|r| rank(r).unwrap_or(2));
    for record in records {
        let Some(folder) = record.file.as_deref().and_then(|f| Path::new(f).parent()) else {
            continue;
        };
        let Some((name, stamp)) = folder.file_name().zip(state_of(folder)) else {
            continue;
        };
        let name = name.to_string_lossy().into_owned();
        let old = before.get(&name);
        let chosen = report.decisions[&record.id].is_boolean();
        let seen = old.filter(|k| k.stamp == stamp).and_then(|k| k.own_default);
        let handled = old.is_some_and(|k| k.handles);
        let (own_default, handles) = match record.status.as_str() {
            "loaded" if chosen => (seen, report.handlers.contains(&record.id)),
            "loaded" => (Some(true), report.handlers.contains(&record.id)),
            "disabled" if !chosen => (Some(false), handled),
            _ => (seen, handled),
        };
        // A plugin that failed is listed under its folder's name.
        let id = match old.filter(|_| record.status == "error") {
            Some(old) => old.id.clone(),
            None => record.id.clone(),
        };
        let quiet = report.quiet.as_ref().filter(|_| record.status == "loaded");
        let pages = quiet.into_iter().flat_map(|q| &q.pages);
        let pages = pages.filter(|p| p.plugin == record.id).cloned().collect();
        let now = Known {
            id,
            stamp,
            own_default,
            handles,
            quiet: quiet.map(|q| q.key.clone()),
            name: record.name.clone(),
            description: record.description.clone(),
            packaged: record.packaged,
            pages,
            noticed: old.is_some_and(|k| k.noticed) || report.noticed.contains(&name),
        };
        known.insert(name, now);
    }
    known
}

/// Gives saves of one file an order: a late older one never lands on top of a newer one.
#[derive(Default)]
pub(super) struct SaveOrder {
    latest: AtomicU64,
    written: Mutex<u64>,
}

impl SaveOrder {
    pub(super) const fn new() -> Self {
        Self {
            latest: AtomicU64::new(0),
            written: Mutex::new(0),
        }
    }

    /// Takes the next turn, when the content is decided.
    pub(super) fn turn(&self) -> u64 {
        self.latest.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Writes unless something newer already did. Never two at once.
    pub(super) fn write(&self, turn: u64, write: impl FnOnce()) {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if turn > *written {
            write();
            *written = turn;
        }
    }
}

pub(super) fn save(config: &Path, order: &SaveOrder, turn: u64, report: &Report) {
    order.write(turn, || {
        let known = learn(&read(config), report);
        // Entries of removed plugins would only pile up.
        let root = |r: &Record| Some(Path::new(r.file.as_deref()?).parent()?.parent()?.to_owned());
        let root = report.records.iter().find_map(root);
        let there = |name: &String| {
            let folder = root.as_ref().map(|root| root.join(name));
            folder.is_none_or(|folder| state_of(&folder).is_some())
        };
        let rows = known.iter().filter(|(name, _)| there(name));
        let all: Map<_, _> = rows.map(|(k, v)| (k.clone(), v.to_json())).collect();
        write_json(config, KNOWN_FILE, &all.into(), MAX_KNOWN_BYTES);
    });
}

#[cfg(test)]
pub(super) fn save_now(config: &Path, report: &Report) {
    let order = SaveOrder::new();
    save(config, &order, order.turn(), report);
}

/// Folders and names of plugins that run only because someone copied them in, which the user was
/// not told yet. Another app may have them switched off, which cannot be seen from here.
pub(super) fn unannounced(host: &PluginHost) -> Vec<(String, String)> {
    let new = |r: &&Record| {
        r.status == "loaded" && !r.packaged && !host.sent_decisions[&r.id].is_boolean()
    };
    let row = |r: &Record| Some((folder_of(r)?, r.name.clone()));
    let rows = host.inventory.iter().filter(new).filter_map(row);
    rows.filter(|(folder, _)| !host.noticed.contains(folder))
        .collect()
}

/// Plugins whose handler messages must pass: folder and id.
pub(super) type Guards = BTreeMap<String, String>;

/// Brings the guards in line with a new look at the disk.
pub(super) fn update_guards(host: &mut PluginHost, runnable: &BTreeSet<String>, found: &Guards) {
    host.guards.retain(|folder, _| runnable.contains(folder));
    host.guards.extend(found.clone());
}

/// Brings the guards in line with the running document. A plugin that is failing loses its handler
/// a moment before it is reported as failed, so only a `complete` report takes a guard away.
pub(super) fn settle(host: &mut PluginHost, complete: bool) {
    for record in host.inventory.iter().filter(|r| r.status == "loaded") {
        let Some(folder) = folder_of(record) else {
            continue;
        };
        if host.contributions.middleware_by.contains(&record.id) {
            host.guards.insert(folder, record.id.clone());
        } else if complete {
            host.guards.remove(&folder);
        }
    }
}

/// The first plugin that should see messages but does not run.
pub(super) fn missing_guard(host: &PluginHost) -> Option<&str> {
    let choice = |id: &str| host.sent_decisions.get(id).and_then(Value::as_bool);
    let absent = |(folder, id): &(&String, &String)| {
        let rows = || {
            let own = |r: &&Record| folder_of(r).as_deref() == Some(folder.as_str());
            host.inventory.iter().filter(own)
        };
        let runs = rows().any(|r| r.status == "loaded");
        let off = choice(id) == Some(false)
            || rows().any(|r| {
                let choice = choice(&r.id);
                choice == Some(false) || (r.status == "disabled" && choice.is_none())
            });
        !runs && !off
    };
    host.guards.iter().find(absent).map(|(_, id)| id.as_str())
}

#[cfg(test)]
#[path = "plugin_host_known_tests.rs"]
mod tests;
