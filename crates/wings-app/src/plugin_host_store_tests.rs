use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use super::super::known::{Report, save_now};
use super::super::settings::titled;
use super::{
    MAX_STORAGE_BYTES, Quiet, Record, STORAGE_FILE, change_storage, quiet_key, scan_in, stand_in,
    write_json,
};
use crate::plugin_decisions::DECISIONS_FILE_NAME;

pub(in crate::plugin_host) struct Disk {
    top: PathBuf,
    pub(in crate::plugin_host) root: PathBuf,
    pub(in crate::plugin_host) config: PathBuf,
}

impl Disk {
    pub(in crate::plugin_host) fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let name = format!(
            "wings-plugin-host-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let top = std::env::temp_dir().join(name);
        let (root, config) = (top.join("plugins"), top.join("config"));
        for dir in [&root, &config] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        Self { top, root, config }
    }

    pub(in crate::plugin_host) fn plugin(&self, folder: &str) -> PathBuf {
        let dir = self.root.join(folder);
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("plugin.js");
        std::fs::write(&file, "export default {}").expect("plugin");
        file
    }

    pub(in crate::plugin_host) fn decide(&self, decisions: serde_json::Value) {
        let raw = json!({ "values": decisions }).to_string();
        std::fs::write(self.config.join(DECISIONS_FILE_NAME), raw).expect("decisions");
    }

    fn wanted(&self) -> bool {
        scan_in(&self.root, &self.config, "").wanted()
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.top);
    }
}

pub(in crate::plugin_host) fn record(id: &str, status: &str, file: &Path) -> Record {
    Record {
        id: id.into(),
        name: id.into(),
        status: status.into(),
        error: None,
        file: Some(file.to_string_lossy().into_owned()),
        ..Record::default()
    }
}

#[test]
fn nothing_runs_without_a_plugin_that_may_be_on() {
    let disk = Disk::new();
    assert!(!disk.wanted(), "no plugins");
    std::fs::create_dir_all(disk.root.join("empty")).expect("dir");
    assert!(!disk.wanted(), "a folder without plugin.js");
    let file = disk.plugin("radio");
    assert!(disk.wanted(), "a plugin nobody decided about");
    disk.decide(json!({ "radio": false }));
    assert!(!disk.wanted(), "switched off");
    disk.decide(json!({ "radio": true }));
    assert!(disk.wanted());

    // The id can differ from the folder, which only running the plugin tells.
    learned(&disk, "loaded", &file, json!({}));
    disk.decide(json!({ "real-id": false }));
    assert!(!disk.wanted(), "off under its real id");

    // Off by its own default: stays off until the file changes.
    learned(&disk, "disabled", &file, json!({}));
    disk.decide(json!({}));
    assert!(!disk.wanted());
    std::fs::write(&file, "export default { changed: true }").expect("plugin");
    assert!(disk.wanted(), "a changed file is looked at again");
}

fn learned(disk: &Disk, status: &str, file: &Path, decisions: serde_json::Value) {
    let report = Report {
        records: vec![record("real-id", status, file)],
        decisions,
        ..Report::default()
    };
    save_now(&disk.config, &report);
}

#[test]
fn an_installed_package_waits_for_a_decision() {
    let disk = Disk::new();
    let file = disk.plugin("pack");
    let marker = json!({ "package": "pack", "source": "/x" }).to_string();
    let marker_path = file.parent().expect("folder").join(".hermes-package.json");
    std::fs::write(marker_path, marker).expect("marker");
    assert!(!disk.wanted());
    disk.decide(json!({ "pack": true }));
    assert!(disk.wanted());
}

#[test]
fn storage_survives_a_restart_and_damage_reads_as_empty() {
    let disk = Disk::new();
    let mut storage = std::collections::BTreeMap::from([("old".into(), "1".into())]);
    change_storage(
        &mut storage,
        &json!({ "old": null, "hermes.plugin.x.k": "\"v\"", "bad": 3 }),
    );
    write_json(
        &disk.config,
        STORAGE_FILE,
        &json!(storage),
        MAX_STORAGE_BYTES,
    );
    let read = scan_in(&disk.root, &disk.config, "").storage;
    assert_eq!(
        read.get("hermes.plugin.x.k").map(String::as_str),
        Some("\"v\"")
    );
    assert_eq!(read.len(), 1);
    std::fs::write(disk.config.join(STORAGE_FILE), "{ broken").expect("write");
    assert!(scan_in(&disk.root, &disk.config, "").storage.is_empty());
}

#[test]
fn stand_ins_carry_names_and_errors_but_no_code() {
    let mut plugin = record("a\"b", "loaded", Path::new("/p/a/plugin.js"));
    let source = stand_in(&plugin, true, false, &[], &[]);
    assert!(
        source.contains(r#"id: "a\"b""#) && source.contains("register(ctx)"),
        "{source}"
    );
    assert!(!source.contains("throw"));
    plugin.description = Some("A bird.".into());
    let row = format!(
        "description: {:?}",
        format!("{} A bird.", super::UNDRAWN_NOTICE)
    );
    assert!(
        stand_in(&plugin, true, true, &[], &[]).contains(&row),
        "the Plugins page says it"
    );
    (plugin.status, plugin.error) = ("error".into(), Some("boom\n".into()));
    assert!(stand_in(&plugin, false, false, &[], &[]).contains(r#"throw new Error("boom\n")"#));
}

#[test]
fn a_marked_package_stays_off_beside_a_plugin_the_user_copied() {
    let disk = Disk::new();
    let pack = disk.plugin("pack");
    let marker = json!({ "package": "pack", "source": "/x" }).to_string();
    let marker_path = pack.parent().expect("folder").join(".hermes-package.json");
    std::fs::write(marker_path, marker).expect("marker");
    let mine = disk.plugin("mine");
    assert!(disk.wanted(), "for the copied one");
    // What the first run learned, with the copied one switched off since.
    let report = Report {
        records: vec![
            record("pack", "disabled", &pack),
            record("mine", "loaded", &mine),
        ],
        ..Report::default()
    };
    save_now(&disk.config, &report);
    disk.decide(json!({ "mine": false }));
    assert!(!disk.wanted(), "the package was never chosen");
}

/// Nobody has to run a plugin that was found to add only a settings page, until anything it
/// could have looked at is different.
#[test]
fn a_quiet_plugin_is_left_alone_while_nothing_changed() {
    let disk = Disk::new();
    let file = disk.plugin("workers");
    let off = disk.plugin("off");
    disk.decide(json!({ "off": false }));
    let quiet = Quiet {
        key: quiet_key("gateway-1", &Default::default()),
        pages: vec![titled("workers", "Workers")],
    };
    let mut records = [
        record("workers", "loaded", &file),
        record("off", "disabled", &off),
    ];
    records[0].description = Some("Runs things.".into());
    let write = |quiet: Option<&Quiet>| {
        let report = Report {
            records: records.to_vec(),
            decisions: json!({ "off": false }),
            quiet: quiet.cloned(),
            ..Report::default()
        };
        save_now(&disk.config, &report);
    };
    let look = |context: &str| scan_in(&disk.root, &disk.config, context);
    write(None);
    assert!(look("gateway-1").quiet.is_none(), "never found out");
    write(Some(&quiet));
    let found = look("gateway-1");
    assert!(found.wanted());
    let (seen, mut known) = found.quiet.expect("quiet");
    known.sort_by(|a, b| b.id.cmp(&a.id));
    assert_eq!(
        (seen, known.as_slice()),
        (quiet.clone(), records.as_slice())
    );

    assert!(look("gateway-2").quiet.is_none(), "another gateway");
    let stored = json!({ "hermes.plugin.workers.x": "1" });
    write_json(&disk.config, STORAGE_FILE, &stored, MAX_STORAGE_BYTES);
    assert!(look("gateway-1").quiet.is_none(), "other saved data");
    std::fs::remove_file(disk.config.join(STORAGE_FILE)).expect("storage");
    assert!(look("gateway-1").quiet.is_some());

    disk.decide(json!({ "off": true }));
    assert!(look("gateway-1").quiet.is_none(), "another plugin came on");
    disk.decide(json!({ "off": false }));
    let new = disk.plugin("new");
    assert!(look("gateway-1").quiet.is_none(), "a plugin nobody ran yet");
    std::fs::remove_dir_all(new.parent().expect("folder")).expect("remove");
    let marker = json!({ "package": "workers", "source": "/x", "linked": true }).to_string();
    let marker_file = file.with_file_name(".hermes-package.json");
    std::fs::write(&marker_file, marker).expect("marker");
    assert!(
        look("gateway-1").quiet.is_none(),
        "linked to a folder being worked on"
    );
    std::fs::remove_file(marker_file).expect("marker");
    std::fs::write(&file, "export default { changed: 1 }").expect("edit");
    assert!(look("gateway-1").quiet.is_none(), "a changed file");
}
