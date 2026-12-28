//! Persisted consent for rich embeds: `embed_mode` and `embed_allowed` in `wings-prefs.json`.
//!
//! These keys are local to this device and preserve every unrelated key in the file.

use std::collections::BTreeSet;
#[cfg(test)]
use std::io::{self, Read};
#[cfg(test)]
use std::path::Path;

use serde_json::{Map, Value};
use wings_protocol::url_embeds::EmbedProvider;
use wings_transcript::embed_state::EmbedMode;

#[cfg(test)]
use crate::prefs::{
    MAX_PREFS_BYTES, flush_pending_saves, read_prefs_object_disk, with_prefs_io_lock,
};
use crate::prefs::{SAVE_DEBOUNCE, default_path, enqueue_update, read_cached_prefs};
#[cfg(test)]
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, open_regular_readonly,
};

/// JSON key storing `"ask"`, `"always"`, or `"off"` (omitted for the default `"ask"`).
pub(crate) const EMBED_MODE_KEY: &str = "embed_mode";
/// JSON key storing always-allowed provider slugs (omitted when empty).
pub(crate) const EMBED_ALLOWED_KEY: &str = "embed_allowed";
/// Most stored entries examined when loading.
const MAX_EMBED_ALLOWED: usize = 16;

/// Persisted embed consent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EmbedPrefs {
    pub mode: EmbedMode,
    pub allowed: BTreeSet<EmbedProvider>,
}

#[cfg(test)]
fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

#[cfg(test)]
fn read_object(path: &Path) -> Option<Map<String, Value>> {
    let (file, len) = open_regular_readonly(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_PREFS_BYTES + 1).read_to_end(&mut buf).ok()?;
    if len > MAX_PREFS_BYTES || buf.len() as u64 > MAX_PREFS_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

fn parse(obj: &Map<String, Value>) -> EmbedPrefs {
    let mode = obj.get(EMBED_MODE_KEY).and_then(Value::as_str);
    let allowed = obj.get(EMBED_ALLOWED_KEY).and_then(Value::as_array);
    EmbedPrefs {
        mode: mode.and_then(EmbedMode::parse).unwrap_or_default(),
        allowed: allowed
            .into_iter()
            .flatten()
            .take(MAX_EMBED_ALLOWED)
            .filter_map(Value::as_str)
            .filter_map(EmbedProvider::from_slug)
            .collect(),
    }
}

fn write_fields(obj: &mut Map<String, Value>, prefs: &EmbedPrefs) {
    if prefs.mode == EmbedMode::default() {
        obj.remove(EMBED_MODE_KEY);
    } else {
        obj.insert(EMBED_MODE_KEY.to_owned(), prefs.mode.as_str().into());
    }
    if prefs.allowed.is_empty() {
        obj.remove(EMBED_ALLOWED_KEY);
    } else {
        let slugs: Vec<Value> = prefs.allowed.iter().map(|p| p.slug().into()).collect();
        obj.insert(EMBED_ALLOWED_KEY.to_owned(), Value::Array(slugs));
    }
}

/// Copies valid, non-default embed preferences from `prev` into `out` when rebuilding prefs.
pub(crate) fn preserve_embed_keys(prev: &Map<String, Value>, out: &mut Map<String, Value>) {
    write_fields(out, &parse(prev));
}

/// Loads embed consent from `path`; missing or invalid values fall back to asking.
#[cfg(test)]
pub(crate) fn load_embed_prefs_from(path: &Path) -> EmbedPrefs {
    read_object(path).map_or_else(EmbedPrefs::default, |obj| parse(&obj))
}

/// Atomically stores embed consent in `path`, removing keys that hold their default.
#[cfg(test)]
pub(crate) fn save_embed_prefs_to(path: &Path, prefs: &EmbedPrefs) -> io::Result<()> {
    flush_pending_saves();
    with_prefs_io_lock(|| {
        let prev = read_prefs_object_disk(path);
        let mut obj = prev.clone().unwrap_or_default();
        write_fields(&mut obj, prefs);
        if prev.as_ref() == Some(&obj) {
            return Ok(());
        }
        let body = serde_json::to_vec_pretty(&obj)?;
        if body.len() as u64 > MAX_PREFS_BYTES {
            return Err(invalid("prefs file too large"));
        }
        let parent = path.parent().ok_or_else(|| invalid("invalid prefs path"))?;
        ensure_private_dir(parent).map_err(invalid)?;
        atomic_write_0600(path, &body)
    })
}

/// Loads embed consent from the default prefs file; always the default in tests.
pub(crate) fn load_embed_prefs() -> EmbedPrefs {
    if cfg!(test) {
        return EmbedPrefs::default();
    }
    default_path().map_or_else(EmbedPrefs::default, |p| {
        read_cached_prefs(&p).map_or_else(EmbedPrefs::default, |obj| parse(&obj))
    })
}

/// Stores embed consent in the default prefs file; returns `false` in tests or on failure.
pub(crate) fn save_embed_prefs(prefs: &EmbedPrefs) -> bool {
    let prefs = prefs.clone();
    !cfg!(test)
        && default_path().is_some_and(|p| {
            enqueue_update(&p, "embed_prefs", SAVE_DEBOUNCE, move |obj| {
                write_fields(obj, &prefs);
            })
            .is_ok()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn parsing_falls_back_to_ask_and_ignores_unknown_providers() {
        assert_eq!(parse(&Map::new()), EmbedPrefs::default());
        assert_eq!(
            parse(&object(json!({"embed_mode": 3, "embed_allowed": "x"}))),
            EmbedPrefs::default()
        );
        let prefs = parse(&object(json!({
            "embed_mode": " Always ",
            "embed_allowed": ["youtube", "YouTube", "nope", 4, "vimeo"],
        })));
        assert_eq!(prefs.mode, EmbedMode::Always);
        assert_eq!(
            prefs.allowed,
            BTreeSet::from([EmbedProvider::YouTube, EmbedProvider::Vimeo])
        );
        let mut many = vec![json!("nope"); MAX_EMBED_ALLOWED];
        many.push(json!("vimeo"));
        assert!(
            parse(&object(json!({ "embed_allowed": many })))
                .allowed
                .is_empty()
        );
    }

    #[test]
    fn saving_round_trips_preserves_siblings_and_drops_defaults() {
        let dir = std::env::temp_dir().join(format!("wings-embed-prefs-{}", std::process::id()));
        let path = dir.join("wings-prefs.json");
        ensure_private_dir(&dir).expect("dir");
        atomic_write_0600(&path, br#"{"portal_accent":"rose"}"#).expect("seed");
        let prefs = EmbedPrefs {
            mode: EmbedMode::Off,
            allowed: BTreeSet::from([EmbedProvider::Spotify]),
        };
        save_embed_prefs_to(&path, &prefs).expect("save");
        assert_eq!(load_embed_prefs_from(&path), prefs);
        save_embed_prefs_to(&path, &EmbedPrefs::default()).expect("reset");
        assert_eq!(
            read_object(&path),
            Some(object(json!({"portal_accent": "rose"})))
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(load_embed_prefs_from(&path), EmbedPrefs::default());
    }

    #[test]
    fn default_prefs_file_is_untouched_in_tests() {
        assert_eq!(load_embed_prefs(), EmbedPrefs::default());
        assert!(!save_embed_prefs(&EmbedPrefs::default()));
    }

    #[test]
    fn preserve_embed_keys_retains_valid_non_default_entries_across_rebuild() {
        let mut prev = object(
            json!({ "hide_thread_timeline": true, "embed_mode": "off", "embed_allowed": ["spotify"] }),
        );
        // Simulate `save_to_unlocked` + `preserve_aux_keys` + `preserve_embed_keys`.
        let mut out = object(json!({ "theme_dark": true, "hide_thread_timeline": true }));
        preserve_embed_keys(&prev, &mut out);
        assert_eq!(
            parse(&out),
            EmbedPrefs {
                mode: EmbedMode::Off,
                allowed: BTreeSet::from([EmbedProvider::Spotify]),
            }
        );
        assert_eq!(out.get("hide_thread_timeline"), Some(&json!(true)));
        assert_eq!(out.get("theme_dark"), Some(&json!(true)));

        // Non-canonical values normalize; defaults and invalid entries are omitted.
        prev = object(json!({
            "embed_mode": " Always ",
            "embed_allowed": ["YouTube", "nope", 7, "vimeo"],
        }));
        let mut normalized = Map::new();
        preserve_embed_keys(&prev, &mut normalized);
        assert_eq!(
            normalized,
            object(json!({ "embed_mode": "always", "embed_allowed": ["vimeo", "youtube"] }))
        );

        let mut cleared = object(json!({ "embed_mode": "off", "embed_allowed": ["spotify"] }));
        preserve_embed_keys(
            &object(json!({ "embed_mode": "ask", "embed_allowed": "bad" })),
            &mut cleared,
        );
        assert!(cleared.is_empty());
    }
}
