//! A file that cannot be read is kept aside, never replaced by an empty one.
use crate::prefs::{self, UiPrefs};
use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore};
use std::fs;
use std::path::{Path, PathBuf};

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        crate::install_test_guards();
        let name = format!("wings-damaged-{tag}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// What the kept copies next to `path` hold.
fn kept(path: &Path) -> Vec<Vec<u8>> {
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    let files = fs::read_dir(path.parent().unwrap()).unwrap().flatten();
    let old = files.filter(|f| {
        let other = f.file_name().into_string().unwrap();
        other.starts_with(&name) && other != name
    });
    old.map(|f| fs::read(f.path()).unwrap()).collect()
}

#[test]
fn damaged_settings_are_kept_when_new_ones_are_saved() {
    let dir = Dir::new("prefs");
    let path = dir.0.join(prefs::PREFS_FILE_NAME);
    let damaged = br#"{"default_project_dir": "/work", "hidden_status_items": ["a"#;
    fs::write(&path, damaged).unwrap();
    let ui = UiPrefs {
        skin: "noir".into(),
        ..UiPrefs::default()
    };
    prefs::save_to(&path, &ui).unwrap();
    assert_eq!(prefs::load_from(&path).skin, "noir");
    assert_eq!(kept(&path), [damaged.to_vec()]);
    // Good settings are not kept a second time.
    prefs::save_to(&path, &ui).unwrap();
    assert_eq!(kept(&path).len(), 1);
}

#[test]
fn damaged_drafts_are_kept_when_new_ones_are_saved() {
    let dir = Dir::new("drafts");
    let path = dir.0.join(DRAFTS_FILE_NAME);
    let damaged = br#"{"version":1,"entries":[{"key":"default:s","text":"long wor"#;
    fs::write(&path, damaged).unwrap();
    let mut store = DraftStore::load_from(&path);
    assert!(store.set("default:s2", "new words"));
    store.save_to(&path).unwrap();
    assert_eq!(
        DraftStore::load_from(&path).get("default:s2"),
        Some("new words")
    );
    assert_eq!(kept(&path), [damaged.to_vec()]);
}

#[test]
fn a_long_draft_comes_back_whole() {
    let dir = Dir::new("long");
    let path = dir.0.join(DRAFTS_FILE_NAME);
    let text = "a line of a long log\n".repeat(3000) + "and what does this mean?";
    assert!(text.len() > 60_000);
    let mut store = DraftStore::default();
    assert!(store.set("default:s", &text));
    store.save_to(&path).unwrap();
    assert!(DraftStore::load_from(&path).get("default:s") == Some(text.as_str()));
}
